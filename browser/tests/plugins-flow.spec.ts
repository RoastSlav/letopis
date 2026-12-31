// The plugins flow: the review page read, the exact program
// approved through the one confirm box — and refused without it — then the card
// turned on and off. Every result is checked on the page, not only the flash.
import { test, expect, login } from '../fixtures';
import type { Page } from '@playwright/test';

/** The preview's digest the review page carries: 64 hex characters. */
const DIGEST = 'ab12'.repeat(16);

/** The card whose heading holds `name`, on the /plugins cards list. */
function card(page: Page, name: string) {
  return page.locator('li.card').filter({ has: page.locator('h2', { hasText: name }) });
}

test('the plugins: review, approve the exact program, refused without the box, on and off', async ({
  page,
}) => {
  test.setTimeout(120_000);
  await login(page);
  // The notes card stands "Needs your approval" with its Review link.
  await page.goto('/plugins');
  await expect(card(page, 'notes').locator('.card-state')).toHaveText('Needs your approval');
  await page.click('a[href="/plugins/notes/review"]');
  // The review page: what it does, what it may see, whom it talks to, its
  // secrets and jobs, then "The program" with the exact digest.
  await expect(page.locator('h1')).toHaveText('Review notes 1.2.0');
  await expect(page.locator('.intro')).toContainText('Approving may ask for a fresh authenticator code.');
  await expect(page.locator('main')).toContainText('Reads <b>notes</b> from a folder');
  await expect(page.locator('main')).toContainText('api.example.org');
  await expect(page.locator('main')).toContainText('bank_key');
  const program = page.locator('details.review-program');
  await expect(program).not.toHaveAttribute('open');
  await program.locator('summary').click();
  await expect(program).toContainText('/home/letopis/plugins/notes/target/release');
  await expect(page.locator('input[name=digest]')).toHaveValue(DIGEST);
  await expect(page.locator('input[name=name]')).toHaveValue('notes');
  // The one confirm box: refused without it — the fault on the review page.
  await expect(page.locator('input[type=checkbox]')).toHaveCount(1);
  await page.getByRole('button', { name: 'Approve this exact program', exact: true }).click();
  await expect(page).toHaveURL(/\/plugins\/notes\/review$/);
  await expect(page.locator('.msg-error')).toContainText('Tick the box to confirm');
  await page.goto('/plugins');
  await expect(card(page, 'notes').locator('.card-state')).toHaveText('Needs your approval');
  // Approve the exact program: the answer on the plugins page, the card now
  // Off with its Turn on and no Review link, the digest nowhere.
  await page.click('a[href="/plugins/notes/review"]');
  await page.check('input[name=confirm]');
  await page.getByRole('button', { name: 'Approve this exact program', exact: true }).click();
  await expect(page).toHaveURL(/\/plugins$/);
  await expect(page.locator('.msg-ok')).toContainText('approved notes; turn it on and restart');
  expect(await page.content(), 'the approved page holds no digest').not.toContain(DIGEST);
  await page.reload();
  await expect(card(page, 'notes').locator('.card-state')).toHaveText('Off');
  await expect(
    card(page, 'notes').locator('a[href="/plugins/notes/review"]'),
  ).toHaveCount(0);
  // Turn notes on: the flash says it starts after a restart, the card On.
  await card(page, 'notes').locator('button:has-text("Turn on")').click();
  await expect(page.locator('.msg-ok')).toContainText('enabled notes; it starts after a restart');
  await page.reload();
  await expect(card(page, 'notes').locator('.card-state')).toHaveText('On');
  // Turn finance off: the flash says it stops after a restart, the card Off.
  await card(page, 'finance').locator('button:has-text("Turn off")').click();
  await expect(page.locator('.msg-ok')).toContainText('disabled finance; it stops after a restart');
  await page.reload();
  await expect(card(page, 'finance').locator('.card-state')).toHaveText('Off');
});