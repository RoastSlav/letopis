"""The Letopis HTTP client and the durable write queue (stdlib only, Python 3.11+)."""

import http.client
import json
import logging
import os
import threading
import time
import urllib.error
import urllib.request

log = logging.getLogger("letopis")

READ_TIMEOUT = 3.0
WRITE_TIMEOUT = 5.0
SPOOL_CAP = 5000
BATCH = 20
BACKOFF_START = 1.0
BACKOFF_MAX = 60.0
SHUTDOWN_FLUSH = 3.0


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """Never follow a redirect: the bearer token must not travel to another URL."""

    def redirect_request(self, *args, **kwargs):
        return None


_OPENER = urllib.request.build_opener(_NoRedirect)


class LetopisError(Exception):
    """A failed call. `status` is the HTTP status, or 0 when the server was not reached."""

    def __init__(self, status, message):
        super().__init__(message)
        self.status = status


# 4xx answers that a fixed token or URL (or a server catching up) turns into success: the
# request stays spooled instead of being lost.
RETRYABLE_4XX = (401, 403, 404, 405, 408, 429)


def is_permanent(status):
    """A 4xx the server will refuse again however long we wait (bad request, too big)."""
    return 400 <= status < 500 and status not in RETRYABLE_4XX


class LetopisClient:
    def __init__(self, base_url, token):
        self.base_url = (base_url or "").strip().rstrip("/")
        self._token = (token or "").strip()

    def request(self, method, path, body=None, timeout=READ_TIMEOUT):
        data = None if body is None else json.dumps(body).encode("utf-8")
        req = urllib.request.Request(self.base_url + path, data=data, method=method)
        req.add_header("Authorization", "Bearer " + self._token)
        req.add_header("Accept", "application/json")
        if data is not None:
            req.add_header("Content-Type", "application/json")
        try:
            with _OPENER.open(req, timeout=timeout) as resp:
                raw = resp.read()
        except urllib.error.HTTPError as e:
            try:
                raise LetopisError(e.code, _error_text(e)) from None
            finally:
                e.close()
        except (urllib.error.URLError, OSError, TimeoutError) as e:
            reason = getattr(e, "reason", e)
            raise LetopisError(0, f"could not reach Letopis: {reason}") from None
        except (http.client.HTTPException, ValueError, TypeError) as e:
            # e.g. a malformed header value or URL; the text never holds the token
            raise LetopisError(0, f"could not call Letopis: {type(e).__name__}") from None
        if not raw:
            return {}
        try:
            return json.loads(raw)
        except ValueError:
            raise LetopisError(0, "Letopis sent a reply that is not JSON") from None

    def get(self, path, timeout=READ_TIMEOUT):
        return self.request("GET", path, None, timeout)

    def post(self, path, body, timeout=WRITE_TIMEOUT):
        return self.request("POST", path, body, timeout)


def _error_text(e):
    try:
        data = json.loads(e.read())
        if isinstance(data, dict) and data.get("error"):
            return str(data["error"])
    except (ValueError, OSError):
        pass
    return f"Letopis answered {e.code}"


