// The login flows: the right credentials land on Home, the
// wrong password and the wrong code are refused with the fixed words on the
// login page, a reused code is refused, the `next` of a logged-out page is
// kept and comes back after the login, and the logout ends the session so the
// protected pages ask for the login again. Every test gets one fresh server.
import { test, expect, login, loginWith, code, PASSWORD } from '../fixtures';

test('right credentials land on Home', async ({ page }) => {
  await login(page);
  await expect(page.locator('h1')).toHaveText('Home');
  await expect(page).toHaveURL(/\/$/);
});

test('a wrong password is refused and stays on the login page', async ({ page }) => {
  await page.goto('/login');
  await page.fill('input[name=password]', 'not the password');
  await page.fill('input[name=code]', await code());
  await page.click('button:has-text("Log in")');
  await expect(page.locator('#login-message')).toContainText('Wrong password or code.');
  await expect(page).toHaveURL(/\/login$/);
});

test('a wrong code is refused and stays on the login page', async ({ page }) => {
  // The first code is kept while the clock moves two steps on: two steps old,
  // outside the window, refused like any wrong code.
  const stale = await code();
  await code();
  await code();
  await page.goto('/login');
  await page.fill('input[name=password]', PASSWORD);
  await page.fill('input[name=code]', stale);
  await page.click('button:has-text("Log in")');
  await expect(page.locator('#login-message')).toContainText('Wrong password or code.');
  await expect(page).toHaveURL(/\/login$/);
});

test('a reused code is refused', async ({ page }) => {
  // The code that logged in once is claimed: the second login with it is a
  // replay, refused with the same fixed words — after a logout, so no session
  // stands in the way.
  const used = await code();
  await loginWith(page, used);
  await expect(page.locator('h1')).toHaveText('Home');
  await page.click('button:has-text("Log out")');
  await expect(page).toHaveURL(/\/login$/);
  await page.fill('input[name=password]', PASSWORD);
  await page.fill('input[name=code]', used);
  await page.click('button:has-text("Log in")');
  await expect(page.locator('#login-message')).toContainText('Wrong password or code.');
  await expect(page).toHaveURL(/\/login$/);
});

test('a page asked for while logged out comes back after the login', async ({ page }) => {
  // The logged-out request is kept in `next`: the login page carries it as its
  // hidden field, a refusal keeps it too, and the successful login lands on
  // the page, not on Home.
  await page.goto('/items');
  await expect(page).toHaveURL(/\/login\?next=%2Fitems$/);
  await expect(page.locator('input[name=next]')).toHaveValue('/items');
  await page.fill('input[name=password]', 'not the password');
  await page.fill('input[name=code]', await code());
  await page.click('button:has-text("Log in")');
  await expect(page.locator('#login-message')).toContainText('Wrong password or code.');
  await expect(page.locator('input[name=next]')).toHaveValue('/items');
  await page.fill('input[name=password]', PASSWORD);
  await page.fill('input[name=code]', await code());
  await page.click('button:has-text("Log in")');
  await expect(page).toHaveURL(/\/items$/);
  await expect(page.locator('h1')).toHaveText('Items');
});

test('the logout ends the session and the pages ask again', async ({ page }) => {
  await login(page);
  await expect(page.locator('h1')).toHaveText('Home');
  await page.click('button:has-text("Log out")');
  await expect(page).toHaveURL(/\/login$/);
  // The session is gone: a protected page asks for the login, keeping its target.
  await page.goto('/items');
  await expect(page).toHaveURL(/\/login\?next=%2Fitems$/);
});
