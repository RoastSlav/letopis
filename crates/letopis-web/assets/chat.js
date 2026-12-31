// Letopis chat: the chat page's renderer, poller, send box and card
// presses; the hold-to-talk mic and its recording upload live in `chat-mic.js`
// and are wired in at the end. Rows arrive as JSON and every element is built
// with createElement and textContent — no markup ever comes from the
// conversation — and the CSRF token is read from the page's data attribute.
import { holdToTalk } from "./chat-mic.js";
import { wireSend } from "./chat-send.js";
import { wireKeyboard } from "./chat-keyboard.js";
import { icon } from "./chat-icons.js";
import { wireDays } from "./chat-days.js";
import { wireOlder } from "./chat-older.js";

(() => {
  "use strict";
  const root = document.getElementById("chat");
  if (!root) {
    return;
  }
  const messages = document.getElementById("messages");
  const stateLine = document.getElementById("state");
  const newButton = document.getElementById("new-messages");
  const olderButton = document.getElementById("older");
  const errorLine = document.getElementById("form-error");
  const form = document.getElementById("chat-form");
  const textInput = document.getElementById("text");
  const sendButton = document.getElementById("send");
  const attachButton = document.getElementById("attach");
  const fileInput = document.getElementById("file");
  const chosenLine = document.getElementById("chosen");
  const micButton = document.getElementById("mic");
  const recStatus = document.getElementById("rec-status");
  // The page's own words and the send form wait for the script:
  // the markup carries both hidden, so a page without JavaScript keeps only the
  // noscript sentence — no "Loading…" over a form that cannot send. Both stand
  // off here, before anything is wired.
  stateLine.hidden = false;
  form.hidden = false;
  const pollUrl = root.dataset.poll;
  const uploadUrl = root.dataset.upload;
  const csrf = root.dataset.csrf;
  // The upload's caps, the routes' own, and the
  // timeout every request carries so a dead connection is noticed.
  const MAX_FILE_BYTES = 12 * 1024 * 1024;
  const MAX_RECORDING_SECS = 600;
  const REQUEST_TIMEOUT_MS = 35000;
  // Uploads get five minutes: 12 MiB in 35 s needs 3 Mbit/s; text and press keep the poll's thirty-five seconds.
  const UPLOAD_TIMEOUT_MS = 5 * 60 * 1000;
  // The day lines, the runs and the clock (chat-days.js): the list and
  // the page's zone go in; the time formatter for the rows and the two walks
  // come back.
  const { TIME, syncDays, syncSenders } = wireDays({
    messages,
    zone: root.dataset.tz,
  });

  // --- the state lines, the poll cursor and the rows ---
  let seq = 0;
  let loaded = false;
  let failures = 0;
  // The oldest row loaded so far: the guard for old rows compares with it, and
  // a page of older messages reaches it down.
  let oldestRow = null;
  // The list sits at the bottom: changes keep it there, replacements, loaded
  // pictures and size changes included.
  let pinned = true;
  const rows = new Map();

  function showState(text) {
    stateLine.textContent = text;
    stateLine.hidden = false;
  }
  function updateState() {
    if (!loaded) {
      showState("Loading…");
    } else if (rows.size === 0) {
      showState("No messages yet. Write or hold the microphone to talk.");
    } else {
      stateLine.hidden = true;
    }
  }
  function atBottom() {
    return messages.scrollTop + messages.clientHeight >= messages.scrollHeight - 24;
  }
  function scrollBottom() {
    messages.scrollTop = messages.scrollHeight;
  }
  // One's own send pins the list to the bottom at the moment of sending
  // because the 201 arrives seconds later, when the user may have scrolled
  // up, and only places its row.
  function pinBottom() {
    pinned = true;
    scrollBottom();
  }

  newButton.addEventListener("click", () => {
    scrollBottom();
    newButton.hidden = true;
  });
  // Only the user's scrolling UP may unpin: our own
  // scrollBottom()'s scroll event comes one frame later, and an image growing
  // the list in between would make atBottom() false and lose the pin.
  let lastScrollTop = 0;
  messages.addEventListener("scroll", () => {
    const top = messages.scrollTop;
    if (top < lastScrollTop) {
      pinned = atBottom();
    } else if (atBottom()) {
      pinned = true;
    }
    lastScrollTop = top;
    if (pinned) {
      newButton.hidden = true;
    }
  });
  // A changed window or form keeps the list at the bottom where it was; the
  // lines between the list and the form shrinking changes the list too.
  window.addEventListener("resize", () => {
    if (pinned) {
      scrollBottom();
    }
  });
  const listObserver = new ResizeObserver(() => {
    if (pinned) {
      scrollBottom();
    }
  });
  listObserver.observe(form);
  listObserver.observe(messages);
  // --- the phone's keyboard (chat-keyboard.js) ---
  wireKeyboard({ root, textInput, scrollBottom, isPinned: () => pinned });

  async function fetchJson(url) {
    const answer = await fetch(url, {
      headers: { accept: "application/json" },
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });
    if (new URL(answer.url).pathname === "/login") {
      throw Object.assign(new Error("the session expired"), { expired: true });
    }
    const body = await answer.json();
    if (!answer.ok) {
      throw Object.assign(new Error(body.error || "the request failed"), {
        notRunning: answer.status === 503,
      });
    }
    return body;
  }

  async function pollLoop() {
    for (;;) {
      try {
        // The first poll waits nothing — an empty chat must not say "Loading…"
        // for twenty seconds; later ones hold until a row arrives.
        const answer = await fetchJson(`${pollUrl}?after=${seq}&wait=${loaded ? 20 : 0}`);
        failures = 0;
        renderAnswer(answer);
      } catch (error) {
        if (error.expired) {
          showLine("Your session has expired.", true);
          return;
        }
        if (error.notRunning) {
          showState("The app chat is not running.");
          return;
        }
        failures += 1;
        if (failures === 2) {
          showState("Not connected. Trying again…");
        }
        await retryWait();
      }
    }
  }

  // The retry wait: three seconds, or the moment the browser comes back online —
  // the online event tries again at once.
  function retryWait() {
    return new Promise((done) => {
      const online = () => {
        window.removeEventListener("online", online);
        clearTimeout(timer);
        done();
      };
      const timer = setTimeout(() => {
        window.removeEventListener("online", online);
        done();
      }, 3000);
      window.addEventListener("online", online);
    });
  }

  // --- the rows: one <li> per message, a changed one replaces its own ---
  function renderAnswer(answer) {
    seq = answer.seq;
    const first = !loaded;
    loaded = true;
    // "At the bottom" is measured BEFORE the list changes.
    pinned = atBottom();
    let added = 0;
    for (const row of answer.messages) {
      if (placeRow(row, first)) {
        added += 1;
      }
    }
    if (first) {
      // The rule about old rows applies only to answers after the first one
      // and compares with the oldest row of that first answer — a send before
      // the first poll must not make the whole history look older.
      for (const row of answer.messages) {
        if (oldestRow === null || row.id < oldestRow) {
          oldestRow = row.id;
        }
      }
    }
    syncDays();
    syncSenders();
    updateState();
    if (pinned) {
      scrollBottom();
    } else if (added) {
      // A new row while the user is up: the button, not a jump; a change
      // never raises it.
      newButton.hidden = false;
    }
    if (first) {
      // The button stands when the first answer says older rows are behind it.
      olderButton.hidden = answer.more !== true;
      // The first batch is not announced: the list becomes polite only after
      // it has been painted.
      setTimeout(() => messages.setAttribute("aria-live", "polite"), 0);
    }
  }

  // One row of the answer: a new row goes in at its place by id, a known one is
  // replaced only when it is newer than the row shown; the rule about old rows
  // compares with the oldest row loaded so far.
  // `quiet` builds the row with `aria-live="off"`. Returns whether a
  // row was added: a change is not an addition, never raising "New messages".
  function placeRow(row, fromFirstAnswer, quiet) {
    const known = rows.get(row.id);
    if (known) {
      if (row.seq <= Number(known.getAttribute("data-seq"))) {
        return false;
      }
      replaceRow(known, row);
      return false;
    }
    if (!fromFirstAnswer && oldestRow !== null && row.id < oldestRow) {
      return false; // older than the oldest row loaded: ignore it
    }
    const item = buildRow(row, quiet);
    rows.set(row.id, item);
    insertRow(item);
    return true;
  }

  // The row goes in at its place by id, whatever the order of arrival.
  function insertRow(item) {
    const id = Number(item.getAttribute("data-id"));
    let before = null;
    for (const row of messages.querySelectorAll(".chat-row")) {
      if (Number(row.getAttribute("data-id")) > id) {
        before = row;
        break;
      }
    }
    if (before) {
      messages.insertBefore(item, before);
    } else {
      messages.append(item);
    }
  }

  function replaceRow(known, row) {
    const focused = document.activeElement;
    const focusedId = focused instanceof HTMLElement ? focused.getAttribute("data-id") : null;
    const fresh = buildRow(row);
    known.replaceWith(fresh);
    rows.set(row.id, fresh);
    if (focusedId !== null && known.contains(focused)) {
      // The focus moves to the same button of the new row, or to the row.
      const same = Array.from(fresh.querySelectorAll(".chat-button")).find(
        (button) => button.getAttribute("data-id") === focusedId,
      );
      (same || fresh).focus();
    }
  }

  function buildRow(row, quiet) {
    const item = document.createElement("li");
    item.className = row.direction === "in" ? "chat-row chat-in" : "chat-row chat-out";
    item.tabIndex = -1;
    if (quiet) item.setAttribute("aria-live", "off"); // out of the announcement, like the day lines
    item.setAttribute("data-id", String(row.id));
    item.setAttribute("data-seq", String(row.seq));
    item.setAttribute("data-at", row.at);
    const sender = document.createElement("span");
    sender.className = "chat-sender";
    sender.textContent = row.direction === "in" ? "You" : "Letopis";
    const time = document.createElement("time");
    time.dateTime = row.at;
    time.textContent = TIME.format(new Date(row.at));
    const meta = para("chat-meta", "");
    meta.append(sender, time);
    item.append(meta);
    appendBody(item, row);
    return item;
  }

  function para(className, text) {
    const element = document.createElement("p");
    element.className = className;
    element.textContent = text;
    return element;
  }

  function appendBody(item, row) {
    const lines = row.lines || [];
    if (row.direction !== "in" && lines.length) {
      for (const line of lines) {
        item.append(lineParagraph(line));
      }
    } else if (row.text) {
      item.append(para("chat-text", row.text));
    }
    for (const sha of row.images || []) {
      if (!/^[0-9a-f]{64}$/.test(sha)) {
        continue;
      }
      const image = document.createElement("img");
      image.className = "chat-image";
      image.src = "/chat/file/" + sha;
      image.alt = "Image";
      // A picture loading keeps the list at the bottom where it was.
      image.addEventListener("load", () => {
        if (pinned) {
          scrollBottom();
        }
      });
      item.append(image);
    }
    const reactions = (row.reactions || []).join(" ");
    if (reactions) {
      item.append(para("chat-reactions", reactions));
    }
    const buttons = row.buttons || [];
    if (buttons.length) {
      const box = document.createElement("div");
      box.className = "chat-buttons";
      buttons.forEach((button, index) => {
        const element = buildButton(button, index === 0);
        wirePress(item, element);
        box.append(element);
      });
      item.append(box);
    }
  }

  // An estimate and an idea line: the drawn icon of the line's kind
  // stands before the text — never an emoji — and the estimate's words "a
  // guess" stay as text after it.
  function lineParagraph(line) {
    const element = para("chat-line", "");
    if (line.kind === "estimate" || line.kind === "idea") {
      element.append(icon(line.kind), " ");
    }
    element.append(document.createTextNode(line.text));
    if (line.kind === "estimate") {
      element.append(document.createTextNode(" (guess)"));
    }
    return element;
  }

  // The buttons under a message: the first is the component's
  // primary-soft — the accent's text and border — the rest are secondary. The
  // pressed one carries `aria-busy` (chat-send.js) and the row is replaced as
  // today when the answer arrives.
  function buildButton(button, first) {
    const element = document.createElement("button");
    element.type = "button";
    element.className = first ? "chat-button btn btn-primary-soft" : "chat-button btn btn-secondary";
    element.setAttribute("data-id", button.id);
    element.textContent = button.label;
    return element;
  }

  // --- the one line under the form, with a Reload when asked ---
  function showLine(text, withReload) {
    errorLine.textContent = "";
    errorLine.append(document.createTextNode(text));
    if (withReload) {
      const reload = document.createElement("button");
      reload.type = "button";
      reload.className = "btn btn-secondary";
      reload.textContent = "Reload";
      reload.addEventListener("click", () => location.reload());
      errorLine.append(" ", reload);
    }
    errorLine.hidden = false;
  }
  function hideLine() {
    errorLine.hidden = true;
    errorLine.textContent = "";
  }

  // --- the row a 201 brought back: shown at once, and the poll replaces it by
  // id. It never moves the poll cursor — the answer's `seq` is the only one
  // — and it follows `pinned` like any other row: the send
  // already pinned the bottom at its moment.
  function showRow(row) {
    const known = rows.get(row.id);
    if (known) {
      if (row.seq > Number(known.getAttribute("data-seq"))) {
        replaceRow(known, row);
      }
    } else {
      placeRow(row, false);
    }
    syncDays();
    syncSenders();
    updateState();
    if (pinned) {
      scrollBottom();
    }
  }

  // --- older messages: the button and its page load live in
  // chat-older.js; the oldest row loaded so far reaches down when an older
  // page comes in — the guard for old rows compares with it.
  function lowerOldestRow(id) {
    oldestRow = oldestRow === null ? id : Math.min(oldestRow, id);
  }
  wireOlder({
    fetchJson,
    pollUrl,
    messages,
    olderButton,
    errorLine,
    showLine,
    hideLine,
    placeRow,
    syncDays,
    syncSenders,
    updateState,
    getOldestRow: () => oldestRow,
    lowerOldestRow,
  });

  // --- the send box, the attach button and the card presses (chat-send.js) ---
  const { wirePress } = wireSend({
    form,
    textInput,
    sendButton,
    attachButton,
    fileInput,
    chosenLine,
    csrf,
    uploadUrl,
    timeoutMs: REQUEST_TIMEOUT_MS,
    uploadTimeoutMs: UPLOAD_TIMEOUT_MS,
    maxFileBytes: MAX_FILE_BYTES,
    pinBottom,
    showLine,
    hideLine,
    showRow,
  });

  // --- the mic (chat-mic.js): the recording, its upload and its retry rows ---
  holdToTalk({
    button: micButton,
    word: document.getElementById("mic-word"),
    seconds: document.getElementById("rec-seconds"),
    status: recStatus,
    unsent: document.getElementById("unsent"),
    pinBottom,
    showLine,
    hideLine,
    showRow,
    uploadUrl,
    csrf,
    uploadTimeoutMs: UPLOAD_TIMEOUT_MS,
    maxSecs: MAX_RECORDING_SECS,
    maxFileBytes: MAX_FILE_BYTES,
  });

  // The list starts empty and quiet: the first batch renders before it is
  // announced, and the loop holds each request until a row arrives.
  messages.setAttribute("aria-live", "off");
  updateState();
  pollLoop();
})();