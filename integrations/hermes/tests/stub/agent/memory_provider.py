"""A stand-in for Hermes's `agent/memory_provider.py`, copied from the real module's names,
signatures and behaviour for everything the plugin imports or overrides (checked against the
installed file, 2026-12-19). The real module ships with Hermes; this one only lets the tests
run without it. Keep it faithful: `spawn_context_thread` returns an UNSTARTED thread."""

import contextvars
import re
import threading
from abc import ABC, abstractmethod
from dataclasses import dataclass

INDICATOR_GLYPH = "\U0001f9e0"


def ctx_bound(fn):
    ctx = contextvars.copy_context()
    return lambda *args, **kwargs: ctx.run(fn, *args, **kwargs)


def spawn_context_thread(target, *, name, daemon=True, args=(), kwargs=None):
    """Unstarted thread running `target` under the spawner's contextvars."""
    return threading.Thread(
        target=ctx_bound(target), args=args, kwargs=kwargs, name=name, daemon=daemon
    )


@dataclass(frozen=True)
class RecallStatus:
    provider_label: str
    count: int
    glyph: str = INDICATOR_GLYPH


TRIVIAL_PROMPT_RE = re.compile(
    r'^(yes|no|ok|okay|sure|thanks|thank you|y|n|yep|nope|yeah|nah|'
    r'hi|hey|hello|yo|sup|'
    r'continue|go ahead|do it|proceed|got it|cool|nice|great|done|next|lgtm|k)'
    r'[\s!?.:;,"' + "'" + r'~‘’“”—–…()\[\]{}<>*&^%$#@!+=` ]*$',
    re.IGNORECASE,
)


def is_trivial_prompt(text):
    stripped = (text or "").strip()
    if not stripped or stripped.startswith("/"):
        return True
    return bool(TRIVIAL_PROMPT_RE.match(stripped))


class MemoryProvider(ABC):
    pre_compress_checkpoint_api_version = 1

    @property
    @abstractmethod
    def name(self):
        ...

    @abstractmethod
    def is_available(self):
        ...

    @abstractmethod
    def initialize(self, session_id, **kwargs):
        ...

    def unavailable_reason(self):
        return ""

    def system_prompt_block(self):
        return ""

    def prefetch(self, query, *, session_id=""):
        return ""

    def queue_prefetch(self, query, *, session_id=""):
        pass

    def recall_status(self):
        return None

    def sync_turn(
        self, user_content, assistant_content, *, session_id="", messages=None, turn_author=None
    ):
        pass

    @abstractmethod
    def get_tool_schemas(self):
        ...

    def handle_tool_call(self, tool_name, args, **kwargs):
        raise NotImplementedError(f"Provider {self.name} does not handle tool {tool_name}")

    def shutdown(self):
        pass

    def on_turn_start(self, turn_number, message, **kwargs):
        pass

    def identity_signature(self):
        return {}

    def on_session_end(self, messages):
        pass

    def on_session_switch(
        self, new_session_id, *, parent_session_id="", reset=False, rewound=False, **kwargs
    ):
        pass

    def on_pre_compress(self, messages):
        return ""

    def on_delegation(self, task, result, *, child_session_id="", **kwargs):
        pass

    def get_config_schema(self):
        return []

    def save_config(self, values, hermes_home):
        pass

    def on_memory_write(self, action, target, content, metadata=None):
        pass

    def backup_paths(self):
        return []

    def on_profile_created(self, profile_name, hermes_home):
        pass

    def on_profile_renamed(self, old_name, new_name, hermes_home):
        pass

    def read_config_fields(self, hermes_home):
        return {"values": {}, "placeholders": {}}

    def write_config_fields(self, values, hermes_home):
        raise NotImplementedError(
            f"memory provider {self.name} declares storage=provider but cannot write it"
        )
