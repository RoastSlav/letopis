// The one-time token's Copy button: the page works without this —
// the button is hidden in the html and the user selects the field by hand.
// The script only adds comfort: selecting on focus works with or without the
// clipboard, and the button stands only when the clipboard API exists. A good
// copy says "Copied" in the button's live text for two seconds; a refused one
// says "Select and copy it." and stays until the field gets the focus or Copy
// is pressed again. No framework, no library.

const field = document.getElementById("token-field");
const button = document.querySelector("[data-copy-token]");

if (field !== null) {
  // The token is selected on focus — also where there is no clipboard, so one
  // Ctrl+C takes all of it either way — and the focus resets the button's
  // words.
  field.addEventListener("focus", () => {
    field.select();
    reset();
  });
}

if (field !== null && button !== null && navigator.clipboard !== undefined) {
  button.hidden = false;
  button.addEventListener("click", () => {
    navigator.clipboard
      .writeText(field.value)
      .then(() => say("Copied", 2000))
      .catch(() => say("Select and copy it.", 0));
  });
}

// The button's own words: `millis` 0 keeps them until the focus resets them;
// the live text (aria-live on the button) carries the result to a screen
// reader too. Pressing Copy again clears the running timer first.
let timer = 0;

function say(text, millis) {
  clearTimeout(timer);
  button.textContent = text;
  if (millis > 0) {
    timer = setTimeout(() => {
      button.textContent = "Copy";
    }, millis);
  }
}

function reset() {
  if (button !== null) {
    say("Copy", 0);
  }
}