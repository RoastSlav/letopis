// The settings flows: a value, a list and a switch each saved
// and standing on the reloaded page; a refused value on a key that already
// stands coming back with the fault's words and the stored text, never the
// typed one; a refused new key keeping the key and dropping the value, and
// never stored; the saved value removed; and a new key added. Then the
// history showing every change with its diff, each undo putting the old value
// back and standing in the history itself over the reversed diff.
import { test, expect, login, control } from '../fixtures';
import type { Page } from '@playwright/test';

/** The entry that holds the control whose `aria-label` is the key's path. */
function entry(page: Page, path: string) {
  return page.locator('.setting-entry').filter({ has: page.locator(`[aria-label="${path}"]`) });
}

/** The entry's own control: its input, select or text area, never the hidden
 * csrf and path fields of the form around it. */
function controlOf(page: Page, path: string) {
  return entry(page, path).locator('input:not([type=hidden]), select, textarea');
}

/** Press the entry's Save button — never the "Remove the saved value" one. */
async function saveEntry(page: Page, path: string): Promise<void> {
  await entry(page, path).getByRole('button', { name: 'Save', exact: true }).click();
}

/** The section's "Add a key" details, opened when it stands closed. */
async function openAdd(page: Page): Promise<void> {
  const details = page.locator('details.system').first();
  if ((await details.getAttribute('open')) === null) {
    await details.locator('summary').click();
  }
}

test('the settings flow: a value, a list and a switch, the refusals, the removal and a new key', async ({
  page,
}) => {
  test.setTimeout(120_000);
  await login(page);
  // A value: the number box saves, the flash names the key and the value stands
  // on the reloaded page.
  await page.goto('/settings/budget');
  await expect(controlOf(page, 'budget.monthly_usd')).toHaveValue('3');
  await controlOf(page, 'budget.monthly_usd').fill('4.5');
  await saveEntry(page, 'budget.monthly_usd');
  await expect(page.locator('.msg-ok')).toContainText('Saved budget.monthly_usd');
  await page.reload();
  await expect(controlOf(page, 'budget.monthly_usd')).toHaveValue('4.5');
  // A list: the TOML array saves and the text area holds it back.
  await page.goto('/settings/roles');
  await expect(controlOf(page, 'roles.quick_pass')).toHaveValue('[..]');
  await controlOf(page, 'roles.quick_pass').fill('["codex", "homebox"]');
  await saveEntry(page, 'roles.quick_pass');
  await expect(page.locator('.msg-ok')).toContainText('Saved roles.quick_pass');
  await page.reload();
  await expect(controlOf(page, 'roles.quick_pass')).toHaveValue('["codex", "homebox"]');
  // A switch: the On/Off select saves and the reloaded page shows Off.
  await page.goto('/settings/providers');
  await controlOf(page, 'providers.codex.enabled').selectOption('false');
  await saveEntry(page, 'providers.codex.enabled');
  await expect(page.locator('.msg-ok')).toContainText('Saved providers.codex.enabled');
  await page.reload();
  await expect(controlOf(page, 'providers.codex.enabled')).toHaveValue('false');
  // A refused value on a key that stands: the fault's words in the error and
  // the stored value in the box — the typed text is not kept.
  await page.goto('/settings/budget');
  await control('/__refuse/set_setting');
  await controlOf(page, 'budget.monthly_usd').fill('9.9');
  await saveEntry(page, 'budget.monthly_usd');
  await expect(page.locator('.msg-error')).toContainText('the hub refused the change');
  await expect(controlOf(page, 'budget.monthly_usd')).toHaveValue('4.5');
  // A refused new key: the key stays in its field, the value is dropped and the
  // fault's words stand at the key field.
  await control('/__refuse/set_setting');
  await openAdd(page);
  await page.fill('#add-key', 'extra');
  await page.fill('#add-value', '7');
  await page.getByRole('button', { name: 'Add key', exact: true }).click();
  await expect(page.locator('#add-key-error')).toContainText('the hub refused the change');
  await expect(page.locator('#add-key')).toHaveValue('extra');
  await expect(page.locator('#add-value')).toHaveValue('');
  // The refused key is never stored: the 400 page above rendered the sections
  // read before the call, so a fresh read of the section carries no such entry.
  await page.goto('/settings/budget');
  await expect(entry(page, 'budget.extra')).toHaveCount(0);
  // Remove the saved value: the flash names the unset and the entry leaves the
  // section, the key gone from the stored keys.
  await page
    .getByRole('button', { name: 'Remove the saved value for budget.monthly_usd', exact: true })
    .click();
  await expect(page.locator('.msg-ok')).toContainText('Removed the saved value of budget.monthly_usd');
  await page.reload();
  await expect(entry(page, 'budget.monthly_usd')).toHaveCount(0);
  // Add a key: the new key stands on the reloaded page with its value.
  await openAdd(page);
  await page.fill('#add-key', 'extra');
  await page.fill('#add-value', '7');
  await page.getByRole('button', { name: 'Add key', exact: true }).click();
  await expect(page.locator('.msg-ok')).toContainText('Saved budget.extra');
  await page.reload();
  await expect(controlOf(page, 'budget.extra')).toHaveValue('7');
});

/** One change's history row: the one whose diff names `text`. */
function row(page: Page, text: string) {
  return page.locator('tbody tr').filter({ hasText: text });
}

