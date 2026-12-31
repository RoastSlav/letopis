"""The Letopis memory provider for Hermes."""

import hashlib
import json
import logging
import os
import re
import threading
from collections import deque
from datetime import datetime, timezone

from agent.memory_provider import (
    MemoryProvider,
    RecallStatus,
    is_trivial_prompt,
    spawn_context_thread,
)

from . import shared, tools
from .client import LetopisClient, LetopisError

log = logging.getLogger("letopis")

DEFAULT_URL = "http://127.0.0.1:8790"
PREFETCH_WAIT = 0.8
QUERY_MESSAGES = 3
QUERY_CHARS = 2000

INSTRUCTIONS = (
    "Letopis is the owner's long-term memory. Use letopis_search for anything about the "
    "owner's past, plans, people and things; use letopis_remember when asked to remember "
    "something. When Letopis and MEMORY.md/USER.md disagree, Letopis wins."
)

_SPANS = re.compile(
    r"<memory-context>.*?</memory-context>|<(letopis-[\w-]*)>.*?</\1>", re.DOTALL
)


def clean(text):
    return _SPANS.sub("", text or "").strip()


def _sha(*parts):
    return hashlib.sha256("|".join(parts).encode("utf-8")).hexdigest()


class _Session:
    def __init__(self):
        self.recent = deque(maxlen=QUERY_MESSAGES - 1)  # earlier owner messages
        self.injected = set()
        self.generation = 0
        self.block = ""
        self.pending_ids = []
        self.done = threading.Event()
        self.done.set()
        self.current_message = None
        self.hook_seen = False


