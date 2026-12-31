// The send box, the attach button and the card presses: what the
// owner types, files and presses becomes the routes' JSON. It is a module like
// `chat-mic.js` and gets everything it needs through [`wireSend`]'s parameters;
// every element is built with createElement and textContent, and the CSRF token
// comes from the page's data attribute, never from a URL.

/**
 * Wires the send form: Enter sends, Shift+Enter is a newline, the chosen file
 * goes as a `FormData`, the card buttons press and their row shows the result.
 *
 * - The controls: `form`, `textInput`, `sendButton`, `attachButton`,
 *   `fileInput`, `chosenLine`.
 * - `csrf`, `uploadUrl`, `timeoutMs` (text and press), `uploadTimeoutMs`
 *   (uploads), `maxFileBytes` — the routes' plumbing.
 * - `pinBottom` — pins the message list to the bottom at the moment of sending.
 * - `showLine`/`hideLine` — the one line under the form; `showRow` — the row a
 *   201 brought back.
 *
 * Every message carries its key: one `crypto.randomUUID()` made for
 * the text and file it is sent with, kept until the row is stored, so a send
 * whose answer was lost files once. A new key whenever the text or the file
 * differs from what the key was made for.
 */
export function wireSend({
  form,
  textInput,
  sendButton,
  attachButton,
  fileInput,
  chosenLine,
  csrf,
  uploadUrl,
  timeoutMs,
  uploadTimeoutMs,
  maxFileBytes,
  pinBottom,
  showLine,
  hideLine,
  showRow,
}) {
  let chosenFile = null;
  let sending = false;
  // The message key: kept with the unsent text or file until the row
  // is stored; a browser without `crypto.randomUUID` has no key, and the send
  // works as before.
  let pendingKey = null;
  let madeFor = null;
  function newKey() {
    return typeof crypto !== "undefined" && crypto.randomUUID ? crypto.randomUUID() : null;
  }
  function messageKey(text, file) {
    const same = madeFor !== null && madeFor.text === text && madeFor.file === file;
    if (pendingKey !== null && same) {
      return pendingKey;
    }
    pendingKey = newKey();
    madeFor = { text, file };
    return pendingKey;
  }
  function dropKey() {
    pendingKey = null;
    madeFor = null;
  }

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    sendText(event.submitter === sendButton);
  });
  textInput.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) {
      return; // an IME's Enter confirms the composition, it does not send
    }
    // Enter sends on a device with a fine pointer; on touch it breaks the line
    // — the send stays on the Send button there.
    if (
      event.key === "Enter" &&
      !event.shiftKey &&
      window.matchMedia("(pointer: fine)").matches
    ) {
      event.preventDefault();
      sendText();
    }
  });
  textInput.addEventListener("input", grow);

  // The box grows with the text to eight lines, then scrolls inside.
  function grow() {
    textInput.style.height = "auto";
    const style = getComputedStyle(textInput);
    const line = parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.5;
    const cap = line * 8 + parseFloat(style.paddingTop) + parseFloat(style.paddingBottom);
    textInput.style.height = `${Math.min(textInput.scrollHeight, cap)}px`;
  }

  // A send that is running: Send carries `aria-disabled`, not `disabled` — a
  // disabled button drops the focus to the body and the next Space would start
  // a recording — and the `sending` guard ignores the
  // further clicks. A send by the button ends in the text box.
  async function sendText(byButton) {
    const text = textInput.value;
    if (sending || (!text.trim() && !chosenFile)) {
      return;
    }
    sending = true;
    sendButton.setAttribute("aria-disabled", "true");
    // The send pins the bottom at its moment, not when the 201 arrives (fix
    // the user may have scrolled up meanwhile.
    pinBottom();
    let sent = false;
    try {
      const key = messageKey(text, chosenFile);
      if (chosenFile) {
        sent = await uploadFile(key);
      } else {
        const payload = { text };
        if (key !== null) {
          payload.key = key;
        }
        const answer = await fetch("/chat/send", {
          method: "POST",
          headers: { "content-type": "application/json", "x-csrf-token": csrf },
          body: JSON.stringify(payload),
          signal: AbortSignal.timeout(timeoutMs),
        });
        const body = await readPost(answer);
        if (body) {
          takeText(text);
          showRow(body.message);
          sent = true;
        }
      }
      if (sent) {
        // The row is stored: the next message gets a new key.
        dropKey();
        if (byButton) {
          textInput.focus();
        }
      }
    } catch (error) {
      showLine("Could not reach Letopis. Your message is still here.");
    } finally {
      sending = false;
      sendButton.removeAttribute("aria-disabled");
    }
  }

  // The file goes as a `FormData` — the caption and the key are fields
  // of the form, never of the URL — and the browser sets the content type. What
  // went is kept aside, so the box and the chosen file clear only if they are
  // still what was sent: what was typed meanwhile stays.
  // Returns whether it went, so the send can move the focus.
  async function uploadFile(key) {
    if (chosenFile.size > maxFileBytes) {
      showLine("That file is over 12 MiB.");
      return false;
    }
    const file = chosenFile;
    const caption = textInput.value;
    const data = new FormData();
    data.append("caption", caption);
    if (key !== null) {
      data.append("key", key);
    }
    data.append("file", file, file.name);
    const answer = await fetch(uploadUrl, {
      method: "POST",
      headers: { "x-csrf-token": csrf },
      body: data,
      signal: AbortSignal.timeout(uploadTimeoutMs),
    });
    const body = await readPost(answer);
    if (body) {
      takeText(caption);
      if (chosenFile === file) {
        clearChosen();
      }
      showRow(body.message);
      return true;
    }
    return false;
  }

  // What a POST answers: the JSON body on success, otherwise the line under the
  // form (rule 2). A 403 and an expired session offer a Reload button and never
  // reload by themselves, so the typed text is not lost.
  async function readPost(answer) {
    if (new URL(answer.url).pathname === "/login") {
      showLine("Your session has expired.", true);
      return null;
    }
    let body = null;
    try {
      body = await answer.json();
    } catch (error) {
      body = null;
    }
    if (answer.ok) {
      return body;
    }
    if (answer.status === 403) {
      showLine((body && body.error) || "This page is out of date.", true);
      return null;
    }
    showLine((body && body.error) || "Could not reach Letopis. Your message is still here.");
    return null;
  }

  function takeText(sent) {
    if (textInput.value === sent) {
      textInput.value = "";
      grow();
    }
    hideLine();
  }

  // --- the chosen file: visible before sending, with its name and size ---
  attachButton.addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", () => {
    chosenFile = fileInput.files.length ? fileInput.files[0] : null;
    showChosen();
  });

  function showChosen() {
    chosenLine.textContent = "";
    if (!chosenFile) {
      chosenLine.hidden = true;
      return;
    }
    chosenLine.append(document.createTextNode(`${chosenFile.name} (${sizeText(chosenFile.size)}) `));
    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "btn btn-secondary";
    remove.textContent = "Remove";
    remove.addEventListener("click", clearChosen);
    chosenLine.append(remove);
    chosenLine.hidden = false;
  }

  function clearChosen() {
    chosenFile = null;
    fileInput.value = "";
    showChosen();
  }

  function sizeText(bytes) {
    if (bytes < 1024) {
      return `${bytes} B`;
    }
    return bytes < 1024 * 1024
      ? `${(bytes / 1024).toFixed(1)} KiB`
      : `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  }

  // --- the press: the row's buttons go at once (aria-disabled, so the focus
  // stays — a disabled button drops it to the body) and the pressed one carries
  // `aria-busy` — the component's own ring — the post follows; a failed
  // press puts them back and says its own words, and a 202 whose row does not
  // change within 10 s makes them work again.
  function wirePress(rowItem, button) {
    const settle = () => {
      rowItem.querySelectorAll(".chat-button").forEach((each) => {
        each.removeAttribute("aria-disabled");
        each.removeAttribute("aria-busy");
      });
    };
    button.addEventListener("click", async () => {
      if (button.getAttribute("aria-disabled") === "true") {
        return; // one press at a time: a double click posts once
      }
      rowItem.querySelectorAll(".chat-button").forEach((each) =>
        each.setAttribute("aria-disabled", "true"),
      );
      button.setAttribute("aria-busy", "true");
      try {
        const answer = await fetch("/chat/press", {
          method: "POST",
          headers: { "content-type": "application/json", "x-csrf-token": csrf },
          body: JSON.stringify({
            message: Number(rowItem.getAttribute("data-id")),
            button: button.getAttribute("data-id"),
          }),
          signal: AbortSignal.timeout(timeoutMs),
        });
        const body = await readPost(answer);
        if (body === null) {
          settle();
        } else {
          setTimeout(() => {
            if (rowItem.isConnected) {
              settle();
            }
          }, 10000);
        }
      } catch (error) {
        settle();
        showLine("That did not reach Letopis. Try again.");
      }
    });
  }

  return { wirePress };
}