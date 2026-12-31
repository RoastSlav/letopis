"""Tool answers as short text lines, mirroring Letopis's MCP tool renderings."""


def search(data):
    items = data.get("items") or []
    if not items:
        return "nothing stored matches"
    return "\n".join(
        f"{i}. {it.get('line') or it.get('title', '')} (id: {it.get('id')})"
        for i, it in enumerate(items, 1)
    )


def item(data):
    parts = [f"{data.get('line', '')} (id: {data.get('id')})"]
    body = data.get("body") or ""
    if body.strip():
        parts.append(body)
    facts = []
    project = data.get("project")
    if project:
        facts.append(f"Project: {project.get('title')} (id: {project.get('id')})")
    topics = data.get("topics") or []
    if topics:
        facts.append("Topics: " + ", ".join(str(t) for t in topics))
    if facts:
        parts.append("\n".join(facts))
    return "\n\n".join(parts)


def _entry(e):
    it = e.get("item") or {}
    return f"- {e.get('date')}: {it.get('line')} (id: {it.get('id')})"


def upcoming(data):
    upcoming_, overdue = data.get("upcoming") or [], data.get("overdue") or []
    today = data.get("today")
    if not upcoming_ and not overdue:
        return f"Today is {today}. Nothing is coming up."
    parts = [f"Today is {today}."]
    if overdue:
        parts.append("Overdue:\n" + "\n".join(_entry(e) for e in overdue))
    if upcoming_:
        parts.append("Upcoming:\n" + "\n".join(_entry(e) for e in upcoming_))
    return "\n\n".join(parts)


def page(data):
    return data.get("text") or ""


def remembered(data):
    return f"saved; Letopis will file it (capture: {data.get('capture')})"
