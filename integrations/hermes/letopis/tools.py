"""The tools Hermes's model sees, and the calls behind them."""

import hashlib
import re
import urllib.parse

from . import render

MAX_TEXT = 8000
MAX_SESSION = 100
_BAD_SESSION_CHARS = re.compile(r"[^A-Za-z0-9._:-]")


def session_name(session):
    """A session id the server accepts: odd characters become `_`, cut to 100."""
    return _BAD_SESSION_CHARS.sub("_", str(session or ""))[:MAX_SESSION]


def cut(text):
    return str(text)[:MAX_TEXT]


SCHEMAS = [
    {
        "name": "letopis_search",
        "description": "Search the owner's Letopis memory (their past, plans, people, things).",
        "parameters": {
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to look for."},
                "limit": {"type": "integer", "description": "Most hits to return (1-20)."},
            },
            "required": ["query"],
        },
    },
    {
        "name": "letopis_item",
        "description": "Read one stored item in full by the id printed after 'id:' in results.",
        "parameters": {
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "required": ["id"],
        },
    },
    {
        "name": "letopis_page",
        "description": "Read a standing page's text by id; the id \"me\" is the owner's own page.",
        "parameters": {
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "required": ["id"],
        },
    },
    {
        "name": "letopis_upcoming",
        "description": "What is coming up, and what is overdue, for the owner.",
        "parameters": {
            "type": "object",
            "properties": {"days": {"type": "integer", "description": "How many days ahead."}},
        },
    },
    {
        "name": "letopis_remember",
        "description": "Save something to the owner's Letopis memory; Letopis files it later.",
        "parameters": {
            "type": "object",
            "properties": {"text": {"type": "string", "description": "What to remember."}},
            "required": ["text"],
        },
    },
]


def schemas():
    return [{"type": "function", "function": s} for s in SCHEMAS]


def _quote(value):
    return urllib.parse.quote(str(value).strip(), safe="")


def call(client, name, args, session, counter):
    """Run one tool; return the answer text. Raises LetopisError or ValueError."""
    if name == "letopis_search":
        query = str(args.get("query") or "").strip()
        if not query:
            raise ValueError("query is required")
        path = "/v1/search?q=" + urllib.parse.quote(query, safe="")
        if args.get("limit"):
            path += f"&limit={int(args['limit'])}"
        return render.search(client.get(path))
    if name == "letopis_item":
        return render.item(client.get("/v1/items/" + _quote(_required(args, "id"))))
    if name == "letopis_page":
        return render.page(client.get("/v1/pages/" + _quote(_required(args, "id"))))
    if name == "letopis_upcoming":
        path = "/v1/upcoming"
        if args.get("days"):
            path += f"?days={int(args['days'])}"
        return render.upcoming(client.get(path))
    if name == "letopis_remember":
        text = cut(_required(args, "text"))
        key = hashlib.sha256(f"{session}|{text}|{counter}".encode("utf-8")).hexdigest()
        body = {"text": text, "key": key}
        if session:
            body["session"] = session_name(session)
        return render.remembered(client.post("/v1/captures", body))
    raise ValueError(f"unknown tool {name}")


def _required(args, field):
    value = str(args.get(field) or "").strip()
    if not value:
        raise ValueError(f"{field} is required")
    return value
