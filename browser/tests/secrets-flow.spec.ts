// The secrets page: names and dates only — no input, no form,
// no value — and the seed's `LEAKY-SECRET-VALUE` and `LEAKY-ITEM` stand on no
// page of the crawl. No value is planted: the port has
// no field for one, so a planted string cannot reach a page and its absence
// check cannot fail; the seed's two strings are the real check.
import { test, expect, login } from '../fixtures';
import { UNLINKED, crawl } from '../checks';

/** The strings no page may ever hold: the seed's two, in the tokens section. */
const FORBIDDEN = ['LEAKY-SECRET-VALUE', 'LEAKY-ITEM'];

test('the secrets page shows names only and no leaky string stands on any page', async ({
  page,
}) => {
  test.setTimeout(240_000);
  await login(page);
  // The page: the seeded names and their dates, the hint, no input and no form
  // in the main.
  await page.goto('/secrets');
  await expect(page.locator('h1')).toHaveText('Secrets');
  await expect(page.locator('main')).toContainText('discord_token');
  await expect(page.locator('main')).toContainText('web_totp');
  await expect(page.locator('main')).toContainText('a_very_long_secret_name_');
  await expect(page.locator('main input')).toHaveCount(0);
  await expect(page.locator('main form')).toHaveCount(0);
  const clean = async () => {
    const html = await page.content();
    for (const word of FORBIDDEN) {
      expect(html, `the page holds no "${word}"`).not.toContain(word);
    }
  };
  await clean();
  // The tokens section, where the leaky value and item are seeded: the hidden
  // key stands as its placeholder, never its value.
  await page.goto('/settings/tokens');
  await expect(page.locator('input[aria-label="tokens.backup"]')).toHaveValue('');
  await clean();
  // Every page of the crawl holds none of the three — and the unlinked routes
  // too, the ones no link reaches.
  await page.goto('/');
  const pages = await crawl(page);
  expect(pages.length, 'the crawl found pages').toBeGreaterThan(10);
  for (const url of [...pages, ...UNLINKED.map((route) => route.url)]) {
    await page.goto(url);
    await clean();
  }
});