class WriteQueue:
    """Queued POSTs, kept in a spool file until Letopis has taken them.

    One writer thread sends in order. A network error or a 5xx/408/429 backs off and retries;
    any other 4xx drops the request with a warning. `stop()` flushes for a few seconds and
    leaves the rest in the spool for the next start (request keys make a resend safe).
    """

    def __init__(self, client, spool_path, spawn, *, backoff_start=BACKOFF_START,
                 backoff_max=BACKOFF_MAX, flush_timeout=SHUTDOWN_FLUSH, cap=SPOOL_CAP, on_batch=None):
        self._client = client
        self._path = spool_path
        self._spawn = spawn
        self._backoff_start = backoff_start
        self._backoff_max = backoff_max
        self._flush_timeout = flush_timeout
        self._cap = cap
        self._on_batch = on_batch
        self._cond = threading.Condition()
        self._entries = self._load()
        self._stopping = False
        self._thread = None
        self._retired = False

    def _load(self):
        entries = []
        skipped = 0
        try:
            with open(self._path, encoding="utf-8") as f:
                for line in f:
                    line = line.strip()
                    if line:
                        try:
                            entry = json.loads(line)
                        except ValueError:
                            entry = None
                        if (isinstance(entry, dict) and isinstance(entry.get("path"), str)
                                and "body" in entry):
                            entries.append({"path": entry["path"], "body": entry["body"]})
                        else:
                            skipped += 1
        except FileNotFoundError:
            pass
        except OSError as e:
            log.warning("could not read the spool: %s", e)
        if skipped:
            log.warning("skipped %d unreadable spool line(s)", skipped)
        return entries

    def retire(self):
        """Give up the spool for good: a newer queue may own the file now, so a retired
        queue never writes it again (what it did not send is re-read from the file)."""
        with self._cond:
            self._retired = True
            self._stopping = True
            self._cond.notify_all()

    def _save(self):
        """Rewrite the spool; call with the lock held."""
        if self._retired:
            return
        try:
            os.makedirs(os.path.dirname(self._path), exist_ok=True)
            tmp = self._path + ".tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                for entry in self._entries:
                    f.write(json.dumps(entry) + "\n")
            os.replace(tmp, self._path)
        except OSError as e:
            log.warning("could not write the spool: %s", e)

    def _append(self, entry):
        """Add one line to the spool; call with the lock held."""
        if self._retired:
            return
        try:
            os.makedirs(os.path.dirname(self._path), exist_ok=True)
            with open(self._path, "a", encoding="utf-8") as f:
                f.write(json.dumps(entry) + "\n")
        except OSError as e:
            log.warning("could not write the spool: %s", e)

    def pending(self):
        with self._cond:
            return len(self._entries)

    def start(self):
        with self._cond:
            if self._retired:
                return
            # A writer that is still finishing a stop is reused, never doubled: it only
            # leaves (clearing `_thread`) under this lock while `_stopping` is set.
            self._stopping = False
            if self._thread is None:
                # Hermes's spawn returns an unstarted thread: start it, then keep it.
                try:
                    thread = self._spawn(self._run, name="letopis-writer")
                    thread.start()
                except Exception as e:  # noqa: BLE001 - the entry is spooled; retry on the next enqueue
                    log.warning("could not start the Letopis writer: %s", e)
                    return
                self._thread = thread
            self._cond.notify_all()

    def enqueue(self, path, body):
        """Queue one request; False when the queue has been retired."""
        with self._cond:
            if self._retired:
                return False
            entry = {"path": path, "body": body}
            self._entries.append(entry)
            dropped = len(self._entries) - self._cap
            if dropped > 0:
                del self._entries[:dropped]
                log.warning("the spool is full; dropped the %d oldest request(s)", dropped)
                self._save()
            else:
                self._append(entry)
            self._cond.notify_all()
        self.start()
        return True

    def stop(self):
        """Flush and stop within the flush timeout; what is left stays spooled."""
        deadline = time.monotonic() + self._flush_timeout
        with self._cond:
            thread = self._thread
            if thread is not None:
                self._cond.wait_for(lambda: not self._entries,
                                    max(0.0, deadline - time.monotonic()))
            self._stopping = True
            self._cond.notify_all()
        if thread is not None:
            thread.join(timeout=max(0.1, deadline - time.monotonic()))
        with self._cond:
            if self._entries:
                log.warning("%d request(s) stay spooled for the next start", len(self._entries))

    @staticmethod
    def _failing(already, why):
        if not already:
            log.warning("Letopis writes are failing, keeping them spooled: %s", why)
        return True

    def _run(self):
        delay = self._backoff_start
        degraded = False
        while True:
            with self._cond:
                self._cond.wait_for(lambda: self._entries or self._stopping)
                if self._stopping:
                    self._thread = None
                    return
                batch = list(self._entries[:BATCH])
            done = []
            failed = False
            sent_ok = False
            for entry in batch:
                if self._stopping:
                    break
                try:
                    self._client.post(entry["path"], entry["body"])
                    sent_ok = True
                except LetopisError as e:
                    if not is_permanent(e.status):
                        degraded, failed = self._failing(degraded, e), True
                        break
                    log.warning("dropped a request Letopis refused (%s): %s", e.status, e)
                except Exception as e:  # noqa: BLE001 - the writer must never die
                    degraded, failed = self._failing(degraded, type(e).__name__), True
                    break
                done.append(entry)
            self._finish_batch(done)
            if sent_ok and not failed:
                if degraded:
                    log.warning("Letopis writes work again")
                degraded = False
            if not failed:
                delay = self._backoff_start
                continue
            if done:
                delay = self._backoff_start
            with self._cond:
                until = time.monotonic() + delay
                while not self._stopping and time.monotonic() < until:
                    self._cond.wait(until - time.monotonic())  # enqueues don't cut it short
                if self._stopping:
                    self._thread = None
                    return
            delay = min(delay * 2, self._backoff_max)

    def _finish_batch(self, done):
        """Forget the sent entries: one spool rewrite per batch."""
        with self._cond:
            if done:
                gone = {id(e) for e in done}
                self._entries = [e for e in self._entries if id(e) not in gone]
                self._save()
            self._cond.notify_all()
        if self._on_batch is not None:
            self._on_batch()
