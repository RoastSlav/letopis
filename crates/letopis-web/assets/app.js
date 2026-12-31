// Letopis web UI: the one helper every page reuses. A
// submit that goes answers at once: the check for a running submit comes first,
// the pressed button carries aria-disabled at once and aria-busy after 300 ms —
// the CSS spinner then shows in the button's left padding, and the button's
// width never changes — and each form has its own 15 s timer that frees only
// that form's button, so a download never leaves a dead one. It never sets
// `disabled`: the button's name=value must still go with the post (Preview and
// Save share a form). A persisted page (Back) frees every busy form. The chat's
// form keeps its own script. No framework, no other script; the one
// question the browser asks is the edit form's leave guard below — a
// page that must ask has a page of its own.

// The buttons and the 15 s timer this script marked, per form, so each form's
// timer frees only its own — and an old timer never frees a newer submit.
const markedByForm = new Map();
const timerByForm = new Map();

function release(form) {
  clearTimeout(timerByForm.get(form));
  timerByForm.delete(form);
  form.removeAttribute("data-busy");
  for (const button of markedByForm.get(form) ?? []) {
    button.removeAttribute("aria-busy");
    button.removeAttribute("aria-disabled");
  }
  markedByForm.delete(form);
}

document.addEventListener("submit", (event) => {
  const form = event.target;
  if (form.id === "chat-form") {
    return; // the chat's form keeps its own script
  }
  if (form.hasAttribute("data-busy")) {
    event.preventDefault(); // one submit at a time: a second click posts once
    return;
  }
  form.setAttribute("data-busy", "true");
  // The form's own 15 s timer, started here so it runs even when there is no
  // submitter: it frees only this form's button, and release clears its id.
  timerByForm.set(form, setTimeout(() => release(form), 15000));
  const button = event.submitter;
  if (button === null) {
    return; // a form without any submit button: nothing to mark
  }
  button.setAttribute("aria-disabled", "true");
  // Enter passes the form's first submit button, so it lands here too.
  const marked = markedByForm.get(form) ?? [];
  marked.push(button);
  markedByForm.set(form, marked);
  setTimeout(() => {
    // The form's own marked list, read at the callback: a button already freed
    // (a freed one is gone from the map) never gets a spinner afterwards.
    if (markedByForm.get(form)?.includes(button)) {
      button.setAttribute("aria-busy", "true"); // the spinner
    }
  }, 300);
});

window.addEventListener("pageshow", (event) => {
  if (event.persisted) {
    for (const form of document.querySelectorAll("form[data-busy]")) {
      release(form); // Back from the cache: no dead button
    }
  }
});

// The More sheet: opened on a phone, the window widens past 60rem —
// the sheet would stay in the top layer over the content; hide it. Opening
// and closing the sheet needs no script: the browser's own popover does it.
const wideScreen = window.matchMedia("(min-width: 60rem)");
wideScreen.addEventListener("change", (event) => {
  if (event.matches) {
    for (const sheet of document.querySelectorAll("[popover]")) {
      sheet.hidePopover();
    }
  }
});

// The leave guard: a form marked `data-guard` asks through the
// browser's own `beforeunload` when it holds text that is not saved —
// `data-guard="dirty"` always asks (the render holds typed text as its
// values), any other marked form asks only when a field holds something the
// server did not send — a select's options' `selected` against their
// `defaultSelected`, a box's `checked` against its `defaultChecked`, every
// other control's `value` against its `defaultValue` (Firefox puts typed text
// back after a reload, so the values found at load are not the server's) —
// and never while one of its submits is running. When the user cancels
// leaving, no form stays busy in this turn: the cancelled navigation's forms
// are freed a tick after the `preventDefault`.
window.addEventListener("beforeunload", (event) => {
  for (const form of document.querySelectorAll("form[data-guard]")) {
    if (form.hasAttribute("data-busy")) {
      continue; // a submit is running: the page is going anyway
    }
    if (form.getAttribute("data-guard") === "dirty") {
      event.preventDefault();
      freeBusyForms();
      return;
    }
    for (const field of form.elements) {
      if (changedFromServer(field)) {
        event.preventDefault();
        freeBusyForms();
        return;
      }
    }
  }
});

// Whether a field holds something the server did not send: a select compares every option's `selected` with its
// `defaultSelected` — a select and a button carry no `defaultValue` the
// browsers agree on, and the options carrying `selected` in the markup are
// what the server sent; a box compares `checked` with `defaultChecked`; every
// other control with the `defaultValue` it actually has — a button has none
// and a hidden field never changes, so neither reads as changed.
function changedFromServer(field) {
  if (field instanceof HTMLSelectElement) {
    return [...field.options].some((option) => option.selected !== option.defaultSelected);
  }
  if (field.type === "checkbox" || field.type === "radio") {
    return field.checked !== field.defaultChecked;
  }
  return "defaultValue" in field && field.type !== "hidden" && field.value !== field.defaultValue;
}

// The user cancelled leaving: every form marked busy in this turn is freed a
// tick later — its navigation was cancelled, so its button must not stay dead
// until its own 15 s timer.
function freeBusyForms() {
  setTimeout(() => {
    for (const form of document.querySelectorAll("form[data-busy]")) {
      release(form);
    }
  }, 0);
}