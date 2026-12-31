// The restart wait: poll /healthz every 1500 ms. The
// page carries the process's start mark (data-start); done when the probe
// answers with a different mark, or — no mark, or no header — after it went
// down once and is up again. 660 s in both cases. CSP `default-src 'self'`.
const POLL_MS = 1500;
const GIVE_UP_MS = 660000;
const started = Date.now();
const wait = document.getElementById("restart-wait");
const waited = document.getElementById("restart-waited");
const bar = document.getElementById("restart-bar");
const giveup = document.getElementById("restart-giveup");
const mark = wait.dataset.start || null;
let seenDown = false;
let shown = 0;

/// One state per poll: down first, then done, then the work finishes.
function stateText(down, done) {
  if (down) return "Restarting…";
  if (done) return "Back. Taking you to Settings.";
  return "Finishing running work…";
}

/// The waited time: seconds under a minute, "2 min 10 s" from 60 s up.
function waitedText(seconds) {
  if (seconds < 60) {
    return "Waiting: " + seconds + " s";
  }
  const minutes = Math.floor(seconds / 60);
  return "Waiting: " + minutes + " min " + (seconds % 60) + " s";
}

/// The status line takes the text only when it differs, so a screen reader
/// never hears the same state every 1.5 s.
function say(text) {
  if (wait.textContent !== text) {
    wait.textContent = text;
  }
}

async function poll() {
  const elapsed = Date.now() - started;
  if (elapsed >= GIVE_UP_MS) {
    bar.hidden = true;
    say("Not back yet.");
    if (giveup) giveup.hidden = false;
    return;
  }
  const seconds = Math.floor(elapsed / 1000);
  if (waited && seconds >= shown + 10) {
    shown = seconds;
    waited.hidden = false;
    waited.textContent = waitedText(seconds);
  }
  let down = false;
  let header = null;
  try {
    const response = await fetch("/healthz", {
      cache: "no-store",
      signal: AbortSignal.timeout(5000),
    });
    down = response.status !== 200;
    header = response.headers.get("x-letopis-start");
  } catch {
    down = true;
  }
  if (down) {
    seenDown = true;
  }
  const done = mark !== null && header !== null ? header !== mark : seenDown;
  say(stateText(down, done));
  if (done && !down) {
    location.replace("/settings");
    return;
  }
  setTimeout(poll, POLL_MS);
}

bar.hidden = false;
poll();
