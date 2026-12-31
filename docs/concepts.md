# Concepts

## Captures

A **capture** is one thing you told Letopis: a message, a voice note, an image, a file, or a record
from the desktop collector. It is saved first and processed afterwards, so a model that is down
loses nothing. Your words are kept as you said them.

## Items

Processing a capture creates or updates **items**. Each has one kind:

| Kind | What it is |
|---|---|
| person | Someone you know |
| project | A long-running effort, or a collection the nightly tidy made |
| intention | Something you want or mean to do that is not one step yet |
| task | One concrete step |
| event | Something that happens at a time |
| decision | A choice, with its reason |
| note | Information to keep, not something to act on |
| thing | Something you own: a device, a tool, a possession |

Items carry links to each other, topics, dates, a price where one was given, and **provenance**:
which of your messages they came from.

## Waiting

A task or intention can **wait** on something: another item, a date, money arriving. Waiting items
stay out of your way until what they wait on happens.

## Pages

**Pages** are short texts Letopis writes about your life from your items: one about you (the `me`
page), one per person, and others for questions that keep coming up. They are derived from the
items and can be rebuilt.

## Runs, the log and undo

Everything that changes your data is a **run**: filing a message, the check pass, the nightly tidy,
an edit of yours. The [log](web.md) lists the runs, and each can be [undone](using/undo.md).

## Proposals

Changes that are too big to make on their own, such as merging items or moving things to
"someday", become **[proposals](using/proposals.md)** that wait for your yes or no.

## Sensitivity and trust

Items about health, money or identity are marked **sensitive** (shown with 🔒). A model or an API
client sees them only if you **trust** it. Local models are trusted by default; cloud models and
new API clients are not. See [Privacy and security](help/privacy.md).
