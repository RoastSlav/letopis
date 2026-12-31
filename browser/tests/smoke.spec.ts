// The smoke test of the browser setup: the fixture, the
// helpers and the server together — a good login lands on Home, a wrong
// password shows the refusal and stays on the login page.
import { test, expect, login, code } from '../fixtures';

test('login lands on Home', async ({ page }) => {
  await login(page);
  await expect(page.locator('h1')).toHaveText('Home');
  await expect(page).toHaveURL(/\/$/);
});

test('a wrong password shows the refusal and stays on the login page', async ({ page }) => {
  await page.goto('/login');
  await page.fill('input[name=password]', 'not the password');
  await page.fill('input[name=code]', await code());
  await page.click('button:has-text("Log in")');
  await expect(page.locator('#login-message')).toContainText('Wrong password or code.');
  await expect(page).toHaveURL(/\/login$/);
});
