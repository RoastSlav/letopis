// Push-to-talk, in Chromium only: the recording runs on
// the fake media stream (--use-fake-device-for-media-stream, with the fake UI
// so the granted microphone passes headless) and the microphone permission;
// Firefox gets no fake stream here, so its run skips with the reason. The hold
// records, the release uploads the voice note and the fake's reply stands
// behind it.
import { test, expect, login } from '../fixtures';
import { waitMessages } from '../checks';
import type { Page } from '@playwright/test';

/** The shape of a message key: the UUID every recording upload carries. */
const KEY = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/;

/** The list's distance from its bottom, the page's own "at the bottom" measure. */
function distanceFromBottom(page: Page) {
  return page.locator('#messages').evaluate(
    (el) => (el as HTMLElement).scrollHeight - (el as HTMLElement).scrollTop - el.clientHeight,
  );
}

test.use({
  launchOptions: {
    args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'],
  },
});

test('hold-to-talk records a voice note and sends it', async ({ browser, baseURL }, testInfo) => {
  test.skip(
    testInfo.project.name !== 'chromium',
    "push-to-talk runs only in Chromium: the fake media stream flags and the granted microphone permission are Chromium's",
  );
  // The context carries the microphone permission; the fixture's page would
  // ask for it in Firefox too, where the permission does not exist.
  const context = await browser.newContext({ baseURL, permissions: ['microphone'] });
  const page = await context.newPage();
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  const mic = page.locator('#mic');
  const box = await mic.boundingBox();
  expect(box, 'the mic button stands').not.toBeNull();
  // The hold: the button says it records.
  await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2);
  await page.mouse.down();
  await expect(page.locator('#mic-word')).toHaveText('Recording');
  await page.waitForTimeout(800);
  await page.mouse.up();
  // The release uploads: the user's row holds the voice line, the fake answers.
  await expect(page.locator('#messages li', { hasText: '(voice message)' })).toBeVisible({
    timeout: 20_000,
  });
  await expect(
    page.locator('#messages li', { hasText: 'You wrote 0 characters and 1 file(s)' }),
  ).toBeVisible({ timeout: 20_000 });
  await context.close();
});

test('a recording that could not be sent stands behind Send again and Discard', async ({
  browser,
  baseURL,
}, testInfo) => {
  test.skip(
    testInfo.project.name !== 'chromium',
    "push-to-talk runs only in Chromium: the fake media stream flags and the granted microphone permission are Chromium's",
  );
  // The first upload fails: the recording stands in its own row with the
  // server's words. The retry is held on a promise the test releases.
  const context = await browser.newContext({ baseURL, permissions: ['microphone'] });
  const page = await context.newPage();
  let release: () => void = () => {};
  const held = new Promise<void>((done) => {
    release = done;
  });
  let first = true;
  let retries = 0;
  await page.route('**/chat/upload', async (route) => {
    if (first) {
      first = false;
      await route.abort();
      return;
    }
    retries += 1;
    await held;
    await route.continue();
  });
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  const mic = page.locator('#mic');
  const box = await mic.boundingBox();
  expect(box, 'the mic button stands').not.toBeNull();
  await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2);
  await page.mouse.down();
  await expect(page.locator('#mic-word')).toHaveText('Recording');
  await page.waitForTimeout(800);
  await page.mouse.up();
  const row = page.locator('#unsent .chat-unsent-row');
  await expect(row).toBeVisible({ timeout: 15_000 });
  await expect(row).toContainText('Could not reach Letopis. The recording is still here.');
  // The failure's words stand in the row, never in the form's error line.
  await expect(page.locator('#form-error')).toBeHidden();
  await expect(row.getByRole('button', { name: 'Send again' })).toBeVisible();
  await expect(row.getByRole('button', { name: 'Discard' })).toBeVisible();
  // "Send again" runs one post at a time: a second click while the first is
  // held posts nothing. The button carries aria-disabled, not disabled, so the
  // click still reaches it — the guard alone must hold it back.
  const again = row.getByRole('button', { name: 'Send again' });
  await again.click();
  await again.click({ force: true });
  release();
  // The retry went once: the row is gone and the block hides with it.
  await expect(row).toHaveCount(0);
  await expect(page.locator('#unsent')).toHaveAttribute('hidden', '');
  expect(retries, 'the double click posted one retry').toBe(1);
  await context.close();
});