class LetopisProvider(MemoryProvider):
    def __init__(self, *, backoff_start=1.0, flush_timeout=3.0, prefetch_wait=PREFETCH_WAIT):
        self._backoff_start = backoff_start
        self._flush_timeout = flush_timeout
        self._prefetch_wait = prefetch_wait
        self._lock = threading.Lock()
        self._sessions = {}
        self._session_id = ""
        self._client = None
        self._shared = None
        self._queue = None
        self._block = INSTRUCTIONS
        self._primary = True
        self._status = None
        self._counters = None

    @property
    def name(self):
        return "letopis"

    def is_available(self):
        return bool(os.environ.get("LETOPIS_API_TOKEN"))

    def get_config_schema(self):
        return [
            {"key": "url", "description": "Letopis server URL", "env_var": "LETOPIS_URL",
             "default": DEFAULT_URL},
            {"key": "api_token", "description": "Letopis API token (letopis client add hermes)",
             "secret": True, "required": True, "env_var": "LETOPIS_API_TOKEN"},
        ]

    def initialize(self, session_id, **kwargs):
        self._session_id = session_id or ""
        self._primary = kwargs.get("agent_context") in (None, "primary")
        home = kwargs.get("hermes_home") or os.environ.get("HERMES_HOME") or os.path.expanduser(
            "~/.hermes")
        # Not under `letopis/`: `hermes profile create --clone` copies that folder, and a
        # clone would resend this profile's pending writes as itself.
        folder = os.path.join(str(home), "letopis-spool")
        old_folder = os.path.join(str(home), "letopis")
        self._client = LetopisClient(
            os.environ.get("LETOPIS_URL") or DEFAULT_URL, os.environ.get("LETOPIS_API_TOKEN", "")
        )
        self._release()
        self._shared = shared.acquire(
            folder, self._client.base_url, self._client._token, spawn_context_thread,
            old_folder=old_folder, backoff_start=self._backoff_start, flush_timeout=self._flush_timeout)
        self._queue, self._counters = self._shared.queue, self._shared.counters
        self._block = self._build_block()

    # --- system prompt -------------------------------------------------

    def _build_block(self):
        try:
            data = self._client.get("/v1/profile")
            text = str(data.get("text") or "").strip() if isinstance(data, dict) else ""
        except Exception as e:  # noqa: BLE001 - starting up must not fail
            log.warning("could not read the Letopis profile: %s", e)
            text = ""
        return INSTRUCTIONS + ("\n\n" + text if text else "")

    def system_prompt_block(self):
        return self._block

    # --- sessions ------------------------------------------------------

    def _state(self, session_id=""):
        sid = session_id or self._session_id
        with self._lock:
            return self._sessions.setdefault(sid, _Session())

    def on_session_switch(self, new_session_id, *, parent_session_id="", reset=False,
                          rewound=False, **kwargs):
        with self._lock:
            self._sessions.pop(self._session_id, None)
            self._session_id = new_session_id or ""
            self._sessions[self._session_id] = _Session()
        if reset and self._client is not None:
            self._block = self._build_block()

    def on_session_end(self, messages, **kwargs):
        sid = kwargs.get("session_id") or self._session_id
        q, _ = self._writer()
        if q is not None and sid:
            q.enqueue("/v1/sessions/end", {"session": tools.session_name(sid)})
        with self._lock:
            self._sessions.pop(sid, None)

    def on_pre_compress(self, messages, **kwargs):
        self._state(kwargs.get("session_id") or "").injected.clear()
        return ""

    def shutdown(self):
        self._release()

    def _release(self):
        with self._lock:
            held, self._shared = self._shared, None
            self._queue = self._counters = None
        if held is not None:
            shared.release(held)

    def _writer(self):
        """The queue and counters to write with, read once; (None, None) when writes are
        off (non-primary context, or released)."""
        q, c = self._queue, self._counters
        if not self._primary or q is None or c is None:
            return None, None
        return q, c

    # --- recall --------------------------------------------------------

    def on_turn_start(self, turn_number, message, **kwargs):
        state = self._state(kwargs.get("session_id") or "")
        state.hook_seen = True
        if kwargs.get("author_is_bot"):
            self._skip(state, message)
            return
        self._begin(state, message)

    def queue_prefetch(self, query, *, session_id=""):
        state = self._state(session_id)
        if not state.hook_seen:  # fallback only: on_turn_start does this when Hermes calls it
            self._begin(state, query, dedupe=True)

    def _skip(self, state, message):
        with self._lock:
            state.generation += 1
            state.current_message = message
            state.block, state.pending_ids = "", []
            state.done = threading.Event()
            state.done.set()

    def _begin(self, state, message, *, dedupe=False):
        if self._client is None:
            return
        if not (message or "").strip() or is_trivial_prompt(message):
            self._skip(state, message)
            return
        if dedupe and message == state.current_message:
            return
        with self._lock:
            state.generation += 1
            generation = state.generation
            state.current_message = message
            state.block, state.pending_ids = "", []
            state.done = threading.Event()
            done = state.done
            query = "\n".join([*state.recent, message])[-QUERY_CHARS:]
            exclude = sorted(state.injected)
        try:
            # Hermes's spawn returns an unstarted thread.
            spawn_context_thread(
                self._recall, name="letopis-recall",
                args=(state, generation, done, query, exclude),
            ).start()
        except Exception as e:  # noqa: BLE001 - no thread means no block, never a stuck wait
            log.warning("recall could not start: %s", e)
            done.set()

    def _recall(self, state, generation, done, query, exclude):
        block, ids = "", []
        try:
            data = self._client.post("/v1/recall", {"query": query, "exclude": exclude},
                                     timeout=3.0)
            if isinstance(data, dict):
                block = str(data.get("context") or "")
                ids = [it["id"] for it in data.get("items") or []
                       if isinstance(it, dict) and "id" in it]
        except Exception as e:  # noqa: BLE001 - a failed recall means no block
            log.warning("recall failed: %s", e)
            block, ids = "", []
        finally:
            with self._lock:
                if state.generation == generation:
                    state.block, state.pending_ids = block, ids
            done.set()

    def prefetch(self, query, *, session_id=""):
        state = self._state(session_id)
        if not state.hook_seen:
            self._begin(state, query, dedupe=True)
        with self._lock:
            done, generation = state.done, state.generation
        done.wait(self._prefetch_wait)
        with self._lock:
            block = state.block if state.generation == generation and done.is_set() else ""
            if block:
                state.injected.update(state.pending_ids)
            count = len(state.pending_ids) if block else 0
        self._status = RecallStatus("Letopis", count)
        return block

    def recall_status(self):
        return self._status

    # --- turns ---------------------------------------------------------

    def sync_turn(self, user_content, assistant_content, *, session_id="", messages=None,
                  turn_author=None):
        sid = session_id or self._session_id
        state = self._state(sid)
        if turn_author and turn_author.get("is_bot"):
            return
        owner, assistant = clean(user_content), clean(assistant_content)
        if owner:
            with self._lock:
                state.recent.append(owner)
        q, c = self._writer()
        if q is None:
            return
        n = c.next(sid)
        at = datetime.now(timezone.utc).isoformat()
        turns = [
            {"key": _sha(sid, str(n), role, text), "role": role, "text": text, "at": at}
            for role, text in (("owner", owner), ("assistant", assistant))
            if text
        ]
        if turns:
            q.enqueue("/v1/turns", {"session": tools.session_name(sid), "turns": turns})

    # --- memory mirror -------------------------------------------------

    def on_memory_write(self, action, target, content, metadata=None):
        q, _ = self._writer()
        if q is None or action not in ("add", "replace"):
            return
        if not (content or "").strip():
            return
        metadata = metadata or {}
        previous = metadata.get("previous_content") or ""
        body = {
            "action": action,
            "target": str(target)[:40],
            "content": tools.cut(content),
            "key": _sha(action, str(target), content, previous),
        }
        if previous:
            body["previous_content"] = previous
        session = metadata.get("session_id") or self._session_id
        if session:
            body["session"] = tools.session_name(session)
        q.enqueue("/v1/memory-writes", body)

    # --- tools ---------------------------------------------------------

    def get_tool_schemas(self):
        return tools.schemas()

    def handle_tool_call(self, tool_name, args, **kwargs):
        if self._client is None:
            return json.dumps({"error": "Letopis is not initialised"})
        if tool_name == "letopis_remember" and not self._primary:
            return json.dumps({"error": "remembering is not allowed in this context"})
        session = kwargs.get("session_id") or self._session_id
        counters = self._counters
        counter = counters.get(session) if counters else 0
        try:
            return json.dumps({"result": tools.call(
                self._client, tool_name, args or {}, session, counter)})
        except LetopisError as e:
            message = "not found" if e.status == 404 else str(e)
            return json.dumps({"error": message})
        except Exception as e:  # noqa: BLE001 - a tool call never raises into Hermes
            return json.dumps({"error": str(e) or type(e).__name__})
