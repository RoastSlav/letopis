// The per-page checks: one list of pages — the ids found by
// following links, never hard-coded — and a check per page at 1280 and 390 px
// in light and dark: the status (200, and 404 for the missing address), no
// sideways page overflow, no console error and no failed request, and no
// injected markup from the seed's hostile strings. The 404 page's own
// resource error — its document answering 404 — is the one excepted line.
// The unlinked routes stand in the same list: every one is
// visited by name, with the address it lands at, and the crawl is held to the
// whole route list.
import { test, expect, login, type Page } from '../fixtures';
import {
  UNLINKED,
  crawl,
  measured,
  measureInPage,
  missingRoutes,
  waitMessages,
  watch,
} from '../checks';

/** The missing address: no route stands there, the error layer answers 404. */
const MISSING = '/no-such-page-letopis';

/** The four views every page stands in. */
const VIEWS = [
  { width: 1280, height: 900, scheme: 'light' },
  { width: 1280, height: 900, scheme: 'dark' },
  { width: 390, height: 844, scheme: 'light' },
  { width: 390, height: 844, scheme: 'dark' },
] as const;

/**
 * One page at one view: the status, the address it lands at (the redirects),
 * and the page's own measure — the overflow and the injected markup are item
 * 1's, the rest the measure reports and the test ignores here. Returns the
 * faults, one line each.
 */
async function stand(page: Page, url: string, status: number, final?: string): Promise<string[]> {
  const response = await page.goto(url);
  const faults: string[] = [];
  if ((response?.status() ?? 0) !== status) {
    faults.push(`${url} answered ${response?.status() ?? 'nothing'}, not ${status}`);
  }
  if (final !== undefined) {
    const landed = new URL(page.url()).pathname;
    if (landed !== final) faults.push(`${url} landed at ${landed}, not ${final}`);
  }
  // The chat measures with its messages standing.
  if (url === '/chat') await waitMessages(page);
  for (const found of await page.evaluate(measureInPage, measured)) {
    if (/^(OVERFLOW|INJECTED|CENTERING)/.test(found)) faults.push(`${url} ${found}`);
  }
  return faults;
}

test('every page answers clean at every view', async ({ page, server }) => {
  test.setTimeout(240_000);
  const state = { cur: '/login' };
  const bag = watch(page, state);
  await login(page);
  const pages = await crawl(page);
  expect(pages.length, 'the crawl found pages').toBeGreaterThan(10);
  expect(missingRoutes(pages), 'the unit routes all stand in the crawl').toEqual([]);
  const faults: string[] = [];
  for (const view of VIEWS) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.emulateMedia({ colorScheme: view.scheme });
    for (const url of [...pages, ...UNLINKED.map((route) => route.url)]) {
      state.cur = url;
      const route = UNLINKED.find((entry) => entry.url === url);
      const status = route?.status ?? 200;
      const final = route?.final;
      for (const fault of await stand(page, url, status, final)) {
        faults.push(`${fault} at ${view.width} ${view.scheme}`);
      }
    }
  }
  // The console and the requests: every line stands except the missing
  // address's own — the one response whose URL is exactly it, and the one
  // console line about it.
  const missingUrl = new URL(MISSING, server.addr).href;
  const noise = [
    ...bag.console.filter((line) => !(line.url === missingUrl && line.text.includes('404'))),
    ...bag.failed.filter((line) => line.url !== missingUrl),
  ].map((line) => `${line.cur} | ${line.text}`);
  expect(faults, 'the page faults').toEqual([]);
  expect(noise, 'the console and request noise').toEqual([]);
});

// The seed's hostile item (2): the crawl's cap of two per id
// pattern can drop it, so the test follows its link from the items list by
// name — the search the page itself offers — and stands on both pages: the
// words render as words, and the measure runs on both pages too (fix
// r2 2), so no script, no broken image and no `javascript:` link from them.
test('the hostile item is followed from the items list and its words stand', async ({ page }) => {
  test.setTimeout(60_000);
  await login(page);
  await page.goto('/items');
  await page.fill('input[name=q]', 'oat milk');
  await page.press('input[name=q]', 'Enter');
  await page.locator('a[href^="/items/"]').first().click();
  await expect(page.locator('main'), 'the item page carries the words').toContainText('Hostile:');
  const itemInjected = (await page.evaluate(measureInPage, measured)).filter((found) =>
    found.startsWith('INJECTED'),
  );
  expect(itemInjected, 'the item page carries no injected markup').toEqual([]);
  await page.locator('a[href$="/edit"]').first().click();
  await expect(page.locator('textarea').first(), 'the edit page carries the raw body').toHaveValue(
    /Hostile:/,
  );
  const editInjected = (await page.evaluate(measureInPage, measured)).filter((found) =>
    found.startsWith('INJECTED'),
  );
  expect(editInjected, 'the edit page carries no injected markup').toEqual([]);
});

// The injected summary of 1. A crawled page carries a real
// `details.sources` since — the test below the crawl measures it —
// and this one still injects a summary into a page's main with DOM methods (the
// CSP blocks inline styles, the class carries the look) on a coarse pointer at
// 1280, where the pinned rule alone left the words at the top of the 44 px row:
// no CENTERING line may stand.
test('an injected sources summary centres its words on a coarse pointer', async ({ browser, baseURL }) => {
  test.setTimeout(60_000);
  const context = await browser.newContext({
    hasTouch: true,
    viewport: { width: 1280, height: 900 },
    baseURL,
  });
  const page = await context.newPage();
  await login(page);
  await page.goto('/items');
  await page.evaluate(() => {
    const details = document.createElement('details');
    details.className = 'sources';
    const summary = document.createElement('summary');
    summary.textContent = '1 source';
    const block = document.createElement('p');
    block.textContent = 'The source of the record.';
    details.append(summary, block);
    document.querySelector('main')?.append(details);
  });
  const faults = (await page.evaluate(measureInPage, measured)).filter((found) =>
    found.startsWith('CENTERING'),
  );
  expect(faults, 'the sources summary centres its words').toEqual([]);
  await context.close();
});

// The seeded two-source block: the pages list links a page whose
// block stands on two normal items, so the crawl and the measure see a real
// `details.sources` — its summary stands at the tap floor with its words centred
// in the row, with nothing injected into the page.
test('a seeded page holds a real sources summary that stands', async ({ page }) => {
  test.setTimeout(60_000);
  await login(page);
  await page.goto('/pages');
  const hrefs = await page.$$eval('a[href^="/pages/"]', (anchors) =>
    anchors.map((anchor) => anchor.getAttribute('href') ?? ''),
  );
  expect(hrefs.length, 'the pages list links the pages').toBeGreaterThan(0);
  let stood = false;
  for (const href of hrefs) {
    await page.goto(href);
    if ((await page.locator('details.sources').count()) === 0) continue;
    stood = true;
    await expect(page.locator('details.sources summary').first()).toHaveText('2 sources');
    const faults = (await page.evaluate(measureInPage, measured)).filter(
      (found) => /^(CENTERING|LINEPITCH|SMALL)/.test(found) && found.includes('summary'),
    );
    expect(faults, 'the sources summary stands at its size, centred').toEqual([]);
  }
  expect(stood, 'a seeded page holds the sources block').toBe(true);
});
