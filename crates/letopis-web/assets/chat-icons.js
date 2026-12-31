// The chat's drawn icons: the estimate's wave and the idea's bulb,
// where the old rows carried a "~" and an emoji. Every shape follows the frame
// of `src/icons.rs` — 20 px, `currentColor` stroke 1.75 wide, round ends and
// joins, no fill, `aria-hidden` — built with createElementNS, so no markup ever
// comes from the conversation.

const SVG_NS = "http://www.w3.org/2000/svg";

// The frame's attributes, once: the shapes never carry a fill or a stroke of
// their own, and the icon is hidden from assistive technology — the words
// beside it say what it means.
const FRAME = [
  ["width", "20"],
  ["height", "20"],
  ["viewBox", "0 0 20 20"],
  ["fill", "none"],
  ["stroke", "currentColor"],
  ["stroke-width", "1.75"],
  ["stroke-linecap", "round"],
  ["stroke-linejoin", "round"],
  ["aria-hidden", "true"],
  ["focusable", "false"],
];

// The paths of each drawn icon, keyed by the line's own kind from the routes.
const SHAPES = {
  // The wave: a rough estimate.
  estimate: ["M3 10 C5.5 7 7.5 7 10 10 C12.5 13 14.5 13 17 10"],
  // The bulb: an idea that is not stored.
  idea: [
    "M10 2.75 A4.75 4.75 0 0 1 12.9 11.2 L12.4 13 H7.6 L7.1 11.2 A4.75 4.75 0 0 1 10 2.75 Z",
    "M8.25 15.25 H11.75",
    "M9 17.25 H11",
  ],
};

/**
 * One drawn icon as an `<svg>` element in the frame above. An unknown name
 * builds the empty frame — nothing is ever drawn from free text.
 *
 * @param {string} name — the line's kind: "estimate" or "idea".
 * @returns {SVGElement} the icon, hidden from assistive technology.
 */
export function icon(name) {
  const svg = document.createElementNS(SVG_NS, "svg");
  for (const [attribute, value] of FRAME) {
    svg.setAttribute(attribute, value);
  }
  for (const d of SHAPES[name] || []) {
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", d);
    svg.append(path);
  }
  return svg;
}
