// The phone's keyboard and the landscape screen: the document is exactly as high as the screen, so scrollIntoView
// has nothing to scroll and the form stays under the keyboard. While a coarse
// pointer's keyboard covers the screen the chat section leaves the document
// flow — the `keyboard` class — and takes the visual viewport's own height and
// top. "Covered" is measured against the landscape baseline: the largest
// window.innerHeight seen at the current width, read once when the script
// starts and renewed when the width changes (a rotation) — never a fixed
// number, which every landscape phone fails. The viewport's scroll does
// nothing while the page is zoomed.

/**
 * Wires the keyboard state of the chat section.
 *
 * - `root` — the chat section; `textInput` — the message box.
 * - `scrollBottom` — scrolls the message list to its bottom.
 * - `isPinned` — whether the list is pinned to the bottom.
 *
 * A tap on Send, Attach or a card button takes the text box's focus first, and
 * taking the class off at that moment would move the button away from under
 * the finger — the tap would be lost. The closing keyboard's resize cleans up.
 */
export function wireKeyboard({ root, textInput, scrollBottom, isPinned }) {
  // The landscape baseline: read once when the script starts, so it is known
  // before the first keyboard; the keyboard opening only shrinks the height,
  // so the largest seen at the current width is the uncovered screen's.
  let baseWidth = window.innerWidth;
  let baseHeight = window.innerHeight;
  function keyboardOpen() {
    const width = window.innerWidth;
    if (width !== baseWidth) {
      baseWidth = width;
      baseHeight = window.innerHeight;
    } else if (window.innerHeight > baseHeight) {
      baseHeight = window.innerHeight;
    }
    const viewport = window.visualViewport;
    const height = viewport ? viewport.height : window.innerHeight;
    const covered =
      window.matchMedia("(pointer: coarse)").matches &&
      height < baseHeight * 0.75 &&
      (viewport?.scale ?? 1) < 1.05;
    if (covered && (document.activeElement === textInput || root.classList.contains("keyboard"))) {
      root.classList.add("keyboard");
      root.style.setProperty("--chat-height", `${height}px`);
      root.style.setProperty("--chat-top", `${viewport ? viewport.offsetTop : 0}px`);
      if (isPinned()) {
        scrollBottom();
      }
    } else if (!covered) {
      root.classList.remove("keyboard");
      root.style.removeProperty("--chat-height");
      root.style.removeProperty("--chat-top");
      if (document.activeElement === textInput && window.innerHeight < 500) {
        root.scrollIntoView({ block: "start" });
      }
    }
  }
  // The viewport's scroll does nothing while the page is zoomed: a pan of a zoomed page must not take the class off or move
  // the box under the finger. The resize stands as it is.
  function viewportMoved() {
    if ((window.visualViewport?.scale ?? 1) >= 1.05) {
      return;
    }
    keyboardOpen();
  }
  window.addEventListener("resize", keyboardOpen);
  if (window.visualViewport) {
    window.visualViewport.addEventListener("resize", keyboardOpen);
    window.visualViewport.addEventListener("scroll", viewportMoved);
  }
  textInput.addEventListener("focus", keyboardOpen);
}
