// The measured page checks: the crawl that finds every page by
// following links from Home (ids never hard-coded), and the in-page measure
// every page stands against — the UI check's measure,
// plus the name check, the phone's 44 px primary controls and the zoom and
// no-JavaScript checks.
import type { Page } from '@playwright/test';

/** The measure's knobs, one per concern. */
export type Measure = {
  /** The smallest tap target in px; 0 disables the check. */
  tap: number;
  /** The smallest primary control in px; 0 disables it. */
  primary: number;
  /** Whether every button and link must have a name. */
  names: boolean;
  /** Whether the menu and the main's own controls must be visible. */
  zoom: boolean;
};

/** The measure at their tap size: overflow, targets, labels,
 * names, contrast and injected markup. */
export const measured: Measure = { tap: 24, primary: 0, names: true, zoom: false };

/** The measure at 1280: the same, and nothing at 44 px. */
export const wide: Measure = { tap: 24, primary: 0, names: true, zoom: false };

/** The measure at 390: the same, and the primary controls at 44 px. */
export const phone: Measure = { tap: 24, primary: 44, names: true, zoom: false };

/** The measure of the doubled text and no-JavaScript views: overflow,
 * the menu and the main's controls visible. */
export const zoomed: Measure = { tap: 0, primary: 0, names: false, zoom: true };

/**
 * The crawl: every page found by following the links from where the page
 * stands, ids deduped by their pattern — a path with an id stands twice, a
 * path with a query once, a plain path once. The control routes and the
 * static assets are never followed.
 */
export async function crawl(page: Page): Promise<string[]> {
  const links = () =>
    page.$$eval('a[href^="/"]', (anchors) =>
      anchors.map((anchor) => anchor.getAttribute('href')?.split('#')[0] ?? ''),
    );
  const todo = [...new Set(await links())];
  const pages: string[] = [];
  const kinds: Record<string, number> = {};
  while (todo.length > 0) {
    const url = todo.shift() as string;
    const key =
      url.split('?')[0].replace(/[0-9a-f]{8}-[0-9a-f-]{27}/g, 'ID') +
      (url.includes('?') ? '?' : '');
    const cap = key.includes('?') ? 1 : key.includes('ID') ? 2 : 1;
    if ((kinds[key] ?? 0) >= cap || /static|logout/.test(url)) continue;
    kinds[key] = (kinds[key] ?? 0) + 1;
    pages.push(url);
    await page.goto(url);
    for (const link of await links()) {
      if (!todo.includes(link) && !pages.includes(link)) todo.push(link);
    }
  }
  return pages;
}

/**
 * The routes no link reaches: every spec visits them by name —
 * the login page, the two redirects (each entry says where it lands), the step-up
 * form, the restart wait and the missing address. `final` is the address the
 * page lands at after the redirects, `status` the status it answers with.
 */
export const UNLINKED = [
  { url: '/login', final: '/login', status: 200 },
  { url: '/trust', final: '/ai', status: 200 },
  { url: '/status', final: '/', status: 200 },
  { url: '/stepup', final: '/stepup', status: 200 },
  { url: '/settings/restarting', final: '/settings/restarting', status: 200 },
  { url: '/no-such-page-letopis', final: '/no-such-page-letopis', status: 404 },
] as const;

/**
 * The route list: every pattern the crawl must reach on a seeded
 * server — ids and names stand as `{id}`, `{name}`, `{section}`, the query
 * patterns keep their keys. The unlinked routes stand in [`UNLINKED`], never
 * here; the empty server has no ids to link, so its crawl is never held to it.
 */
export const ROUTES = [
  '/',
  '/chat',
  '/inbox',
  '/items',
  '/items/{id}',
  '/pages',
  '/pages/{id}',
  '/history',
  '/log',
  '/log/{id}',
  '/settings',
  '/settings/{section}',
  '/settings/history',
  '/settings/apply',
  '/clients',
  '/clients/new',
  '/clients/c/{name}',
  '/collector',
  '/secrets',
  '/plugins',
  '/plugins/{name}/review',
  '/ai',
  '/tasks',
  '/usage',
  '/items/{id}/edit',
  '/clients/trust?name=',
  '/clients/revoke?name=',
  '/trust/trust?provider=',
  '/captures/unprocessed',
];

