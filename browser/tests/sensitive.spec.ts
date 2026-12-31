// The sensitive switch: off by default — no sensitive seed
// string stands on Items, Pages, Inbox or Log — the nav switch turns it on and
// keeps the browser on the page it came from, the sensitive rows stand on all
// four pages, and the switch back hides titles, names and counts again. One
// fresh server per test.
import { test, expect, login } from '../fixtures';

test('the switch is off by default and hides the sensitive rows', async ({ page }) => {
  await login(page);
  for (const [path, heading] of [
    ['/items', 'Items'],
    ['/pages', 'Pages'],
    ['/inbox', 'Inbox'],
    ['/log', 'Log'],
  ]) {
    await page.goto(path);
    // The page loaded (its heading stands), then the whole HTML holds no
    // sensitive string of the seed — the sensitive note's topic included,
    // which is lowercase.
    await expect(page.locator('h1')).toHaveText(heading);
    await expect(page.locator('.nav-sensitive-state')).toHaveText('hidden');
    expect(await page.content()).not.toMatch(/SECRET-|secret-topic/);
  }
  // The sensitive note stands on the older page of the Items list, not the
  // first: there it is hidden too, and the list counts its rows.
  await page.goto('/items?offset=50');
  await expect(page.locator('h1')).toHaveText('Items');
  await expect(page.locator('a[href^="/items/"]')).toHaveCount(3);
  expect(await page.content()).not.toMatch(/SECRET-|secret-topic/);
});

test('the switch on shows the sensitive rows and keeps the page', async ({ page }) => {
  await login(page);
  await page.goto('/items');
  await page.click('button.nav-sensitive');
  // The switch posts back to the page it came from: still on Items, shown.
  await expect(page).toHaveURL(/\/items$/);
  await expect(page.locator('.nav-sensitive-state')).toHaveText('shown');
  // Items: the sensitive note stands on the older page of the list, and the
  // list counts one row more than it does while hidden.
  await page.goto('/items?offset=50');
  await expect(page.locator('body')).toContainText('SECRET-TITLE-XYZ');
  await expect(page.locator('a[href^="/items/"]')).toHaveCount(4);
  // Pages: the sensitive person's page stands.
  await page.goto('/pages');
  await expect(page.locator('body')).toContainText('SECRET-PERSON');
  // Inbox: the sensitive proposal's summary and its renamed row stand.
  await page.goto('/inbox');
  await expect(page.locator('body')).toContainText('SECRET-PROPOSAL-SUMMARY');
  await expect(page.locator('body')).toContainText('SECRET-RENAMED');
  // Log: the sensitive person's run row stands.
  await page.goto('/log');
  await expect(page.locator('body')).toContainText('SECRET-PERSON');
});

test('the switch back hides titles, names and counts again', async ({ page }) => {
  await login(page);
  await page.goto('/inbox');
  await page.click('button.nav-sensitive');
  await expect(page).toHaveURL(/\/inbox$/);
  await expect(page.locator('body')).toContainText('SECRET-PROPOSAL-SUMMARY');
  await page.click('button.nav-sensitive');
  // Still on Inbox, hidden again: the fixed words of the hidden card stand and
  // the whole HTML holds no sensitive string of the seed.
  await expect(page).toHaveURL(/\/inbox$/);
  await expect(page.locator('.nav-sensitive-state')).toHaveText('hidden');
  await expect(page.locator('body')).toContainText('A sensitive proposal');
  expect(await page.content()).not.toMatch(/SECRET-|secret-topic/);
  // The same on the other three pages: each one loads first — its heading
  // stands, and on Pages the two live rows too — then stands clean, and
  // the Items count is back down.
  await page.goto('/items?offset=50');
  await expect(page.locator('h1')).toHaveText('Items');
  await expect(page.locator('a[href^="/items/"]')).toHaveCount(3);
  expect(await page.content()).not.toMatch(/SECRET-|secret-topic/);
  await page.goto('/pages');
  await expect(page.locator('h1')).toHaveText('Pages');
  // Two live rows stand on Pages — the plain person's and the market page's — so the count holds both, and a row that came back with the
  // switch (the shopping-list page, whose question carries no seed string)
  // would break it. Each row is picked by its words.
  await expect(page.locator('a[href^="/pages/"]')).toHaveCount(2);
  await expect(
    page.locator('a[href^="/pages/"]').filter({ hasText: 'Plain Person' }),
  ).toHaveCount(1);
  await expect(
    page
      .locator('a[href^="/pages/"]')
      .filter({ hasText: 'What is on the market list?' }),
  ).toHaveCount(1);
  expect(await page.content()).not.toMatch(/SECRET-|secret-topic/);
  await page.goto('/log');
  await expect(page.locator('h1')).toHaveText('Log');
  expect(await page.content()).not.toMatch(/SECRET-|secret-topic/);
});
