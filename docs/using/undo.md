# Fixing mistakes and undo

## In chat

- Press **Undo** on a receipt.
- `/undo` undoes its newest change.
- Say what was wrong in your own words.

## On the web

The **Log** page lists every run with its kind and time. Open one to see each change, and undo the
whole run or a single change. See [The web UI](../web.md).

## From the command line

```sh
letopis undo             # the latest 20 runs
letopis undo <run>       # undo one, by id or the last 6 or more characters
```

Undo is itself logged and can be undone. If you edited something after a run, the undo tells you
that it changed since and does not overwrite your edit.

## What undo does not cover

Marking an item sensitive removes its search vector; the vector is computed again if you lower the
item. A copy already sent to an embeddings or model service cannot be taken back.
