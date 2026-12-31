// The structure checks, on every page: one `h1`, no skipped
// heading level, the landmarks present, tables with headers, the page title
// naming the page and the status messages announced — a saved flash standing as
// `role="status"`, a refused one as `role="alert"`.
import { test, expect, login, control } from '../fixtures';
import { UNLINKED, crawl, missingRoutes, waitMessages } from '../checks';
import type { Page } from '@playwright/test';

/** The page's title words by its address: the fixed word the layout gives it. */
const TITLES: [RegExp, string][] = [
  [/^\/$/, 'Home'],
  [/^\/status$/, 'Home'],
  [/^\/chat$/, 'Chat'],
  [/^\/inbox$/, 'Inbox'],
  [/^\/items$/, 'Items'],
  [/^\/items\/[^/]+\/edit$/, 'Edit item'],
  [/^\/items\/[^/]+$/, 'Item'],
  [/^\/pages$/, 'Pages'],
  [/^\/pages\/[^/]+$/, 'Page'],
  [/^\/history$/, 'History'],
  [/^\/log$/, 'Log'],
  [/^\/log\/[^/]+$/, 'Log run'],
  [/^\/settings$/, 'Settings'],
  [/^\/settings\/history$/, 'Settings history'],
  [/^\/settings\/apply$/, 'Settings'],
  [/^\/settings\/restarting$/, 'Restarting'],
  [/^\/settings\/[^/]+$/, 'Settings'],
  [/^\/clients/, 'API clients'],
  [/^\/collector$/, 'Collector settings'],
  [/^\/secrets$/, 'Secrets'],
  [/^\/plugins$/, 'Plugins'],
  [/^\/plugins\/[^/]+\/review$/, 'Review plugin'],
  [/^\/ai$/, 'AI connections'],
  [/^\/trust$/, 'AI connections'],
  [/^\/trust\/trust/, 'Trust'],
  [/^\/tasks$/, 'AI tasks'],
  [/^\/usage$/, 'Usage'],
  [/^\/captures\/unprocessed$/, 'Never processed'],
  [/^\/stepup/, "Confirm it's you"],
  [/^\/login/, 'Log in'],
  [/^\/no-such-page-letopis$/, 'Page not found'],
];

/** The words the title of `url` must carry: the table's word, `null` when none stands. */
function titleWord(url: string): string | null {
  const path = url.split('?')[0];
  for (const [pattern, word] of TITLES) {
    if (pattern.test(path)) return word;
  }
  return null;
}

/**
 * The page's structure, one line per fault: the `h1` count, the heading levels
 * (none skipped, the first an `h1`), the landmarks, the table headers, the
 * title's words and the announced status messages. One self-contained function.
 */
function structureInPage(args: { title: string; session: boolean }): string[] {
  const found: string[] = [];
  const h1s = document.querySelectorAll('h1');
  if (h1s.length !== 1) found.push(`H1 count ${h1s.length}`);
  let level = 0;
  for (const h of document.querySelectorAll('h1,h2,h3,h4,h5,h6')) {
    const now = Number(h.tagName[1]);
    if (level === 0 && now !== 1) {
      found.push(`FIRST heading is h${now}`);
    } else if (level > 0 && now > level + 1) {
      found.push(`SKIP heading h${level} to h${now}`);
    }
    level = now;
  }
  if (!document.querySelector('main#content')) found.push('MAIN landmark missing');
  if (args.session) {
    if (!document.querySelector('nav.side[aria-label="Main"]')) found.push('NAV landmark missing');
    if (!document.querySelector('header.top')) found.push('HEADER landmark missing');
  }
  for (const table of document.querySelectorAll('table')) {
    if (!table.querySelector('th')) found.push('TABLE without headers');
  }
  const want = args.title;
  const got = document.title;
  const inboxCount = /^Inbox$/.test(want) && /^\(\d+\) Inbox · Letopis$/.test(got);
  if (!inboxCount && got !== `${want} · Letopis`) {
    found.push(`TITLE "${got}" is not "${want} · Letopis"`);
  }
  // The status messages announced: the ok one a status, the error and the warn
  // ones alerts; the note stands without a role by design. The hidden ones
  // (the chat's error line at rest) are no part of the standing page.
  for (const msg of document.querySelectorAll('.msg-ok,.msg-error,.msg-warn')) {
    const r = msg.getBoundingClientRect();
    if (!(r.width > 0 && r.height > 0)) continue;
    const role = msg.getAttribute('role');
    const wantRole = msg.classList.contains('msg-ok') ? 'status' : 'alert';
    if (role !== wantRole) found.push(`MESSAGE role "${role ?? 'none'}" is not "${wantRole}"`);
  }
  const log = document.querySelector('#messages');
  if (log && log.getAttribute('aria-live') !== 'polite') {
    found.push('MESSAGES list is not aria-live');
  }
  return found;
}

/** One page's structure faults, one line each. */
async function structure(page: Page, url: string, session: boolean): Promise<string[]> {
  await page.goto(url);
  if (url === '/chat') await waitMessages(page);
  const title = titleWord(url);
  if (title === null) return [`${url} no title word stands in the table`];
  return (await page.evaluate(structureInPage, { title, session })).map((line) => `${url} ${line}`);
}

test('every page stands to the structure', async ({ page }) => {
  test.setTimeout(240_000);
  await login(page);
  const pages = await crawl(page);
  expect(pages.length, 'the crawl found pages').toBeGreaterThan(10);
  expect(missingRoutes(pages), 'the unit routes all stand in the crawl').toEqual([]);
  const faults: string[] = [];
  let tables = 0;
  for (const url of pages) {
    faults.push(...(await structure(page, url, true)));
    tables += await page.locator('table').count();
  }
  for (const route of UNLINKED) {
    faults.push(...(await structure(page, route.url, route.url !== '/login')));
  }
  expect(faults, 'the structure faults').toEqual([]);
  // The table-header check stood on real tables, not on an empty crawl.
  expect(tables, 'at least one table was seen').toBeGreaterThan(0);
});

test('the status messages stand announced: the saved a status, the refused an alert', async ({
  page,
}) => {
  await login(page);
  await page.goto('/settings/budget');
  const entry = page
    .locator('.setting-entry')
    .filter({ has: page.locator('[aria-label="budget.monthly_usd"]') });
  await entry.locator('input:not([type=hidden])').fill('4.5');
  await entry.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.locator('.msg-ok')).toHaveAttribute('role', 'status');
  // The refusal: the hub's fault stands as an alert.
  await control('/__refuse/set_setting');
  await entry.locator('input:not([type=hidden])').fill('9.9');
  await entry.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.locator('.msg-error')).toHaveAttribute('role', 'alert');
});
