// The keyboard order, on every page: Tab follows the reading
// order, every control is reached, focus is visible at every stop (an outline
// or a box shadow), the walk cycles back to the start — no trap — and the skip
// link is the first stop, its press landing on the main content below the
// header. The anonymous pages (the login) walk without a skip link.
import { test, expect, login } from '../fixtures';
import { UNLINKED, crawl, missingRoutes, waitMessages } from '../checks';
import type { Page } from '@playwright/test';

/** The focusables the audit walks: links, buttons, fields, summaries. */
const FOCUSABLES =
  'a[href], button, input:not([type=hidden]), select, textarea, summary, [tabindex]:not([tabindex="-1"])';

/**
 * The page's focusables in DOM order — the skip link stands apart, it is the
 * walk's first stop on its own — each marked with `data-tab-index` so the Tab
 * walk can read where it stands. Hidden elements and the content of a closed
 * `<details>` are no stops and stay out; returns their count.
 */
async function markFocusables(page: Page): Promise<number> {
  return page.evaluate((selector) => {
    const visible = (e: Element) => {
      const r = e.getBoundingClientRect();
      const s = getComputedStyle(e);
      if (!(r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none')) {
        return false;
      }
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
    const els = [...document.querySelectorAll(selector)].filter((e) => visible(e) && !e.classList.contains('skip'));
    els.forEach((e, i) => e.setAttribute('data-tab-index', String(i)));
    return els.length;
  }, FOCUSABLES);
}

/** Whether the skip link is the body's first element — the keyboard's first stop. */
function skipFirst(page: Page): Promise<boolean> {
  return page.evaluate(() => document.body.firstElementChild?.classList.contains('skip') === true);
}

/** Where focus stands: its `data-tab-index`, `skip` for the skip link, `body` when none. */
function focusStop(page: Page): Promise<string> {
  return page.evaluate(() => {
    const el = document.activeElement;
    if (!el || el === document.body) return 'body';
    if (el.classList.contains('skip')) return 'skip';
    const marked = el.getAttribute('data-tab-index');
    if (marked !== null) return marked;
    return `unmarked:${el.tagName}`;
  });
}

/** Whether the focused element shows a ring: an outline or a box shadow. */
function focusRing(page: Page): Promise<boolean> {
  return page.evaluate(() => {
    const el = document.activeElement;
    if (!(el instanceof HTMLElement)) return false;
    const s = getComputedStyle(el);
    const outlined = s.outlineStyle !== 'none' && parseFloat(s.outlineWidth) > 0;
    return outlined || s.boxShadow !== 'none';
  });
}

/**
 * One page's audit: the walk starts at the first stop (the skip link on a
 * session page, the page's first control otherwise — the autofocus pages
 * would otherwise start mid-walk), then every focusable in order, the ring
 * visible at each stop, and the wrap back to the start. One line per fault,
 * empty when the page stands.
 */
async function audit(page: Page, url: string, session: boolean): Promise<string[]> {
  await page.goto(url);
  // The chat measures with its messages standing.
  if (url === '/chat') await waitMessages(page);
  const count = await markFocusables(page);
  const faults: string[] = [];
  if (session && !(await skipFirst(page))) {
    faults.push(`${url} skip link is not the body's first element`);
  }
  if (session) {
    // The skip link must be the keyboard's stop before the first control:
    // Shift+Tab from control 0 lands on it. A skip link no Tab can reach —
    // a script's `tabindex="-1"` — fails here, before the walk.
    await page.locator('[data-tab-index="0"]').focus();
    await page.keyboard.press('Shift+Tab');
    if ((await focusStop(page)) !== 'skip') {
      faults.push(`${url} skip link is not the stop before the first control`);
    }
  }
  // The walk starts at the first stop — the skip link on a session page, the
  // page's first control otherwise, so the autofocus pages start in order too.
  await page.locator(session ? 'a.skip' : `main ${FOCUSABLES}`).first().focus();
  // A date or time field keeps the focus for a Tab between its own parts
  // (Chromium), and Firefox gives Tab stops to its scrollable containers: a
  // repeat of the stop the walk stands on is the first, an unmarked stop the
  // second — neither breaks the order. Every control must stand once, then
  // the walk comes back to its start: no trap.
  const visited = new Set<number>();
  let cursor = session ? 0 : 1;
  if (!session) visited.add(0); // the anonymous walk starts standing on control 0
  let wrapped = false;
  let sawBody = false;
  const budget = 3 * count + 8;
  for (let step = 0; step < budget && !wrapped; step++) {
    await page.keyboard.press('Tab');
    const stop = await focusStop(page);
    if (stop === 'body') {
      sawBody = true;
      continue;
    }
    if (session && stop === 'skip') {
      // The walk stands back on its first stop: the ring stands there too.
      wrapped = true;
      if (!(await focusRing(page))) {
        faults.push(`${url} focus invisible at skip`);
      }
      break;
    }
    const n = Number(stop);
    if (!Number.isInteger(n) || n < 0 || n >= count) continue; // a scroll container's stop
    if (sawBody) {
      // The walk came back around: it stands on the controls again — the
      // single-control anonymous page wraps through here too, never trips.
      // The ring is checked on the stop it lands back on.
      wrapped = true;
      if (!(await focusRing(page))) {
        faults.push(`${url} focus invisible at ${stop}`);
      }
      break;
    }
    visited.add(n);
    if (n === cursor) {
      cursor += 1;
      if (!(await focusRing(page))) {
        faults.push(`${url} focus invisible at ${stop}`);
      }
    } else if (n > cursor) {
      // A control was passed over: the order broke here, whatever comes after.
      faults.push(`${url} tab order: skipped ${cursor} to reach ${stop}`);
      break;
    } else if (n < cursor - 1) {
      if (cursor !== count) {
        faults.push(`${url} tab order: expected ${cursor} got ${stop}`);
      }
      // The cycle came back around only when it stands on the walk's start:
      // control 0 on an anonymous page. A session page comes back only
      // through the skip link — a jump elsewhere is a trap, not a wrap.
      wrapped = !session && n === 0 && cursor === count;
      break;
    }
    // n === cursor - 1: the field's own part — the walk stays.
  }
  // Every control must have stood, wrapped or not: the first one that never
  // did, named.
  for (let i = 0; i < count; i++) {
    if (!visited.has(i)) {
      faults.push(
        `${url} tab order: ${count - visited.size} of ${count} controls never stood, first missed ${i}`,
      );
      break;
    }
  }
  // The walk must come back around: a focus that never returns is a trap.
  if (!wrapped) {
    faults.push(`${url} tab order: the walk never came back around — a trap`);
  }
  if (session) {
    await page.locator('a.skip').focus();
    await page.keyboard.press('Enter');
    const landed = await page.evaluate(() => {
      const main = document.querySelector('main#content');
      if (document.activeElement !== main) return 'main#content did not take the focus';
      const header = document.querySelector('header.top');
      if (!header) return '';
      return main.getBoundingClientRect().top >= header.getBoundingClientRect().bottom - 1
        ? ''
        : 'main does not stand below the header';
    });
    if (landed) faults.push(`${url} skip link: ${landed}`);
  }
  return faults;
}

test('every page: the keyboard walks it in reading order with a visible ring', async ({ page }) => {
  test.setTimeout(300_000);
  await login(page);
  const pages = await crawl(page);
  expect(pages.length, 'the crawl found pages').toBeGreaterThan(10);
  expect(missingRoutes(pages), 'the unit routes all stand in the crawl').toEqual([]);
  const faults: string[] = [];
  for (const url of pages) {
    faults.push(...(await audit(page, url, true)));
  }
  for (const route of UNLINKED) {
    faults.push(...(await audit(page, route.url, route.url !== '/login')));
  }
  expect(faults, 'the keyboard faults').toEqual([]);
});
