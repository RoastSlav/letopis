# Tasks, reminders and the daily rhythm

## Tasks and intentions

A **task** is one step; an **intention** is something you want that is not a step yet. Say
`done with …`, `not doing …` or `not now` and the item follows. Things can wait on other things,
dates or money.

## The morning message

At `schedule.morning` (default 08:30 in the example), or with the reply to your first message of the
day when `morning_on_first_message` is on, you get a short note: what is due, what changed and at
most one question.

## The evening review

At `schedule.evening_review` it offers cards for things that need a decision: recent items that
stalled, things due, things promised or waiting. Buttons such as **Done**, **Not now** and
**Not doing it** act on the item. Nothing to say means no message.

## The night

Inside the quiet window (`[dreaming]`) the nightly **Dreaming** run tidies: it merges duplicates it
is sure of, refiles, refreshes pages, grades a sample of its own work and queues
[proposals](proposals.md). Every change is a logged run you can undo. A quiet day with nothing new
makes no model calls.

## Nothing expires

Nothing is archived or deleted because time passed. Only a change of state does that.

## Where messages go

`[channels] home` lists the platforms for messages you did not ask for; see
[Channels](../channels.md).
