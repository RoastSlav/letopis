# Frequently asked questions

**Is it multi-user?** No. Each installation is for one user, and the bot answers only that user.

**Do I have to use Discord?** It is the required channel today. Telegram and the web chat can be
added next to it.

**Which model do I need?** Any OpenAI-compatible endpoint, or the Codex CLI on a subscription. A
weak model files worse; corrections and the check step help, but do not replace a good model.

**Can it run fully offline?** With local models, local speech-to-text and local embeddings, your
content stays on your network except for the chat platform you use (Discord sees every message you
send it). Turn off `pricing.litellm` to stop the daily price list download.

**Which languages?** Whatever your model and speech engine understand. Command names, buttons and
system messages are in English.

**What does it cost?** The software is free (MIT). Cloud models cost what your provider charges;
the **Usage** page shows it, and `[budget]` can cap it.

**Where is my data?** In your PostgreSQL database and your data folder. The vault folder holds a
Markdown copy you can read without Letopis. It is an export: edits made there are not read back.

**Can I delete something?** Yes, and like every change it is logged. Because of that, the log
keeps the earlier values. To remove everything, see [Uninstalling](../setup/uninstall.md).

**Does it delete old things by itself?** No. Nothing is removed because time passed.
