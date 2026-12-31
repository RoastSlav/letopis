// Letopis chat: the clock, the day lines and the runs of the chat page —
// the user's zone, the formatters that read it, "Today", "Yesterday" and the
// weekday day line with the year when the row is from another year, and the walk
// that groups same-side rows into runs. It is a module like `chat-mic.js` and
// gets the message list and the page's zone through [`wireDays`]'s parameters.

/**
 * Wires the day lines and the runs over the message list.
 *
 * - `messages` — the message list the rows and the day lines stand in.
 * - `zone` — the page's zone name, `undefined` when the zone has no IANA name.
 *
 * @returns the `TIME` formatter (24-hour HH:MM) the rows read, `syncDays` (the
 *   day-line walk) and `syncSenders` (the run walk).
 */
export function wireDays({ messages, zone }) {
  // The user's zone: the page's `data-tz` when the
  // zone has an IANA name; both formatters take it as `timeZone`, and a bad
  // one is caught so the browser's zone stands. The page is English, so the
  // words read en-GB. The time is 24-hour HH:MM.
  const ZONE = zone || undefined;
  function intl(options) {
    try {
      return new Intl.DateTimeFormat("en-GB", { ...options, timeZone: ZONE });
    } catch (error) {
      return new Intl.DateTimeFormat("en-GB", options);
    }
  }
  const TIME = intl({ hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  // The day lines: "Today", "Yesterday", then the
  // weekday, day and month — "Mon 7 Dec" — and the year added when the row is
  // from another year than now, so two days with one name never share a line.
  // The year line is the day line plus the year, never a comma between them: "Mon 7 Dec 2025". The days are compared in the user's zone,
  // never the browser's.
  const DAY = intl({ weekday: "short", day: "numeric", month: "short" });
  const YEAR = intl({ year: "numeric" });
  // The year, month and day of one moment in the user's zone, read from the
  // formatter's own parts.
  const DAY_PARTS = intl({ year: "numeric", month: "2-digit", day: "2-digit" });
  // A run of rows by the same side within five minutes: the rows of
  // a run stand 0.25 rem apart and the sender's name hides after the first.
  const RUN_SECS = 5 * 60;

  // The calendar day of one moment in the user's zone, from the formatter's
  // own parts.
  function dayParts(date) {
    const parts = { year: 0, month: 0, day: 0 };
    for (const part of DAY_PARTS.formatToParts(date)) {
      if (part.type === "year") {
        parts.year = Number(part.value);
      } else if (part.type === "month") {
        parts.month = Number(part.value);
      } else if (part.type === "day") {
        parts.day = Number(part.value);
      }
    }
    return parts;
  }

  // One calendar day back: `Date.UTC` rolls day 0 into the last day of the
  // month before, so this is calendar arithmetic, never a minus of 24 hours.
  function yesterdayOf(parts) {
    const day = new Date(Date.UTC(parts.year, parts.month - 1, parts.day - 1));
    return {
      year: day.getUTCFullYear(),
      month: day.getUTCMonth() + 1,
      day: day.getUTCDate(),
    };
  }

  function dayText(at) {
    const date = new Date(at);
    const row = dayParts(date);
    const now = dayParts(new Date());
    if (row.year === now.year && row.month === now.month && row.day === now.day) {
      return "Today";
    }
    const yesterday = yesterdayOf(now);
    if (
      row.year === yesterday.year &&
      row.month === yesterday.month &&
      row.day === yesterday.day
    ) {
      return "Yesterday";
    }
    return row.year === now.year
      ? DAY.format(date)
      : DAY.format(date) + " " + YEAR.format(date);
  }

  // One line stands before the first row and between two days: the walk takes
  // each row's day and the date line directly before it (if any) — a day
  // differing from `previous` must have a line with that text (create or
  // correct it), a day equal to `previous` has its line removed, and a second
  // line directly before another line is removed too. Nothing that is right
  // already is touched. The day lines stay out of the
  // announcement: `aria-live="off"` overrides the
  // list's polite region, so the changed "Today"/"Yesterday" at midnight is
  // never read out, while the line itself stays in the accessibility tree.
  function syncDays() {
    let previous = null;
    for (const item of messages.querySelectorAll(".chat-row")) {
      const day = dayText(item.getAttribute("data-at"));
      const line = item.previousElementSibling;
      const stacked =
        line !== null && line.classList.contains("chat-day")
          ? line.previousElementSibling
          : null;
      if (stacked !== null && stacked.classList.contains("chat-day")) {
        stacked.remove();
      }
      if (day !== previous) {
        if (line !== null && line.classList.contains("chat-day")) {
          if (line.textContent !== day) {
            line.textContent = day;
          }
        } else {
          const separator = document.createElement("li");
          separator.className = "chat-day";
          // Out of the announcement.
          separator.setAttribute("aria-live", "off");
          separator.textContent = day;
          messages.insertBefore(separator, item);
        }
      } else if (line !== null && line.classList.contains("chat-day")) {
        line.remove();
      }
      previous = day;
    }
  }

  // The sender's name: it stands on the first row of
  // a run of same-side rows at most five minutes apart — either direction,
  // `Math.abs` — and a day line ends any run, so 23:58 and 00:01 never share
  // one: the second row carries its name and its full distance. The hidden
  // name is still there for screen readers; the run's rows stand 0.25 rem
  // apart (the class `chat-run`), the rest the list's 0.75 rem.
  function syncSenders() {
    let side = null;
    let at = 0;
    for (const child of messages.children) {
      if (child.classList.contains("chat-day")) {
        side = null; // a day line ends any run
        continue;
      }
      if (!child.classList.contains("chat-row")) {
        continue;
      }
      const now = child.classList.contains("chat-in") ? "in" : "out";
      const secs = new Date(child.getAttribute("data-at")).getTime() / 1000;
      const run = side === now && Math.abs(secs - at) <= RUN_SECS;
      child.classList.toggle("chat-run", run);
      child.querySelector(".chat-sender").classList.toggle("visually-hidden", run);
      side = now;
      at = secs;
    }
  }

  return { TIME, syncDays, syncSenders };
}
