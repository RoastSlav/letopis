// The keyboard-only flows: one of each kind, walked with the
// keyboard alone — focus and typed keys, never a pointer: login, a sent chat
// message, an item edited and saved, a proposal accepted, a setting saved, a
// client revoked. Every target is reached by Tab alone (`tabTo` below — a
// `locator.focus()` would also reach a `tabindex="-1"` control, which no key
// press can), and every result is checked on the page, not only the flash.
import { test, expect, login, code, PASSWORD } from '../fixtures';
import { waitMessages } from '../checks';
import type { Locator, Page } from '@playwright/test';

/**
 * Tab to the target, bounded: until the target is the active element or the
 * walk fails — the keyboard alone reaches it or the flow does not pass.
 */
async function tabTo(page: Page, target: Locator): Promise<void> {
  for (let i = 0; i < 300; i++) {
    if (await target.evaluate((el) => el === document.activeElement)) return;
    await page.keyboard.press('Tab');
  }
  throw new Error('tabTo: the target never took the focus by Tab alone');
}

/** The field's value through the keyboard: Tab to it, take the old text, type. */
async function typeInto(
  page: Page,
  selector: string,
  text: string,
): Promise<void> {
  await tabTo(page, page.locator(selector).first());
  await page.keyboard.press('Control+a');
  await page.keyboard.type(text);
}

test('login by keyboard alone', async ({ page }) => {
  await page.goto('/login');
  await tabTo(page, page.locator('input[name=password]'));
  await page.keyboard.type(PASSWORD);
  await page.keyboard.press('Tab');
  // The reading order carries the walk to the code field.
  expect(
    await page.evaluate(() => (document.activeElement as HTMLInputElement).name),
    'Tab carries the walk to the code field',
  ).toBe('code');
  await page.keyboard.type(await code());
  await page.keyboard.press('Enter');
  await expect(page).toHaveURL(/\/$/);
  await expect(page.locator('h1')).toHaveText('Home');
});

test('a chat message sent by keyboard alone', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  await typeInto(page, '#text', 'milk by keyboard');
  await page.keyboard.press('Enter');
  await expect(page.locator('#messages li', { hasText: 'milk by keyboard' })).toBeVisible();
  await expect(page.locator('#text')).toHaveValue('');
});

test('an item edited and saved by keyboard alone', async ({ page }) => {
  await login(page);
  await page.goto('/items');
  await typeInto(page, 'input[name=q]', 'Renew the passport');
  await page.keyboard.press('Enter');
  await page.waitForURL(/[?&]q=/);
  await tabTo(page, page.locator('a[href^="/items/"]').first());
  await page.keyboard.press('Enter');
  await expect(page.locator('h1')).toHaveText('Renew the passport');
  await tabTo(page, page.locator('a[href$="/edit"]').first());
  await page.keyboard.press('Enter');
  await typeInto(page, 'input[name=title]', 'Renew the passport in summer');
  await tabTo(page, page.locator('button[name=do][value=save]'));
  await page.keyboard.press('Enter');
  await expect(page.locator('h1')).toHaveText('Renew the passport in summer');
  await expect(page.locator('.msg-ok')).toContainText('Saved.');
});

test('a proposal accepted by keyboard alone', async ({ page }) => {
  await login(page);
  await page.goto('/inbox');
  const card = page
    .locator('.inbox-card')
    .filter({ has: page.locator('h3', { hasText: 'Rename the passport task' }) });
  await tabTo(page, card.getByRole('button', { name: 'Accept', exact: true }));
  await page.keyboard.press('Enter');
  await expect(page.locator('.msg-ok')).toContainText('Accepted. The change is made.');
  // The card is gone from the list, not only the flash standing.
  await expect(card).toHaveCount(0);
});

test('a setting saved by keyboard alone', async ({ page }) => {
  await login(page);
  await page.goto('/settings/budget');
  const entry = page
    .locator('.setting-entry')
    .filter({ has: page.locator('[aria-label="budget.monthly_usd"]') });
  await typeInto(page, '[aria-label="budget.monthly_usd"]', '4.5');
  await tabTo(page, entry.getByRole('button', { name: 'Save', exact: true }));
  await page.keyboard.press('Enter');
  await expect(page.locator('.msg-ok')).toContainText('Saved budget.monthly_usd');
  // The saved value stands on the re-rendered page, not only the flash.
  await expect(entry.locator('input:not([type=hidden])')).toHaveValue('4.5');
});

test('a client revoked by keyboard alone', async ({ page }) => {
  await login(page);
  // The list carries the name only: the walk reaches the client's
  // page by keyboard, where the revoke link stands.
  await page.goto('/clients');
  await tabTo(page, page.locator('a[href="/clients/c/laptop"]'));
  await page.keyboard.press('Enter');
  await expect(page.locator('h1')).toHaveText('laptop');
  await tabTo(page, page.locator('a[href="/clients/revoke?name=laptop"]'));
  await page.keyboard.press('Enter');
  await expect(page.locator('h1')).toHaveText('Revoke laptop?');
  await tabTo(page, page.getByRole('button', { name: 'Revoke', exact: true }));
  await page.keyboard.press('Enter');
  await expect(page).toHaveURL(/\/clients$/);
  await expect(page.locator('.msg-ok')).toContainText('revoked laptop');
  // The client's link is gone from the list, not only the flash standing.
  await expect(page.locator('a[href="/clients/c/laptop"]')).toHaveCount(0);
});
