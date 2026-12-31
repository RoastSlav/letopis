// The empty server's checks: the same crawl-driven list over
// the server started with `LETOPIS_BROWSER_EMPTY` set — every page answers
// and shows its empty state. Each list route's own empty sentence stands as
// the views write it, and none of the seeded server's marks
// stands anywhere — the pages answer from nothing, with nothing of the seed in
// them.
import { emptyTest as test, expect, login } from '../fixtures';
import { UNLINKED, crawl } from '../checks';

/** The seed's marks: strings only the seeded server puts on its pages — item
 * titles, a filler, the clients and providers, a standing page's question,
 * the unprocessed line. None of them stands on the empty server (fix
 * r1 6: the two marks that stood on no seeded page were repaired into words
 * the seed really shows). */
const SEEDED = [
  'Buy oat milk',
  'Renew the passport',
  'Filler note',
  'hermes',
  'homebox',
  'What do I know about Plain Person?',
  'Messages never processed',
];

/** Each list route's own empty state, the words its view writes (fix
 * r1 6). The chat's sentence comes from the chat script — the check waits
 * for it like every other. */
const EMPTY: Record<string, string> = {
  '/inbox': 'Nothing waits for you.',
  '/items': 'No items yet.',
  '/pages': 'No pages yet.',
  '/history': 'Saved history is sensitive. Show sensitive things to search it.',
  '/log': 'Nothing has changed yet.',
  '/ai': 'No AI service is set up yet.',
  '/clients': 'No API clients yet.',
  '/collector': 'No collector has access yet.',
  '/secrets': 'No secrets stored.',
  '/plugins': 'No plugins found.',
  '/usage': 'No model calls in this period.',
  '/settings/history': 'No settings changes yet.',
  '/chat': 'No messages yet.',
};

test('every page answers and shows its empty state', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page);
  const pages = await crawl(page);
  expect(pages.length, 'the crawl found pages').toBeGreaterThan(10);
  // Every sentence below stands on a page the crawl reached (3):
  // a key without its page would pass the loop below empty.
  const reached = pages.map((url) => url.split('?')[0]);
  for (const route of Object.keys(EMPTY)) {
    expect(reached, `the crawl reaches ${route}`).toContain(route);
  }
  const faults: string[] = [];
  for (const url of pages) {
    const response = await page.goto(url);
    if ((response?.status() ?? 0) !== 200) {
      faults.push(`${url} answered ${response?.status() ?? 'nothing'}`);
      continue;
    }
    const sentence = EMPTY[new URL(page.url()).pathname];
    if (sentence) {
      await expect(page.locator('main'), `${url} shows its empty state`).toContainText(sentence, {
        timeout: 10_000,
      });
    }
    const body = await page.locator('main').innerText();
    for (const mark of SEEDED) {
      if (body.includes(mark)) faults.push(`${url} carries the seeded "${mark}"`);
    }
  }
  // The unlinked routes: every one answers, and the redirects
  // land where their entries say.
  for (const route of UNLINKED) {
    const response = await page.goto(route.url);
    if ((response?.status() ?? 0) !== route.status) {
      faults.push(`${route.url} answered ${response?.status() ?? 'nothing'}, not ${route.status}`);
      continue;
    }
    const landed = new URL(page.url()).pathname;
    if (landed !== route.final) faults.push(`${route.url} landed at ${landed}, not ${route.final}`);
  }
  expect(faults, 'the empty server faults').toEqual([]);
});
