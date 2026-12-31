// The clients flows: an added client shows its token once and
// never again, a trusted add goes through its question page first, the scopes
// change on the client's page, trust and stop trusting stand there, the revoke
// goes through its confirm page with the hidden `confirm` and no box, and the
// refusals stand: a stale code asks for a fresh one, an unknown client is the
// 404, a taken name is refused on the add page. Every result is checked on the
// page, not only the flash.
import { test, expect, login, code } from '../fixtures';

/** The fixed fake token the example hands out: `lt_` + 64 `a`s. */
const TOKEN = 'lt_' + 'a'.repeat(64);

/** The scope boxes' values in the form's order: the enum's own, then plugins. */
const SCOPES = ['read', 'write', 'collect', 'voice'];

test('adding a client: the token stands once and a trusted add asks first', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page);
  // The add form: the defaults pre-checked, the trusted box unticked.
  await page.goto('/clients/new');
  await expect(page.locator('h1')).toHaveText('Add a client');
  for (const scope of SCOPES) {
    const box = page.locator(`input[name=scope][value=${scope}]`);
    if (scope === 'read' || scope === 'write') {
      await expect(box).toBeChecked();
    } else {
      await expect(box).not.toBeChecked();
    }
  }
  await expect(page.locator('input[name=trusted]')).not.toBeChecked();
  // An untrusted add: the token page, the token in the read-only field once.
  await page.fill('input[name=name]', 'browser-worker');
  await page.getByRole('button', { name: 'Add client', exact: true }).click();
  await expect(page.locator('h1')).toHaveText('Client browser-worker added');
  await expect(page.locator('.msg-warn')).toContainText('Copy it now. It is shown only this once.');
  await expect(page.locator('#token-field')).toHaveValue(TOKEN);
  expect(
    (await page.content()).split(TOKEN).length - 1,
    'the token stands exactly once on the page',
  ).toBe(1);
  // The reload never shows it again: the add stands taken, so the page it
  // answers with holds no token.
  await page.reload();
  expect(await page.content(), 'the token stands nowhere after the reload').not.toContain(TOKEN);
  // The added client stands on the list and on its own page, and neither holds
  // the token.
  await page.goto('/clients');
  await expect(page.locator('a[href="/clients/c/browser-worker"]')).toHaveCount(1);
  expect(await page.content(), 'the list holds no token').not.toContain(TOKEN);
  await page.click('a[href="/clients/c/browser-worker"]');
  expect(await page.content(), 'the client page holds no token').not.toContain(TOKEN);
  // A trusted add: the question page first — the hidden confirm, no box, the
  // name and the scopes riding as hidden fields — then the token.
  await page.goto('/clients/new');
  await page.fill('input[name=name]', 'trusted-worker');
  await page.check('input[name=trusted]');
  await page.getByRole('button', { name: 'Add client', exact: true }).click();
  await expect(page.locator('h1')).toHaveText('Add trusted-worker?');
  await expect(page.locator('.confirm-text')).toContainText(
    'this client may then be shown sensitive personal data',
  );
  await expect(page.locator('input[name=confirm]')).toHaveAttribute('type', 'hidden');
  await expect(page.locator('input[name=confirm]')).toHaveValue('yes');
  await expect(page.locator('input[type=checkbox]')).toHaveCount(0);
  await expect(page.locator('input[name=name]')).toHaveValue('trusted-worker');
  await page.getByRole('button', { name: 'Add and let it see sensitive items', exact: true }).click();
  await expect(page.locator('h1')).toHaveText('Client trusted-worker added');
  await expect(page.locator('#token-field')).toHaveValue(TOKEN);
  // The trusted client stands trusted on its page, with the stop form, and its
  // page and the list hold no token.
  await page.click('a:has-text("I have copied it")');
  await expect(page).toHaveURL(/\/clients\/c\/trusted-worker$/);
  await expect(page.locator('main')).toContainText('May see sensitive items.');
  await expect(page.locator('button:has-text("Stop trusting")')).toBeVisible();
  expect(await page.content(), 'the trusted client page holds no token').not.toContain(TOKEN);
  await page.goto('/clients');
  await expect(page.locator('a[href="/clients/c/trusted-worker"]')).toHaveCount(1);
  expect(await page.content(), 'the list holds no token for the trusted add').not.toContain(TOKEN);
});

