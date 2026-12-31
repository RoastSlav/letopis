// The accessibility checks, per page at every view: every
// visible input, select and textarea has a label; every button and link has a
// name; text contrast at least 4.5:1 (3:1 for the large text); tap targets at
// least 24 px, and on the 390 px view the primary controls — the buttons and
// the fields, the checkbox and radio rows excepted, they stand at their box —
// 44 px. The context touches the screen, so the phone's coarse-pointer rules
// are the ones measured.
import { test, expect, login, type Page } from '../fixtures';
import {
  UNLINKED,
  crawl,
  measureInPage,
  missingRoutes,
  waitMessages,
  wide,
  phone,
  type Measure,
} from '../checks';

// The phone's 44 px rules stand under a coarse pointer (controls.css): the
// context touches, so the measure sees what a phone sees.
test.use({ hasTouch: true });

/** The four views every page stands in. */
const VIEWS = [
  { width: 1280, height: 900, scheme: 'light' },
  { width: 1280, height: 900, scheme: 'dark' },
  { width: 390, height: 844, scheme: 'light' },
  { width: 390, height: 844, scheme: 'dark' },
] as const;

/** One page at one view: the accessibility findings, one line each. */
async function access(page: Page, url: string, m: Measure): Promise<string[]> {
  await page.goto(url);
  // The chat measures with its messages standing.
  if (url === '/chat') await waitMessages(page);
  const found = await page.evaluate(measureInPage, m);
  return found
    .filter((line) => /^(SMALL|NOLABEL|NONAME|CONTRAST|CENTERING)/.test(line))
    .map((line) => `${url} ${line}`);
}

test('every page is accessible at every view', async ({ page }) => {
  test.setTimeout(240_000);
  await login(page);
  const pages = await crawl(page);
  expect(pages.length, 'the crawl found pages').toBeGreaterThan(10);
  expect(missingRoutes(pages), 'the unit routes all stand in the crawl').toEqual([]);
  const faults: string[] = [];
  for (const view of VIEWS) {
    await page.setViewportSize({ width: view.width, height: view.height });
    await page.emulateMedia({ colorScheme: view.scheme });
    const m = view.width === 390 ? phone : wide;
    for (const url of [...pages, ...UNLINKED.map((route) => route.url)]) {
      for (const fault of await access(page, url, m)) {
        faults.push(`${fault} at ${view.width} ${view.scheme}`);
      }
    }
  }
  expect(faults, 'the accessibility faults').toEqual([]);
});
