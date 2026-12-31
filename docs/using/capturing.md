# Capturing: text, voice and images

Send it to the bot or the web chat. There is nothing to fill in.

## Text

Say it as you would to a person, in any language your model reads. One message may hold several
things; each is filed on its own. A question is answered; a statement is filed; a message can be
both.

## Voice notes

Voice notes are transcribed by your speech-to-text endpoint, then filed like text. The audio is kept
with the capture. If transcription fails, the capture is saved and tried again. Names it often
mishears can be corrected once; `letopis vocab list` shows the learned word fixes and
`letopis vocab remove` forgets one.

## Images and files

Images are described by a vision-capable model and filed with the description. The web chat also
takes text and JSON, XML and YAML files.

## Receipts

The reaction on your message shows where it is: 👀 processing, ✅ filed, ⚠️ saved but failed. A
receipt says what changed and offers **Undo**. 🔒 marks something treated as sensitive.

## From the command line

```sh
letopis capture "ordered the new filter"
letopis capture --follow "ordered the new filter"   # also run the check step and print its result
```

## If a message was never processed

`/status` says so when it happens. `letopis captures unprocessed` lists such messages and
`--queue` processes them.
