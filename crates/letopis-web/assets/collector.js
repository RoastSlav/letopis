// Letopis collector settings: each field's value shows only while its
// select says "Set here" — the value's wrapper is hidden, never disabled, so
// every value is posted and comes back with "Set here". Without this script every
// value stays visible and "Use the computer's own file" still wins on save. No
// inline script (the CSP is `default-src 'self'`) and no HTML built here: the
// script reads `data-` attributes and sets `hidden`.
document.addEventListener("DOMContentLoaded", () => {
  for (const field of document.querySelectorAll("[data-field]")) {
    const select = field.querySelector("select");
    const value = field.querySelector("[data-value]");
    if (!select || !value) continue;
    const sync = () => {
      value.hidden = select.value !== "set";
    };
    select.addEventListener("change", sync);
    // The browser may restore a select on a reload (bfcache); the state follows
    // it there too, so a value is never left hidden while it counts.
    window.addEventListener("pageshow", sync);
    sync();
  }
});