/** Undo the change whose diff names `text`, and land back on the history. */
async function undoChange(page: Page, text: string): Promise<void> {
  await row(page, text).getByRole('button', { name: 'Undo', exact: true }).click();
  await expect(page.locator('.msg-ok')).toContainText('Undone');
}

test('the settings history shows each change and every undo restores it', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page);
  // Three changes in three sections: a value, a list and a switch, each one
  // saved with its flash standing before the next.
  await page.goto('/settings/budget');
  await controlOf(page, 'budget.monthly_usd').fill('4.5');
  await saveEntry(page, 'budget.monthly_usd');
  await expect(page.locator('.msg-ok')).toContainText('Saved budget.monthly_usd');
  await page.goto('/settings/roles');
  await controlOf(page, 'roles.quick_pass').fill('["codex", "homebox"]');
  await saveEntry(page, 'roles.quick_pass');
  await expect(page.locator('.msg-ok')).toContainText('Saved roles.quick_pass');
  await page.goto('/settings/providers');
  await controlOf(page, 'providers.codex.enabled').selectOption('false');
  await saveEntry(page, 'providers.codex.enabled');
  await expect(page.locator('.msg-ok')).toContainText('Saved providers.codex.enabled');
  // Every change stands in its own row, newest first, each with its diff.
  await page.goto('/settings/history');
  const rows = page.locator('tbody tr');
  await expect(rows).toHaveCount(5);
  await expect(rows.nth(0)).toContainText('Changed providers.codex.enabled: true → false');
  await expect(rows.nth(1)).toContainText(
    'Changed roles.quick_pass: [codex, homebox, cloud] → [codex, homebox]',
  );
  await expect(rows.nth(2)).toContainText('Changed budget.monthly_usd: 3 → 4.5');
  // The switch back: the section page reads On again.
  await undoChange(page, 'Changed providers.codex.enabled');
  await page.goto('/settings/providers');
  await expect(controlOf(page, 'providers.codex.enabled')).toHaveValue('true');
  // The list back: the text area holds what the section held before.
  await page.goto('/settings/history');
  await undoChange(page, 'Changed roles.quick_pass');
  await page.goto('/settings/roles');
  await expect(controlOf(page, 'roles.quick_pass')).toHaveValue('[..]');
  // The value back, and the three undo rows in the history too: newest first,
  // each an "undo of" row over its change's own diff reversed.
  await page.goto('/settings/history');
  await undoChange(page, 'Changed budget.monthly_usd');
  await expect(rows).toHaveCount(8);
  await expect(rows.nth(0)).toContainText('undo of');
  await expect(rows.nth(0)).toContainText('Changed budget.monthly_usd: 4.5 → 3');
  await expect(rows.nth(1)).toContainText('undo of');
  await expect(rows.nth(1)).toContainText(
    'Changed roles.quick_pass: [codex, homebox] → [codex, homebox, cloud]',
  );
  await expect(rows.nth(2)).toContainText('undo of');
  await expect(rows.nth(2)).toContainText('Changed providers.codex.enabled: false → true');
  await page.goto('/settings/budget');
  await expect(controlOf(page, 'budget.monthly_usd')).toHaveValue('3');
});

test('the apply and restart: the bar while changes wait, the quiet link when none do', async ({
  page,
}) => {
  test.setTimeout(120_000);
  await login(page);
  // Nothing waits: no bar, and the quiet "Restart Letopis…" link at the right
  // of the heading.
  await page.goto('/settings');
  await expect(page.locator('.msg-note', { hasText: 'waits for a restart' })).toHaveCount(0);
  await expect(page.locator('.head-apply a')).toHaveText('Restart Letopis…');
  // One change waits: the bar names it with its own restart link, and the quiet
  // one is gone.
  await page.goto('/settings/budget');
  await controlOf(page, 'budget.monthly_usd').fill('4.5');
  await saveEntry(page, 'budget.monthly_usd');
  await expect(page.getByText('1 change waits for a restart.')).toBeVisible();
  await expect(page.locator('.head-apply')).toHaveCount(0);
  // The question, reached through the bar's own link: the warning, the hidden
  // confirm=yes and no box to tick.
  await page.locator('.msg-note .msg-action a', { hasText: 'Restart Letopis…' }).click();
  await expect(page.locator('h1')).toHaveText('Restart Letopis?');
  await expect(page.locator('.confirm-text')).toContainText('Letopis restarts.');
  await expect(page.locator('input[name=confirm]')).toHaveAttribute('type', 'hidden');
  await expect(page.locator('input[name=confirm]')).toHaveValue('yes');
  await expect(page.locator('input[type=checkbox]')).toHaveCount(0);
  // The press: the wait page stands and the server stays up — Settings answers
  // again, nothing waits any more, and the quiet link is back and leads to the
  // question.
  await page.getByRole('button', { name: 'Restart Letopis', exact: true }).click();
  await expect(page).toHaveURL(/\/settings\/restarting/);
  await expect(page.locator('h1')).toHaveText('Restarting');
  await expect(page.locator('#restart-wait')).toContainText('Finishing running work');
  await page.goto('/settings');
  await expect(page.locator('h1')).toHaveText('Settings');
  await expect(page.locator('.msg-note', { hasText: 'waits for a restart' })).toHaveCount(0);
  await page.locator('.head-apply a').click();
  await expect(page.locator('h1')).toHaveText('Restart Letopis?');
});
