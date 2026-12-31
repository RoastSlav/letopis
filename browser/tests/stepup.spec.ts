// The step-up flow: a bulk undo — the action whose result
// persists — asks for a fresh code once the login's five-minute step-up is
// gone, refuses the login's own replayed code (still in its window), the stale
// and the wrong codes with the fixed words, returns to the run page as a GET
// without replaying the undo, and the second press happens exactly once. One
// fresh server, one flow.
import { test, expect, loginWith, code, control } from '../fixtures';

test('the bulk undo asks for a fresh code and happens once', async ({ page }) => {
  // The login's code, kept in hand: the replay check below and the stale-code
  // refusal after the ticks use it.
  const loginCode = await code();
  await loginWith(page, loginCode);
  await expect(page.locator('h1')).toHaveText('Home');
  const firstRun = (await control('/__w1')).split(' ')[0];
  // The login's own code, still inside its window but claimed by the login:
  // at the step-up form it is a replay, refused before the five minutes run
  // out — the refusal is the claim, not the age.
  await page.goto(`/stepup?next=/log/${firstRun}`);
  await expect(page.locator('h1')).toHaveText("Confirm it's you");
  await page.fill('input[name=code]', loginCode);
  await page.click('button:has-text("Confirm")');
  await expect(page.locator('#stepup-message')).toContainText('Wrong code.');
  // The login counts as stepped up for five minutes: eleven ticks move the
  // fake clock 5.5 minutes, past the window, so the bulk undo asks again.
  for (let i = 0; i < 11; i++) await code();
  await page.goto(`/log/${firstRun}`);
  const undoAll = page.locator('button', { hasText: 'Undo all' });
  await expect(undoAll).toBeVisible();
  // The press asks for a fresh code: the step-up form, not the undo.
  await undoAll.click();
  await expect(page).toHaveURL(/\/stepup\?next=/);
  await expect(page.locator('h1')).toHaveText("Confirm it's you");
  // The same code, now eleven steps old, is refused too: stale and claimed.
  await page.fill('input[name=code]', loginCode);
  await page.click('button:has-text("Confirm")');
  await expect(page.locator('#stepup-message')).toContainText('Wrong code.');
  // The refusal re-renders the form: still on the step-up page, no rotation.
  await expect(page).toHaveURL(/\/stepup$/);
  // A wrong code — two steps old, outside the window — is refused too.
  const wrong = await code();
  await code();
  await code();
  await page.fill('input[name=code]', wrong);
  await page.click('button:has-text("Confirm")');
  await expect(page.locator('#stepup-message')).toContainText('Wrong code.');
  // The fresh code steps the session up and returns to the run page — a GET,
  // the undo POST is not replayed: the button still stands.
  await page.fill('input[name=code]', await code());
  await page.click('button:has-text("Confirm")');
  await expect(page).toHaveURL(new RegExp(`/log/${firstRun}$`));
  await expect(undoAll).toBeVisible();
  // The undo has not happened: the run's note still stands on Items.
  await page.goto('/items?q=oat');
  await expect(
    page.locator('a[href^="/items/"]', { hasText: 'oat milk' }),
  ).toHaveCount(1);
  // Press again: the stepped-up session undoes the whole run, once.
  await page.goto(`/log/${firstRun}`);
  await undoAll.click();
  await expect(page).toHaveURL(new RegExp(`/log/${firstRun}\\?done=6$`));
  await expect(undoAll).toHaveCount(0);
  await expect(page.locator('body')).toContainText('6 changes undone.');
  // The result persists: the run's note is gone from Items.
  await page.goto('/items?q=oat');
  await expect(
    page.locator('a[href^="/items/"]', { hasText: 'oat milk' }),
  ).toHaveCount(0);
  await expect(page.locator('.empty')).toContainText('Nothing found');
});