/** The pattern a crawled URL stands as: uuids become `{id}`, queries keep keys. */
function patternOf(url: string): string {
  const [path, query] = url.split('?');
  const ided = path.replace(/[0-9a-f]{8}-[0-9a-f-]{27}/g, '{id}');
  if (!query) return ided;
  return `${ided}?${query.split('&').map((pair) => pair.split('=')[0] + '=').join('&')}`;
}

/** The literal entries of [`ROUTES`]: the routes without a `{…}` placeholder.
 * A wildcard is satisfied only by a URL that is not one of them
 *. */
const LITERAL_ROUTES = ROUTES.filter((route) => !route.includes('{'));

/** Whether a crawled URL stands as the route's pattern: `{name}` is one
 * segment of any name, the query compares key by key. A `{…}` route is
 * satisfied only by a URL that is not itself a literal entry of [`ROUTES`]
 *: `/settings/history` stands for itself, never for the
 * section wildcard — a wildcard held only by literals is never reported. */
function standsAs(route: string, url: string): boolean {
  if (route.includes('{') && LITERAL_ROUTES.includes(url)) return false;
  const [routePath, routeQuery] = route.split('?');
  const [urlPath, urlQuery] = url.split('?');
  const want = routePath.split('/');
  const got = urlPath.split('/');
  if (want.length !== got.length) return false;
  for (let i = 0; i < want.length; i++) {
    if (want[i].startsWith('{') && want[i].endsWith('}')) continue;
    if (want[i] !== got[i]) return false;
  }
  return (routeQuery ?? '') === (urlQuery ?? '');
}

/** The routes the crawled list never reaches — one line per route. */
export function missingRoutes(pages: string[]): string[] {
  const reached = pages.map(patternOf);
  return ROUTES.filter((route) => !reached.some((url) => standsAs(route, url)));
}

/**
 * Wait for the chat's messages: the chat page measures with its
 * messages standing — the list fills from the first poll, and the measure of
 * an empty list proves nothing. The empty server has no messages and never
 * calls this.
 */
export async function waitMessages(page: Page): Promise<void> {
  await page.locator('#messages li').first().waitFor({ timeout: 10_000 });
}

/**
 * The measure that runs inside the page — one self-contained function, the
 * director's shape: the frame's overflow, the controls (tap targets, labels,
 * names), the text's contrast, the seed's hostile strings and, in [`zoomed`],
 * the menu and the main's controls. Returns one line per finding.
 */
