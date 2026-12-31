// The stateful admin's browser checks: one test per group —
// a saved setting, a new client, a trusted provider, an approved plugin —
// each showing the change on the reloaded page. The server is the example
// with its stateful admin port, so every change stands after a reload.
import { test, expect, login } from '../fixtures';

/** The card whose heading holds `name`, on the cards lists. */
function card(page: import('@playwright/test').Page, name: string) {
  return page.locator('li.card').filter({ has: page.locator('h2', { hasText: name }) });
}

test('a saved setting stands on the reloaded page', async ({ page }) => {
  await login(page);
  await page.goto('/settings/budget');
  const input = page.locator('input[aria-label="budget.monthly_usd"]');
  await expect(input).toHaveValue('3');
  await input.fill('4.5');
  await page.locator('form.setting-form button', { hasText: 'Save' }).click();
  // the saved flash says what happened — `Saved {path}` — and
  // holds no change id.
  await expect(page.locator('.msg-ok')).toContainText('Saved budget.monthly_usd');
  await expect(page.locator('.msg-ok')).not.toContainText('(change');
  await page.reload();
  await expect(page.locator('input[aria-label="budget.monthly_usd"]')).toHaveValue('4.5');
});

test('a new client stands on the reloaded page', async ({ page }) => {
  await login(page);
  await page.goto('/clients/new');
  await page.fill('input[name=name]', 'browser-worker');
  await page.click('button:has-text("Add client")');
  await expect(page.locator('h1')).toContainText('browser-worker added');
  await page.click('a:has-text("I have copied it")');
  await expect(page).toHaveURL(/\/clients\/c\/browser-worker$/);
  await page.goto('/clients');
  await page.reload();
  await expect(page.locator('a[href="/clients/c/browser-worker"]')).toContainText('browser-worker');
});

// The trust is a settings write: the bar and the
// history row stand at once, the card's flag flips only after the apply —
// the real port's providers read comes from the running hub.
test('a trusted provider stands after the apply', async ({ page }) => {
  await login(page);
  await page.goto('/ai');
  await page.click('a[href="/trust/trust?provider=homebox"]');
  await expect(page.locator('h1')).toContainText('Trust homebox?');
  await page.click('button:has-text("Trust")');
  await expect(page.locator('.msg-ok')).toContainText('is now trusted');
  await expect(page.getByText('1 change waits for a restart.')).toBeVisible();
  await expect(card(page, 'homebox')).toContainText('Trust');
  await page.goto('/settings/history');
  await expect(page.locator('a[href="/settings/providers"]')).toBeVisible();
  await page.goto('/settings/apply');
  await page.click('button:has-text("Restart Letopis")');
  // The wait page stands before the next read: the apply has
  // answered and the hub stands on the new settings when /ai reads them.
  await expect(page.locator('h1')).toContainText('Restarting');
  await page.goto('/ai');
  await expect(card(page, 'homebox')).toContainText('May see sensitive items.');
});

test('an approved plugin stands on the reloaded page', async ({ page }) => {
  await login(page);
  await page.goto('/plugins');
  await page.click('a[href="/plugins/notes/review"]');
  await expect(page.locator('h1')).toContainText('Review notes');
  await page.check('input[name=confirm]');
  await page.click('button:has-text("Approve this exact program")');
  await expect(page.locator('.msg-ok')).toContainText('approved');
  await page.reload();
  await expect(card(page, 'notes')).toContainText('Off');
  await expect(card(page, 'notes')).not.toContainText('Needs your approval');
});