// Hold-to-talk for the chat page: the recording code lives here and
// gets everything it needs through [`holdToTalk`]'s parameters, so the page's
// script stays the one that talks to the routes. No framework, and every word it
// shows is set with `textContent`.

/**
 * Wires the mic button: a press (pointer, Space or Enter) starts a recording and
 * the same release stops it; the blob goes to the upload route and a recording
 * that could not be sent stays behind a "Send again" button.
 *
 * - `button` — the mic button, `word` and `seconds` — the spans inside it (the
 *   seconds are `aria-hidden`: the running count is never announced),
 *   `status` — the `role="status"` line, `unsent` — the container of the
 *   recordings that could not be sent.
 * - `pinBottom` — pins the message list to the bottom at the moment of sending.
 * - `showLine`/`hideLine`/`showRow` — the page's line and row helpers.
 * - `uploadUrl`, `csrf`, `uploadTimeoutMs` — the page's upload plumbing; the
 *   upload gets five minutes.
 * - `maxSecs`, `maxFileBytes` — the recording's caps, the routes' own.
 *
 * Every recording carries its key: one `crypto.randomUUID()` made on
 * the first attempt and kept with the recording until it is stored, so "Send
 * again" files once.
 */
export function holdToTalk({
  button,
  word,
  seconds,
  status,
  unsent,
  pinBottom,
  showLine,
  hideLine,
  showRow,
  uploadUrl,
  csrf,
  uploadTimeoutMs,
  maxSecs,
  maxFileBytes,
}) {
  let recorder = null;
  let recording = false;
  let starting = false;
  let starter = null;
  let startToken = 0;
  let spaceHeld = false;
  let stopRequested = false;
  let cancelRequested = false;
  let startedAt = 0;
  let timer = null;
  let selfStop = null;
  let stream = null;
  let recordMime = "";
  let wordTimer = null;

  function micAvailable() {
    return Boolean(navigator.mediaDevices && navigator.mediaDevices.getUserMedia);
  }
  if (!micAvailable()) {
    button.disabled = true;
    button.title = "needs https";
  }

  // The recording's key: a browser without `crypto.randomUUID` has no
  // key, and the upload works as before.
  function newKey() {
    return typeof crypto !== "undefined" && crypto.randomUUID ? crypto.randomUUID() : null;
  }

  function recorderMime() {
    const candidates = [
      "audio/webm;codecs=opus",
      "audio/webm",
      "audio/ogg;codecs=opus",
      "audio/mp4",
    ];
    return candidates.find((type) => MediaRecorder.isTypeSupported(type)) || "";
  }

  // The words of a moment: they go after five seconds and leave no empty line
  //.
  const MOMENTS = [
    "Recording stopped",
    "Recording cancelled.",
    "Hold the button while you talk.",
  ];
  function say(text) {
    clearTimeout(wordTimer);
    status.textContent = text;
    status.hidden = text === "";
    if (MOMENTS.includes(text)) {
      wordTimer = setTimeout(() => {
        status.textContent = "";
        status.hidden = true;
      }, 5000);
    }
  }

  function stopTracks() {
    if (!stream) {
      return;
    }
    stream.getTracks().forEach((track) => track.stop());
    stream = null;
  }

  function showIdle() {
    button.classList.remove("recording");
    word.textContent = "Hold to talk";
    seconds.textContent = "";
  }

  // A recording begins on the press named `by`; only that same press ends it.
  // A second press while a permission is pending starts fresh: the newest
  // press is the one that counts and an older one is dropped
  //. An old error line does not stand beside a new recording.
  async function startRecording(by) {
    if (recording || !micAvailable()) {
      return;
    }
    const token = ++startToken;
    starting = true;
    starter = by;
    stopRequested = false;
    cancelRequested = false;
    hideLine();
    let media;
    try {
      media = await navigator.mediaDevices.getUserMedia({ audio: true });
    } catch (error) {
      if (token !== startToken) {
        return; // a newer press took over
      }
      starting = false;
      starter = null;
      showLine("The microphone was refused. Check the browser's permission.");
      return;
    }
    if (token !== startToken) {
      media.getTracks().forEach((track) => track.stop());
      return; // a newer press took over
    }
    if (cancelRequested) {
      media.getTracks().forEach((track) => track.stop());
      starting = false;
      starter = null;
      say("Recording cancelled.");
      return;
    }
    if (stopRequested) {
      // The press ended while the permission was being asked: nothing is recorded.
      media.getTracks().forEach((track) => track.stop());
      starting = false;
      starter = null;
      say("Hold the button while you talk.");
      return;
    }
    stream = media;
    recordMime = recorderMime();
    try {
      const options = { audioBitsPerSecond: 64000 };
      if (recordMime) {
        options.mimeType = recordMime;
      }
      recorder = new MediaRecorder(stream, options);
      const chunks = [];
      recorder.ondataavailable = (event) => {
        if (event.data.size) {
          chunks.push(event.data);
        }
      };
      recorder.onstop = () => finishRecording(chunks);
      recorder.onerror = () => failRecording();
      startedAt = Date.now();
      recording = true;
      button.classList.add("recording");
      word.textContent = "Recording";
      seconds.textContent = "0 s";
      say("Recording");
      timer = setInterval(() => {
        // The running seconds stand in the aria-hidden span: the status line
        // announces the start and the end, not every half second.
        seconds.textContent = `${Math.round((Date.now() - startedAt) / 1000)} s`;
      }, 500);
      // At the cap the recording stops by itself and goes; its length never
      // passes the cap.
      selfStop = setTimeout(() => {
        if (recording) {
          endRecording(true);
        }
      }, maxSecs * 1000);
      recorder.start();
    } catch (error) {
      failRecording();
    }
    starting = false;
  }

  // End a recording: `send` posts what was recorded, `false` drops it and says
  // so. The recorder stops before the tracks do.
  function endRecording(send) {
    if (!recording) {
      return;
    }
    recording = false;
    starter = null;
    clearInterval(timer);
    clearTimeout(selfStop);
    showIdle();
    if (send) {
      say("Recording stopped");
      recorder.stop();
    } else {
      recorder.onstop = null;
      say("Recording cancelled.");
      recorder.stop();
    }
    stopTracks();
  }

  function failRecording() {
    if (recorder) {
      recorder.onstop = null;
      recorder = null;
    }
    recording = false;
    starter = null;
    clearInterval(timer);
    clearTimeout(selfStop);
    showIdle();
    say("");
    stopTracks();
    showLine("The recording failed. Check the microphone and try again.");
  }

  function finishRecording(chunks) {
    recorder = null;
    const secs = Math.min((Date.now() - startedAt) / 1000, maxSecs);
    if (secs < 0.4) {
      say("Hold the button while you talk.");
      return;
    }
    postRecording(new Blob(chunks, { type: recordMime || "audio/webm" }), secs);
  }

  // A release from the press that started the recording ends it; a release
  // before it began is remembered, and a release from another press does
  // nothing — only the same one stops it. A release of
  // another source does not cancel a pending start either.
  function release(by) {
    if (recording) {
      if (starter === by) {
        endRecording(true);
      }
      return;
    }
    if (starter === by) {
      stopRequested = true;
    }
  }

  button.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) {
      return; // only the primary button starts
    }
    button.setPointerCapture(event.pointerId);
    startRecording("pointer");
  });
  button.addEventListener("pointerup", () => release("pointer"));
  button.addEventListener("pointercancel", () => release("pointer"));
  button.addEventListener("lostpointercapture", () => release("pointer"));
  button.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || event.repeat) {
      return;
    }
    event.preventDefault();
    if (recording && starter === "enter") {
      endRecording(true);
    } else if (!recording) {
      startRecording("enter");
    }
  });

  function spaceFocused() {
    const active = document.activeElement;
    return active === button || active === document.body || active === null;
  }
  document.addEventListener("keydown", (event) => {
    if (event.code !== "Space" || event.repeat || !spaceFocused()) {
      return;
    }
    if (event.ctrlKey || event.altKey || event.metaKey) {
      return;
    }
    event.preventDefault();
    spaceHeld = true;
    startRecording("space");
  });
  document.addEventListener("keyup", (event) => {
    if (event.code !== "Space" || !spaceHeld) {
      return;
    }
    event.preventDefault();
    spaceHeld = false;
    release("space");
  });
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") {
      return;
    }
    if (recording) {
      endRecording(false);
    } else if (starting) {
      cancelRequested = true;
    }
  });

  // A held recording ends and goes when the window loses focus; the held Space
  // is forgotten either way. A recording still opening is stopped too unless
  // Enter toggled it, which a blur does not end; a hidden page ends every
  // recording and every pending start.
  function leavePage(all) {
    spaceHeld = false;
    if (starting && (all || starter !== "enter")) {
      stopRequested = true;
    }
    if (recording && (all || starter !== "enter")) {
      endRecording(true);
    }
  }
  window.addEventListener("blur", () => leavePage(false));
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
      leavePage(true);
    }
  });

  // The recording's upload: the file is named voice.webm, the length, the key
  // and the mime are form fields and the mime is the recorder's. A
  // recording that could not be sent stands in its own row behind "Send again"
  // and "Discard" — no other message removes it, and the Reload of a 403 or an
  // expired session stays visible beside it. The key is
  // made on the first attempt (`key` undefined) and kept with the recording, so
  // a retry files once.
  async function postRecording(blob, secs, row, key) {
    if (secs > maxSecs) {
      showLine("That recording is too long.");
      return;
    }
    if (blob.size > maxFileBytes) {
      showLine("That recording is over 12 MiB.");
      return;
    }
    const sendKey = key === undefined ? newKey() : key;
    const data = new FormData();
    data.append("file", blob, "voice.webm");
    data.append("duration", String(secs));
    if (sendKey !== null) {
      data.append("key", sendKey);
    }
    // The send pins the bottom at its moment, not when the 201 arrives (fix
    // the user may have scrolled up meanwhile.
    pinBottom();
    let answer;
    try {
      answer = await fetch(uploadUrl, {
        method: "POST",
        headers: { "x-csrf-token": csrf },
        body: data,
        signal: AbortSignal.timeout(uploadTimeoutMs),
      });
    } catch (error) {
      settle(blob, secs, row, "Could not reach Letopis. The recording is still here.", sendKey);
      return;
    }
    if (new URL(answer.url).pathname === "/login") {
      showLine("Your session has expired.", true);
      settle(blob, secs, row, "Your session has expired.", sendKey);
      return;
    }
    let body = null;
    try {
      body = await answer.json();
    } catch (error) {
      body = null;
    }
    if (answer.ok) {
      // A 201 with an unreadable body: the recording counts as sent and
      // nothing throws.
      hideLine();
      settle(blob, secs, row, null, sendKey);
      if (body && body.message) {
        showRow(body.message);
      }
      return;
    }
    const words = (body && body.error) || "The recording could not be sent.";
    if (answer.status === 403) {
      showLine(words, true);
    }
    settle(blob, secs, row, words, sendKey);
  }

  // Settle an unsent recording: `null` words mean it went — the row goes, and its
  // key with it; words mean it stands — a first failure keeps a new row with the
  // key, a retry updates its own.
  function settle(blob, secs, row, words, key) {
    if (words === null) {
      if (row) {
        row.remove();
        if (!unsent.childNodes.length) {
          unsent.hidden = true;
        }
      }
      return;
    }
    if (row) {
      row.firstChild.textContent = words;
      const again = row.querySelector("button");
      if (again) {
        again.removeAttribute("aria-disabled");
      }
      return;
    }
    keepUnsent(blob, secs, words, key);
  }

  function keepUnsent(blob, secs, words, key) {
    const row = document.createElement("p");
    row.className = "chat-unsent-row";
    const text = document.createElement("span");
    text.textContent = words;
    const again = document.createElement("button");
    again.type = "button";
    again.className = "btn btn-secondary";
    again.textContent = "Send again";
    again.addEventListener("click", () => {
      if (again.getAttribute("aria-disabled") === "true") {
        return; // one post at a time: a double click sends once
      }
      again.setAttribute("aria-disabled", "true");
      postRecording(blob, secs, row, key);
    });
    const discard = document.createElement("button");
    discard.type = "button";
    discard.className = "btn btn-quiet";
    discard.textContent = "Discard";
    discard.addEventListener("click", () => {
      row.remove();
      if (!unsent.childNodes.length) {
        unsent.hidden = true;
      }
    });
    row.append(text, again, discard);
    unsent.append(row);
    unsent.hidden = false;
  }
}