export function measureInPage(m: Measure): string[] {
  const vis = (e: Element) => {
    const r = e.getBoundingClientRect();
    const s = getComputedStyle(e);
    if (!(r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none')) {
      return false;
    }
    // Chromium keeps a rect for content inside a closed `<details>` (the hit
    // test says otherwise); a closed details hides everything but its summary.
    let box = e.parentElement;
    while (box) {
      if (
        box.tagName === 'DETAILS' &&
        !(box as HTMLDetailsElement).open &&
        !box.querySelector('summary')?.contains(e)
      ) {
        return false;
      }
      box = box.parentElement;
    }
    return true;
  };
  const name = (e: Element) =>
    (
      e.getAttribute('aria-label') ||
      e.getAttribute('aria-labelledby') ||
      (e as HTMLElement).innerText ||
      e.getAttribute('title') ||
      ''
    ).trim();
  const nm = (e: Element) =>
    `${e.tagName.toLowerCase()} "${(
      (e as HTMLElement).innerText ||
      (e as HTMLInputElement).value ||
      e.getAttribute('name') ||
      ''
    )
      .trim()
      .replace(/\s+/g, ' ')
      .slice(0, 40)}"`;
  const found: string[] = [];
  const doc = document.documentElement;
  if (doc.scrollWidth > doc.clientWidth + 1) {
    found.push(`OVERFLOW page by ${doc.scrollWidth - doc.clientWidth}px`);
  }
  const controls = [
    ...document.querySelectorAll('a,button,summary,input:not([type=hidden]),select,textarea'),
  ].filter(vis);
  for (const e of controls) {
    const inline = e.tagName === 'A' && getComputedStyle(e).display === 'inline';
    let r = e.getBoundingClientRect();
    const input = e as HTMLInputElement;
    if (input.type === 'checkbox' && e.closest('label')) {
      r = e.closest('label')?.getBoundingClientRect() ?? r;
    }
    if (!inline && m.tap > 0 && (r.height < m.tap || r.width < m.tap)) {
      found.push(`SMALL ${nm(e)} ${Math.round(r.width)}x${Math.round(r.height)}`);
    }
    // The phone's primary controls: the buttons and the
    // fields, the links that wear the button component, and the `<summary>`
    // rows — every one a tap target a phone user presses.
    const primary =
      (['BUTTON', 'INPUT', 'SELECT', 'TEXTAREA'].includes(e.tagName) &&
        !['checkbox', 'radio', 'file'].includes(input.type)) ||
      (e.tagName === 'A' && e.classList.contains('btn')) ||
      e.tagName === 'SUMMARY';
    if (!inline && m.primary > 0 && primary && (r.height < m.primary || r.width < m.primary)) {
      found.push(`SMALL${m.primary} ${nm(e)} ${Math.round(r.width)}x${Math.round(r.height)}`);
    }
    // The summary's words centred in its row: the space above
    // and below the text differs by at most 3 px — a row taller than its words
    // must not leave them at its top.
    if (e.tagName === 'SUMMARY' && e.closest('main')) {
      const range = document.createRange();
      range.selectNodeContents(e);
      const boxes = [...range.getClientRects()].filter((b) => b.width > 0 && b.height > 0);
      if (boxes.length) {
        const top = Math.min(...boxes.map((b) => b.top));
        const bottom = Math.max(...boxes.map((b) => b.bottom));
        const above = Math.round(top - r.top);
        const below = Math.round(r.bottom - bottom);
        if (Math.abs(above - below) > 3) {
          found.push(`CENTERING ${nm(e)} above ${above} below ${below}`);
        }
        // The pitch between the lines of a wrapped summary stands at most 1.7
        // times the largest font inside it: the row's height
        // comes from its padding, never from stretched lines.
        if (boxes.length > 1) {
          const font = Math.max(
            parseFloat(getComputedStyle(e).fontSize),
            ...[...e.querySelectorAll('*')].map((x) => parseFloat(getComputedStyle(x).fontSize)),
          );
          const pitch = Math.max(...boxes.slice(1).map((box, i) => box.top - boxes[i].top));
          if (pitch > 1.7 * font) {
            found.push(`LINEPITCH ${nm(e)} pitch ${Math.round(pitch)} font ${Math.round(font)}`);
          }
        }
      }
    }
    if (
      ['INPUT', 'SELECT', 'TEXTAREA'].includes(e.tagName) &&
      !input.labels?.length &&
      !e.getAttribute('aria-label') &&
      !e.getAttribute('aria-labelledby')
    ) {
      found.push(`NOLABEL ${input.name || input.type}`);
    }
    if (m.names && ['BUTTON', 'A'].includes(e.tagName) && !name(e)) {
      found.push(`NONAME ${nm(e)}`);
    }
  }
  // The text's contrast: every visible text node against the nearest opaque
  // ancestor background, 4.5:1 and 3:1 for the large text (the director's).
  const rgb = (c: string) => {
    const parts = c.match(/[\d.]+/g)?.map(Number) ?? [];
    return { c: parts.slice(0, 3), a: parts[3] === undefined ? 1 : parts[3] };
  };
  const lum = (c: number[]) => {
    const f = c.map((v) => {
      const x = v / 255;
      return x <= 0.03928 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * f[0] + 0.7152 * f[1] + 0.0722 * f[2];
  };
  const seen = new Set<string>();
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  let node = walker.nextNode();
  while (node) {
    const el = node.parentElement;
    if (node.textContent?.trim() && el && vis(el)) {
      const s = getComputedStyle(el);
      let bg: number[] | null = null;
      let box: Element | null = el;
      while (box) {
        const parsed = rgb(getComputedStyle(box).backgroundColor);
        if (parsed.a > 0.99) {
          bg = parsed.c;
          break;
        }
        box = box.parentElement;
      }
      const a = lum(rgb(s.color).c);
      const z = lum(bg ?? [255, 255, 255]);
      const ratio = (Math.max(a, z) + 0.05) / (Math.min(a, z) + 0.05);
      const big = parseFloat(s.fontSize) >= 24;
      if (ratio < (big ? 3 : 4.5)) {
        const key = s.color + JSON.stringify(bg);
        if (!seen.has(key)) {
          seen.add(key);
          found.push(
            `CONTRAST ${ratio.toFixed(2)} ${el.tagName.toLowerCase()} "${(
              el.textContent || ''
            )
              .trim()
              .replace(/\s+/g, ' ')
              .slice(0, 40)}"`,
          );
        }
      }
    }
    node = walker.nextNode();
  }
  // The seed's hostile strings: no script or broken image stands in the main,
  // no link runs a `javascript:` address.
  if (document.querySelector('main script:not([src^="/static/"]), main img[onerror]')) {
    found.push('INJECTED markup in main');
  }
  for (const a of document.querySelectorAll('main a[href]')) {
    const href = (a.getAttribute('href') ?? '').trim().toLowerCase();
    if (href.startsWith('javascript:')) found.push(`INJECTED javascript: link "${href}"`);
  }
  // Item 3's frame: the menu stands, and the main's own controls are visible —
  // a control a page hides by design (the `hidden` attribute, a closed
  // `<details>`, the file picker) is skipped: the measure watches the ones the
  // page means to show, never the ones it means to hide.
  if (m.zoom) {
    const menu = document.querySelector('nav.side');
    if (!menu || !vis(menu)) found.push('MENU not visible');
    const closedDetails = (e: Element) => {
      let box = e.parentElement;
      while (box) {
        if (
          box.tagName === 'DETAILS' &&
          !(box as HTMLDetailsElement).open &&
          !box.querySelector('summary')?.contains(e)
        ) {
          return true;
        }
        box = box.parentElement;
      }
      return false;
    };
    for (const e of document.querySelectorAll(
      'main button,main input:not([type=hidden]),main select,main textarea',
    )) {
      const input = e as HTMLInputElement;
      if (input.type === 'file' || e.closest('[hidden]') || closedDetails(e)) continue;
      if (!vis(e)) found.push(`CONTROL not visible ${nm(e)}`);
    }
  }
  return found;
}

/** One noise line: the page it belongs to, its words, and the address it is
 * about — the console's location, the response's or the request's URL. */
export type NoiseLine = { cur: string; text: string; url: string };

/**
 * The console errors and failed requests of the page from now on, one line
 * each; `cur` names the page the lines belong to. The favicon never counts.
 */
export function watch(page: Page, state: { cur: string }): {
  console: NoiseLine[];
  failed: NoiseLine[];
} {
  const bag = { console: [] as NoiseLine[], failed: [] as NoiseLine[] };
  page.on('console', (message) => {
    if (message.type() === 'error') {
      bag.console.push({
        cur: state.cur,
        text: message.text().slice(0, 110),
        url: message.location().url,
      });
    }
  });
  page.on('pageerror', (error) => {
    bag.console.push({
      cur: state.cur,
      text: `JS ${error.message.slice(0, 110)}`,
      url: page.url(),
    });
  });
  page.on('response', (response) => {
    if (response.status() >= 400 && !/favicon/.test(response.url())) {
      bag.failed.push({
        cur: state.cur,
        text: `HTTP ${response.status()}`,
        url: response.url(),
      });
    }
  });
  // A request that never answered: the failure's own words and
  // the address. The navigation aborts proved noisy — the chat's long poll and
  // the restart wait's probe, cut when the page moves on — so the abort codes
  // are dropped; every other failure stands.
  page.on('requestfailed', (request) => {
    const error = request.failure()?.errorText ?? 'failed';
    if (error === 'net::ERR_ABORTED' || error === 'NS_BINDING_ABORTED') return;
    bag.failed.push({ cur: state.cur, text: `FAILED ${error}`, url: request.url() });
  });
  return bag;
}