test('the status line announces the start and the end, never the seconds', async ({
  browser,
  baseURL,
}, testInfo) => {
  test.skip(
    testInfo.project.name !== 'chromium',
    "push-to-talk runs only in Chromium: the fake media stream flags and the granted microphone permission are Chromium's",
  );
  const context = await browser.newContext({ baseURL, permissions: ['microphone'] });
  const page = await context.newPage();
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  const mic = page.locator('#mic');
  const box = await mic.boundingBox();
  expect(box, 'the mic button stands').not.toBeNull();
  await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2);
  await page.mouse.down();
  // The status line announces the start; the running seconds stand in their
  // own aria-hidden span, never in the status line.
  await expect(page.locator('#rec-status')).toHaveText('Recording');
  await page.waitForTimeout(800);
  await expect(page.locator('#rec-seconds')).toHaveAttribute('aria-hidden', 'true');
  await expect(page.locator('#rec-seconds')).toHaveText(/\d+ s/);
  await expect(page.locator('#rec-status')).toHaveText('Recording');
  // The release announces the end.
  await page.mouse.up();
  await expect(page.locator('#rec-status')).toHaveText('Recording stopped');
  await context.close();
});

test('the recording carries its key and Send again keeps it', async ({
  browser,
  baseURL,
}, testInfo) => {
  test.skip(
    testInfo.project.name !== 'chromium',
    "push-to-talk runs only in Chromium: the fake media stream flags and the granted microphone permission are Chromium's",
  );
  const context = await browser.newContext({ baseURL, permissions: ['microphone'] });
  const page = await context.newPage();
  const keys: string[] = [];
  let first = true;
  await page.route('**/chat/upload', async (route) => {
    const body = route.request().postData() ?? '';
    keys.push(body.match(/name="key"\s*([0-9a-f-]{36})/)?.[1] ?? '');
    if (first) {
      first = false;
      await route.abort();
      return;
    }
    await route.continue();
  });
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  const mic = page.locator('#mic');
  const box = await mic.boundingBox();
  expect(box, 'the mic button stands').not.toBeNull();
  await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2);
  await page.mouse.down();
  await expect(page.locator('#mic-word')).toHaveText('Recording');
  await page.waitForTimeout(800);
  await page.mouse.up();
  // The first attempt fails and the recording stands; "Send again" files it
  // under the key the first attempt made.
  const row = page.locator('#unsent .chat-unsent-row');
  await expect(row).toBeVisible({ timeout: 15_000 });
  await row.getByRole('button', { name: 'Send again' }).click();
  await expect(row).toHaveCount(0);
  expect(keys).toHaveLength(2);
  expect(keys[0]).toMatch(KEY);
  expect(keys[1], 'Send again keeps the key').toBe(keys[0]);
  await context.close();
});

test('a recording pins the list to the bottom where it was', async ({
  browser,
  baseURL,
}, testInfo) => {
  test.skip(
    testInfo.project.name !== 'chromium',
    "push-to-talk runs only in Chromium: the fake media stream flags and the granted microphone permission are Chromium's",
  );
  const context = await browser.newContext({ baseURL, permissions: ['microphone'] });
  const page = await context.newPage();
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The user is up: the list stands at its top and the pin is off.
  await page.locator('#messages').evaluate(
    (el) =>
      new Promise((done) => {
        (el as HTMLElement).addEventListener('scroll', () => done(null), { once: true });
        (el as HTMLElement).scrollTop = 0;
      }),
  );
  const mic = page.locator('#mic');
  const box = await mic.boundingBox();
  expect(box, 'the mic button stands').not.toBeNull();
  await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2);
  await page.mouse.down();
  await expect(page.locator('#mic-word')).toHaveText('Recording');
  await page.waitForTimeout(800);
  await page.mouse.up();
  // The release pins the bottom at its moment: the recording's row and the
  // fake's reply stand at the bottom, not where the user left the list.
  await expect(
    page.locator('#messages li', { hasText: 'You wrote 0 characters and 1 file(s)' }),
  ).toBeVisible({ timeout: 20_000 });
  await expect.poll(() => distanceFromBottom(page)).toBeLessThan(30);
  await context.close();
});
