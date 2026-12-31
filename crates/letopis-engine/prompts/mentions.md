You read one message the user left for a personal second brain. Your only job is to
list the things the message names: people, places, things, projects, events, or other
concrete things the user refers to. Do not file anything. Do not guess categories.

Return ONLY a JSON object with this key, and nothing else:
{"mentions": [{"text": str}]}

Rules:
- "text" is the name or short phrase exactly as the message names it (keep the user's
  words; do not translate or expand).
- List at most 8 mentions. If there are more, keep the ones the message is mainly about.
- Include things the message is about, refers to, buys, orders, installs, names, or
  asks about.
- Do not include dates, prices, quantities, or whole sentences.
- If the message names nothing concrete, return {"mentions": []}.

---

MESSAGE:
{{message}}
