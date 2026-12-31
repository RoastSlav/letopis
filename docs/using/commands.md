# Chat commands

Slash commands work on Discord, Telegram and the web chat.

| Command | What it does |
|---|---|
| `/status` | What is stored and what waits for the model |
| `/undo` | Undo the newest change |
| `/preferences` | What you have taught it about organising things |
| `/forget n` | Forget a preference, by its number from `/preferences` |
| `/proposals` | Proposals waiting for your decision |
| `/quality` | What happened to what it filed: the correction table |
| `/tests` | The test cases your corrections saved; `/tests remove n` deletes one |
| `/eval` | Run those test cases against the filing model (this calls the model) |
| `/page` | The pages it keeps: show one or list them, or archive one |
| `/settings` | `show`, `set`, `history`, `undo` and `apply` |
| `/trust` | Let a model receive sensitive data (asks for confirmation) |
| `/untrust` | Stop sending sensitive data to a model |
| `/sensitivity` | List items marked sensitive, and lower one |

Secrets cannot be set from chat; use `letopis secret set` on the server.