test('the client page: scopes, trust, stop trusting, the revoke and the refusals', async ({
  page,
}) => {
  test.setTimeout(120_000);
  await login(page);
  // laptop stands trusted in the seed: the stop form, no question.
  await page.goto('/clients');
  await page.click('a[href="/clients/c/laptop"]');
  await expect(page.locator('h1')).toHaveText('laptop');
  await expect(page.locator('main')).toContainText('May see sensitive items.');
  await page.click('button:has-text("Stop trusting")');
  await expect(page.locator('.msg-ok')).toContainText('laptop is no longer trusted');
  await expect(page.locator('main')).toContainText('Never gets sensitive items.');
  // Trust through its question page: the hidden confirm, no box.
  await page.click('a[href="/clients/trust?name=laptop"]');
  await expect(page.locator('h1')).toHaveText('Trust laptop?');
  await expect(page.locator('input[name=confirm]')).toHaveAttribute('type', 'hidden');
  await expect(page.locator('input[type=checkbox]')).toHaveCount(0);
  await page.getByRole('button', { name: 'Trust', exact: true }).click();
  await expect(page).toHaveURL(/\/clients\/c\/laptop$/);
  await expect(page.locator('.msg-ok')).toContainText('laptop is now trusted');
  await expect(page.locator('main')).toContainText('May see sensitive items.');
  // The scopes change: collect out, read in, saved and standing after reload.
  await page.uncheck('input[name=scope][value=collect]');
  await page.check('input[name=scope][value=read]');
  await page.getByRole('button', { name: 'Save', exact: true }).click();
  await expect(page.locator('.msg-ok')).toContainText('Scopes saved.');
  await page.reload();
  await expect(page.locator('input[name=scope][value=read]')).toBeChecked();
  await expect(page.locator('input[name=scope][value=collect]')).not.toBeChecked();
  // The revoke through its confirm page: the two sentences, the hidden confirm,
  // no box; the answer lands on the list and the client in its drawer.
  await page.click('a[href="/clients/revoke?name=laptop"]');
  await expect(page.locator('h1')).toHaveText('Revoke laptop?');
  await expect(page.locator('.confirm-text')).toContainText(
    'Its token stops working at once. This cannot be undone.',
  );
  await expect(page.locator('input[name=confirm]')).toHaveAttribute('type', 'hidden');
  await expect(page.locator('input[type=checkbox]')).toHaveCount(0);
  await page.getByRole('button', { name: 'Revoke', exact: true }).click();
  await expect(page).toHaveURL(/\/clients$/);
  await expect(page.locator('.msg-ok')).toContainText('revoked laptop');
  await page.click('details.revoked summary');
  await expect(page.locator('details.revoked')).toContainText('laptop');
  // The revoked client's page is the 404.
  await page.goto('/clients/c/laptop');
  await expect(page.locator('h1')).toHaveText('Page not found');
  // A taken name: the refusal on the add page, hermes left unchanged on the
  // list — its trust tag and its scope words stand as they were.
  await page.goto('/clients');
  const hermes = page.locator('tbody tr').filter({ hasText: 'hermes' });
  await expect(hermes.locator('td[data-label="Trust"]')).toHaveText('Sees sensitive items');
  await expect(hermes.locator('td[data-label="May"]')).toHaveText('Read, add and change');
  await page.goto('/clients/new');
  await page.fill('input[name=name]', 'hermes');
  await page.getByRole('button', { name: 'Add client', exact: true }).click();
  await expect(page.locator('.msg-error')).toContainText('a client named hermes already exists');
  await page.goto('/clients');
  await expect(page.locator('a[href="/clients/c/hermes"]')).toBeVisible();
  await expect(hermes.locator('td[data-label="Trust"]')).toHaveText('Sees sensitive items');
  await expect(hermes.locator('td[data-label="May"]')).toHaveText('Read, add and change');
  // A stale code on the action itself: the form filled while fresh, eleven
  // ticks past the window, the add press goes to the step-up and nothing is
  // added without the fresh code.
  await page.goto('/clients/new');
  await page.fill('input[name=name]', 'stale-worker');
  for (let i = 0; i < 11; i++) await code();
  await page.getByRole('button', { name: 'Add client', exact: true }).click();
  await expect(page).toHaveURL(/\/stepup\?next=%2Fclients%2Fnew/);
  await expect(page.locator('h1')).toHaveText("Confirm it's you");
  await page.fill('input[name=code]', await code());
  await page.getByRole('button', { name: 'Confirm', exact: true }).click();
  await expect(page).toHaveURL(/\/clients\/new$/);
  // The list: a known client stands, and nothing named stale-worker.
  await page.goto('/clients');
  await expect(page.locator('a[href="/clients/c/hermes"]')).toBeVisible();
  await expect(page.locator('a[href="/clients/c/stale-worker"]')).toHaveCount(0);
  // An unknown client is the 404.
  await page.goto('/clients/c/no-such-client');
  await expect(page.locator('h1')).toHaveText('Page not found');
});