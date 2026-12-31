// Letopis chat: the "Show older messages" button — the page below the
// oldest row held, loaded on the click. It is a module like `chat-mic.js` and
// gets everything it needs through [`wireOlder`]'s parameters; the rows go in
// through the page's own `placeRow`, and the poll's `seq` never moves: the
// button asks for history, not for new rows.

/**
 * Wires the older-messages button.
 *
 * - `fetchJson`, `pollUrl` — the poll's request helper and its URL.
 * - `messages`, `olderButton` — the message list and the button above it.
 * - `errorLine`, `showLine`/`hideLine` — the one line under the form.
 * - `placeRow`, `syncDays`, `syncSenders`, `updateState` — the page's row walks.
 * - `getOldestRow`/`lowerOldestRow` — the oldest row loaded so far: read for the
 *   `before` cursor, reached down as the pages come in.
 */
export function wireOlder({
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
  getOldestRow,
  lowerOldestRow,
}) {
  // One page of older messages loads at a time.
  let loading = false;
  const FAILED = "Older messages could not be loaded. Try again.";

  async function loadOlder() {
    if (loading || getOldestRow() === null) {
      return;
    }
    loading = true;
    // Busy while it loads: the shared busy look, and no second request — the
    // guard above takes the second click.
    olderButton.setAttribute("aria-busy", "true");
    // A failed line from an earlier try goes when this try starts.
    if (errorLine.textContent === FAILED) {
      hideLine();
    }
    let answer;
    try {
      answer = await fetchJson(`${pollUrl}?before=${getOldestRow()}`);
    } catch (error) {
      loading = false;
      olderButton.removeAttribute("aria-busy");
      // An expired session shows the page's own words with Reload, never
      // "Try again".
      if (error.expired) {
        showLine("Your session has expired.", true);
        return;
      }
      showLine(FAILED, false);
      return;
    }
    loading = false;
    olderButton.removeAttribute("aria-busy");
    const height = messages.scrollHeight;
    const top = messages.scrollTop;
    for (const row of answer.messages || []) {
      lowerOldestRow(row.id);
      placeRow(row, false, true);
    }
    syncDays();
    syncSenders();
    updateState();
    let next = top + messages.scrollHeight - height;
    if (answer.more !== true) {
      // The last page: the button leaves before the scroll is restored, and
      // the place it took in the column is counted, so the rows do not jump;
      // when it had the focus, the focus goes to the list, not to the page.
      const focused = document.activeElement === olderButton;
      const above = messages.getBoundingClientRect().top;
      olderButton.hidden = true;
      next -= above - messages.getBoundingClientRect().top;
      if (focused) {
        messages.focus();
      }
    }
    messages.scrollTop = next;
  }

  olderButton.addEventListener("click", () => loadOlder());
}
