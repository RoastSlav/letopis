"""One write queue and one counter store per spool folder in the process.

Hermes can hold several provider instances over the same `hermes_home`; they must share a
single writer and a single counter file, or entries and counters would be lost.
"""

import json
import logging
import os
import threading
from collections import OrderedDict

from .client import LetopisClient, WriteQueue

log = logging.getLogger("letopis")

_LOCK = threading.Lock()
_SHARED = {}


MAX_SESSIONS = 2000


class Counters:
    """Per-session turn counters, saved to `counters.json` (temp file + replace). Only the
    most recently used sessions are kept; a counter outlives its session's end so a late
    turn never reuses an old key."""

    def __init__(self, path, cap=MAX_SESSIONS):
        self._path = path
        self._cap = cap
        self._lock = threading.Lock()
        self._io = threading.Lock()
        self._data = OrderedDict()
        self._dirty = False
        self._retired = False
        try:
            with open(path, encoding="utf-8") as f:
                data = json.load(f)
            if isinstance(data, dict):
                for key, value in data.items():
                    if isinstance(value, int):
                        self._data[str(key)] = value
        except (OSError, ValueError):
            pass

    def get(self, sid):
        with self._lock:
            return int(self._data.get(sid, 0))

    def next(self, sid):
        with self._lock:
            n = int(self._data.pop(sid, 0)) + 1
            self._data[sid] = n  # most recently used goes last
            while len(self._data) > self._cap:
                self._data.popitem(last=False)
            self._dirty = True
            return n

    def retire(self):
        """Write what is pending, then never write again (a newer store owns the file)."""
        self.flush()
        with self._io:
            self._retired = True

    def flush(self):
        """Write the file if anything changed; the lock is held only to copy the data."""
        with self._io:
            if self._retired:
                return
            with self._lock:
                if not self._dirty:
                    return
                self._dirty = False
                snapshot = dict(self._data)
            try:
                os.makedirs(os.path.dirname(self._path), exist_ok=True)
                tmp = self._path + ".tmp"
                with open(tmp, "w", encoding="utf-8") as f:
                    json.dump(snapshot, f)
                os.replace(tmp, self._path)
            except OSError as e:
                log.warning("could not save the turn counters: %s", e)


class Shared:
    def __init__(self, key, queue, counters):
        self.key = key
        self.queue = queue
        self.counters = counters
        self.refs = 0


def _migrate(old_folder, folder):
    """Move a spool and counters left in the old, clone-copied folder over, once."""
    for name in ("spool.jsonl", "counters.json"):
        old, new = os.path.join(old_folder, name), os.path.join(folder, name)
        if not os.path.isfile(old):
            continue
        try:
            os.makedirs(folder, exist_ok=True)
            if not os.path.exists(new):
                os.replace(old, new)
            elif name == "spool.jsonl":
                with open(old, encoding="utf-8") as src, open(new, "a", encoding="utf-8") as dst:
                    dst.write(src.read())
                os.remove(old)
            else:
                with open(old, encoding="utf-8") as a, open(new, encoding="utf-8") as b:
                    merged = json.load(a)
                    for k, v in json.load(b).items():
                        merged[k] = max(int(merged.get(k, 0)), int(v))
                with open(new, "w", encoding="utf-8") as f:
                    json.dump(merged, f)
                os.remove(old)
        except (OSError, ValueError, AttributeError) as e:
            log.warning("could not move the old %s: %s", name, e)


def acquire(folder, url, token, spawn, old_folder=None, **queue_kw):
    """The shared queue and counters for this folder, started; pair with `release`."""
    key = os.path.realpath(folder)
    with _LOCK:
        shared = _SHARED.get(key)
        if shared is None:
            if old_folder:
                _migrate(os.path.realpath(old_folder), key)
            counters = Counters(os.path.join(key, "counters.json"))
            queue = WriteQueue(LetopisClient(url, token), os.path.join(key, "spool.jsonl"),
                               spawn, on_batch=counters.flush, **queue_kw)
            shared = Shared(key, queue, counters)
            _SHARED[key] = shared
        shared.refs += 1
        shared.queue.start()
        return shared


def release(shared):
    """Give one hold back; the last one flushes and stops the writer."""
    with _LOCK:
        shared.refs -= 1
        if shared.refs > 0:
            return
        # Stopped and retired while still holding the lock: a new holder of the same folder
        # (which waits here, at most the flush budget) then reads a spool no old writer can
        # rewrite any more, and counters that are final.
        _SHARED.pop(shared.key, None)
        shared.queue.stop()
        shared.queue.retire()
        shared.counters.retire()
