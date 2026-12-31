# Asking questions

Ask in the chat: `what was I going to buy for the trip?`, `when did I last mention the roof?`,
`what is waiting on money?`.

The answer is built from your items and messages. It can look further when the first search finds
nothing, read a page linked in a message, and search the web when a search backend is configured
(see [Settings](../settings.md)). Without a backend it says it cannot search and offers a task.

From the command line:

```sh
letopis ask "what am I waiting for?"
letopis ask --show-context "what am I waiting for?"   # the prompt, tool calls and results too
```

`--show-context` prints your data to the terminal.

## Limits

An answer is only as good as your model and what you told it. It says when it did not find
something. Sensitive items are left out unless the model is trusted.
