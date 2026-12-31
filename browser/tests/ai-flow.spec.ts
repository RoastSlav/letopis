// The AI connections flow: the trust goes through the question
// page, and — a settings write — the history
// row and the restart bar stand at once while the card's flag waits for the
// apply; the restart flips it, the stop form writes it back the same way. The
// result is checked on the page, not only the flash.
import { test, expect, login } from '../fixtures';
import type { Page } from '@playwright/test';

/** The card whose heading holds `name`, on the /ai cards list. */
function card(page: Page, name: string) {
  return page.locator('li.card').filter({ has: page.locator('h2', { hasText: name }) });
}

/** Restart through the question page and wait for the wait page. */
async function restart(page: Page): Promise<void> {
  await page.goto('/settings/apply');
  await page.getByRole('button', { name: 'Restart Letopis', exact: true }).click();
  await expect(page.locator('h1')).toHaveText('Restarting');
}

test('the AI connections: trust and stop trusting through the question page', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page);
  // homebox stands untrusted in the seed: the never line and the Trust link.
  await page.goto('/ai');
  await expect(card(page, 'homebox')).toContainText('Never gets sensitive items.');
  await page.click('a[href="/trust/trust?provider=homebox"]');
  // The question page: the hidden confirm, no box.
  await expect(page.locator('h1')).toHaveText('Trust homebox?');
  await expect(page.locator('.confirm-text')).toContainText(
    'may then receive sensitive personal data',
  );
  await expect(page.locator('input[name=confirm]')).toHaveAttribute('type', 'hidden');
  await expect(page.locator('input[name=confirm]')).toHaveValue('yes');
  await expect(page.locator('input[type=checkbox]')).toHaveCount(0);
  await page.getByRole('button', { name: 'Trust', exact: true }).click();
  // The trust: the flash says it takes effect after a restart, and the restart
  // bar stands at once.
  await expect(page).toHaveURL(/\/ai$/);
  await expect(page.locator('.msg-ok')).toContainText('homebox is now trusted');
  await expect(page.locator('.msg-ok')).toContainText('It takes effect after a restart.');
  await expect(page.getByText('1 change waits for a restart.')).toBeVisible();
  // The history row stands at the same write: newest first, the providers
  // section, the added trusted key.
  await page.goto('/settings/history');
  const first = page.locator('tbody tr').first();
  await expect(first).toContainText('Saved');
  await expect(first).toContainText('providers.homebox.trusted');
  // The card changes only after the apply: still the never line, still the
  // Trust link.
  await page.goto('/ai');
  await expect(card(page, 'homebox')).toContainText('Never gets sensitive items.');
  await expect(
    card(page, 'homebox').locator('a[href="/trust/trust?provider=homebox"]'),
  ).toBeVisible();
  await expect(page.getByText('1 change waits for a restart.')).toBeVisible();
  // The restart: the wait page, then the card stands trusted with the stop form.
  await restart(page);
  await page.goto('/ai');
  await expect(card(page, 'homebox')).toContainText('May see sensitive items.');
  await expect(
    card(page, 'homebox').locator('button:has-text("Stop trusting")'),
  ).toBeVisible();
  await expect(page.getByText('1 change waits for a restart.')).toHaveCount(0);
  // Stop trusting: the stop form writes it back the same way — the bar at once,
  // the card until the restart.
  await card(page, 'homebox').locator('button:has-text("Stop trusting")').click();
  await expect(page.locator('.msg-ok')).toContainText('homebox is no longer trusted');
  await expect(page.getByText('1 change waits for a restart.')).toBeVisible();
  await expect(card(page, 'homebox')).toContainText('May see sensitive items.');
  await restart(page);
  await page.goto('/ai');
  await expect(card(page, 'homebox')).toContainText('Never gets sensitive items.');
  await expect(
    card(page, 'homebox').locator('a[href="/trust/trust?provider=homebox"]'),
  ).toBeVisible();
});