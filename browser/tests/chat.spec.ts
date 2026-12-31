// The chat's flows in the browser: a sent message and its reply, the
// proposal buttons' one press, the attached file and image rows, the too large
// refusal, and the failed send that keeps its text. Every test gets one fresh
// server (the example's fake chat answers the message) and the seeded
// conversation stands behind it.
import { code, test, expect, login } from '../fixtures';
import { waitMessages } from '../checks';
import type { Page } from '@playwright/test';

/** The shape of a message key: the UUID every send carries. */
const KEY = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/;

/** A tiny stand-in picture: the upload route reads the part's mime, not the bytes. */
const TINY_PNG = Buffer.from('89504e470d0a1a0a0000000d49484452', 'hex');

/** Scroll the message list to the top and wait for its scroll event to land,
 * so the page's scroll listener has run before the next step. */
async function scrollToTop(page: Page): Promise<void> {
  await page.locator('#messages').evaluate(
    (el) =>
      new Promise((done) => {
        (el as HTMLElement).addEventListener('scroll', () => done(null), { once: true });
        (el as HTMLElement).scrollTop = 0;
      }),
  );
}

/** Scroll the message list to the bottom by hand and wait for its scroll
 * event to land, so the page's scroll listener has run before the next step. */
async function scrollToBottom(page: Page): Promise<void> {
  await page.locator('#messages').evaluate(
    (el) =>
      new Promise((done) => {
        (el as HTMLElement).addEventListener('scroll', () => done(null), { once: true });
        (el as HTMLElement).scrollTop = (el as HTMLElement).scrollHeight;
      }),
  );
}

/** The list's distance from its bottom, the page's own "at the bottom" measure. */
function distanceFromBottom(page: Page) {
  return page.locator('#messages').evaluate(
    (el) => (el as HTMLElement).scrollHeight - (el as HTMLElement).scrollTop - el.clientHeight,
  );
}

test('a sent message appears, the reply arrives without a reload and the box empties', async ({
  page,
}) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The marker the page would lose to a reload.
  await page.evaluate(() => {
    (window as unknown as Record<string, boolean>).__alive = true;
  });
  await page.fill('#text', 'buy milk');
  await page.press('#text', 'Enter');
  // The user's row stands at once and the box is empty.
  await expect(page.locator('#messages li', { hasText: 'buy milk' })).toBeVisible();
  await expect(page.locator('#text')).toHaveValue('');
  // The fake's reply arrives through the poll — the marker still stands.
  await expect(
    page.locator('#messages li', { hasText: 'You wrote 8 characters' }),
  ).toBeVisible({ timeout: 20_000 });
  expect(
    await page.evaluate(() => (window as unknown as Record<string, boolean>).__alive),
  ).toBe(true);
});

test('an empty message sends nothing', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  let sends = 0;
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/chat/send') {
      sends += 1;
    }
  });
  // Enter and the Send button with an empty box: no request, no row, no word.
  await page.press('#text', 'Enter');
  await page.click('#send');
  // A real message goes after them: only it posts, and its row and the fake's
  // reply stand — the wait is the send itself, never a sleep.
  await page.fill('#text', 'real');
  await page.press('#text', 'Enter');
  await expect(page.locator('#messages li', { hasText: 'You wrote 4 characters' })).toBeVisible({
    timeout: 15_000,
  });
  expect(sends, 'only the real message posted').toBe(1);
  await expect(page.locator('#form-error')).toBeHidden();
});

test('Enter sends and Shift+Enter breaks the line', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  await page.fill('#text', 'first');
  await page.press('#text', 'Shift+Enter');
  await expect(page.locator('#text')).toHaveValue('first\n');
  await page.keyboard.type('zebra');
  await expect(page.locator('#text')).toHaveValue('first\nzebra');
  // The row holds both lines and the fake counts all eleven characters.
  await page.press('#text', 'Enter');
  await expect(page.locator('#messages li', { hasText: 'zebra' })).toBeVisible();
  await expect(page.locator('#messages li', { hasText: 'You wrote 11 characters' })).toBeVisible({
    timeout: 20_000,
  });
  await expect(page.locator('#text')).toHaveValue('');
});

test('a proposal button answers once: a double click sends one press', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  let presses = 0;
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/chat/press') {
      presses += 1;
    }
  });
  // The seeded card carries the proposal's buttons; its row keeps its id after
  // the press edits it.
  const card = page.locator('#messages li', { hasText: 'Rename the passport task?' });
  await expect(card).toBeVisible();
  const rowId = await card.getAttribute('data-id');
  await card.locator('button', { hasText: 'Accept' }).dblclick();
  const row = page.locator(`#messages li[data-id="${rowId}"]`);
  // The answer stands and the buttons are spent.
  await expect(row).toContainText('Done: accepted', { timeout: 15_000 });
  await expect(row.locator('.chat-button')).toHaveCount(0);
  expect(presses, 'the double click posted one press').toBe(1);
});

test('a keyboard double press on a proposal button posts one press', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  let presses = 0;
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/chat/press') {
      presses += 1;
    }
  });
  const card = page.locator('#messages li', { hasText: 'Rename the passport task?' });
  await expect(card).toBeVisible();
  const rowId = await card.getAttribute('data-id');
  // The keyboard reaches the button through no CSS: the JS guard alone must
  // hold the second Enter back.
  await card.locator('button', { hasText: 'Accept' }).focus();
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  const row = page.locator(`#messages li[data-id="${rowId}"]`);
  await expect(row).toContainText('Done: accepted', { timeout: 15_000 });
  expect(presses, 'the two Enters posted one press').toBe(1);
});

test('an attached image shows its row as (image)', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The Attach button opens the chooser: the file goes through it, never by
  // hand into the hidden input.
  const chooser = page.waitForEvent('filechooser', { timeout: 5_000 });
  await page.click('#attach');
  await (await chooser).setFiles({ name: 'cat.png', mimeType: 'image/png', buffer: TINY_PNG });
  await expect(page.locator('#chosen')).toContainText('cat.png');
  await page.click('#send');
  // The user's row holds the image's line, and the fake counts the file.
  await expect(page.locator('#messages li', { hasText: '(image)' })).toBeVisible();
  await expect(
    page.locator('#messages li', { hasText: 'You wrote 0 characters and 1 file(s)' }),
  ).toBeVisible({ timeout: 20_000 });
});

test('an attached file shows its row as (file: name)', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  await page.setInputFiles('#file', {
    name: 'note.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('hello'),
  });
  await expect(page.locator('#chosen')).toContainText('note.txt');
  await page.click('#send');
  await expect(page.locator('#messages li', { hasText: '(file: note.txt)' })).toBeVisible();
});

test('the pic reply opens its picture', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  await page.fill('#text', 'pic please');
  await page.press('#text', 'Enter');
  const reply = page.locator('#messages li', { hasText: 'Here is the picture' });
  await expect(reply).toBeVisible({ timeout: 20_000 });
  const image = reply.locator('img.chat-image');
  await expect(image).toBeVisible();
  // The picture opened: the fake's 320×200 PNG stands.
  await expect
    .poll(async () => image.evaluate((el) => (el as HTMLImageElement).naturalWidth))
    .toBe(320);
});

test('a too large file shows the refusal', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  let uploads = 0;
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/chat/upload') {
      uploads += 1;
    }
  });
  await page.setInputFiles('#file', {
    name: 'big.bin',
    mimeType: 'application/octet-stream',
    buffer: Buffer.alloc(12 * 1024 * 1024 + 1, 1),
  });
  await expect(page.locator('#chosen')).toContainText('big.bin');
  await page.click('#send');
  await expect(page.locator('#form-error')).toContainText('That file is over 12 MiB.');
  expect(uploads, 'the refusal stands before any upload').toBe(0);
  await expect(page.locator('#chosen')).toContainText('big.bin');
});

test('a failed send keeps the text and says so; the next send works', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The send request blocked in the test: the fetch never reaches the server.
  await page.route('**/chat/send', (route) => route.abort());
  await page.fill('#text', 'keep me');
  await page.press('#text', 'Enter');
  await expect(page.locator('#form-error')).toContainText(
    'Could not reach Letopis. Your message is still here.',
  );
  await expect(page.locator('#text')).toHaveValue('keep me');
  // The server back: the next send files the same words.
  await page.unroute('**/chat/send');
  await page.press('#text', 'Enter');
  await expect(page.locator('#messages li', { hasText: 'keep me' })).toBeVisible({
    timeout: 15_000,
  });
  await expect(page.locator('#text')).toHaveValue('');
  // The success takes the failure's line down.
  await expect(page.locator('#form-error')).toBeHidden();
});

test('the proposal buttons keep their labels as words and carry their ids', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  const card = page.locator('#messages li', { hasText: 'Rename the passport task?' });
  await expect(card).toBeVisible();
  const buttons = card.locator('.chat-button');
  await expect(buttons).toHaveCount(2);
  // The seeded second label carries markup: it stands as words, never as
  // markup — the text is the label itself and no element sits inside it.
  await expect(buttons.nth(1)).toHaveText('Reject <b>x</b>');
  expect(await buttons.nth(1).locator('b').count()).toBe(0);
  // Every button carries its id as `data-id`: the id the press sends back.
  for (let index = 0; index < 2; index += 1) {
    expect(
      await buttons.nth(index).getAttribute('data-id'),
      `button ${index} carries its id`,
    ).not.toBeNull();
  }
});

test('the list keeps its place while the owner is up and a send ends at the bottom', async ({
  page,
}) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The user is up before the send: the send still ends at the bottom, pinned
  // at its moment, not when the row arrives.
  await scrollToTop(page);
  await page.fill('#text', 'slow reply please');
  await page.press('#text', 'Enter');
  await expect(page.locator('#messages li', { hasText: 'slow reply please' })).toBeVisible();
  await expect.poll(() => distanceFromBottom(page)).toBeLessThan(30);
  // The user is up again before the fake's slow reply arrives: the reply does
  // not move the list, and the "New messages" button stands instead of a jump.
  await scrollToTop(page);
  await expect(
    page.locator('#messages li', { hasText: 'You wrote 17 characters' }),
  ).toBeVisible({ timeout: 15_000 });
  expect(await page.locator('#messages').evaluate((el) => (el as HTMLElement).scrollTop)).toBe(0);
  await expect(page.locator('#new-messages')).toBeVisible();
  await page.click('#new-messages');
  await expect(page.locator('#new-messages')).toBeHidden();
  await expect.poll(() => distanceFromBottom(page)).toBeLessThan(30);
});

test('the list stays at the bottom when the window changes', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The list is at the bottom; a smaller window shrinks it and the page keeps
  // the bottom where it was.
  await page.setViewportSize({ width: 1280, height: 500 });
  await expect.poll(() => distanceFromBottom(page)).toBeLessThan(30);
});

test('a loaded picture keeps the list at the bottom', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  await page.fill('#text', 'pic please');
  await page.press('#text', 'Enter');
  const reply = page.locator('#messages li', { hasText: 'Here is the picture' });
  await expect(reply).toBeVisible({ timeout: 20_000 });
  const image = reply.locator('img.chat-image');
  await expect
    .poll(async () => image.evaluate((el) => (el as HTMLImageElement).naturalWidth))
    .toBe(320);
  // The picture loaded and grew the list: the bottom stands where it was.
  await expect.poll(() => distanceFromBottom(page)).toBeLessThan(30);
});

test('the box growing keeps the list at the bottom', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // Ten lines grow the box to its eight-line cap: the form's size change keeps
  // the bottom where it was.
  await page.fill('#text', Array.from({ length: 10 }, (_, n) => `line ${n}`).join('\n'));
  await expect.poll(() => distanceFromBottom(page)).toBeLessThan(30);
});

test('what was typed during a send stays', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The send is held on a promise the test releases after typing: only what
  // went clears, the words typed after it stay.
  let release: () => void = () => {};
  const held = new Promise<void>((done) => {
    release = done;
  });
  await page.route('**/chat/send', async (route) => {
    await held;
    await route.continue();
  });
  await page.fill('#text', 'zebra');
  await page.press('#text', 'Enter');
  // The send runs: Send carries aria-disabled while it is in flight.
  await expect(page.locator('#send')).toHaveAttribute('aria-disabled', 'true');
  await page.type('#text', ' zebra2');
  release();
  await expect(page.locator('#send')).not.toHaveAttribute('aria-disabled', 'true');
  // The send landed: the box keeps what was typed after the words that went.
  await expect(page.locator('#text')).toHaveValue('zebra zebra2');
  await expect(page.locator('#messages li', { hasText: 'zebra' })).toBeVisible();
  await page.unroute('**/chat/send');
});

test('a file chosen during an upload stays', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The upload is held on a promise the test releases after the second file is
  // chosen: the chosen file clears only if it is still the one that went.
  let release: () => void = () => {};
  const held = new Promise<void>((done) => {
    release = done;
  });
  await page.route('**/chat/upload', async (route) => {
    await held;
    await route.continue();
  });
  await page.setInputFiles('#file', {
    name: 'a.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('a'),
  });
  await expect(page.locator('#chosen')).toContainText('a.txt');
  await page.click('#send');
  await expect(page.locator('#send')).toHaveAttribute('aria-disabled', 'true');
  await page.setInputFiles('#file', {
    name: 'b.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('b'),
  });
  await expect(page.locator('#chosen')).toContainText('b.txt');
  release();
  await expect(page.locator('#send')).not.toHaveAttribute('aria-disabled', 'true');
  // The upload landed: the second file stands, the one that went is gone.
  await expect(page.locator('#chosen')).toContainText('b.txt');
  await expect(page.locator('#chosen')).not.toContainText('a.txt');
  await page.unroute('**/chat/upload');
});

test("an IME's Enter does not send", async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  let sends = 0;
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/chat/send') {
      sends += 1;
    }
  });
  await page.fill('#text', 'ime');
  // Both forms the guard checks: a keydown the browser marks as composing, and
  // one whose keyCode is 229 — the Enter confirms the composition, it does not
  // send.
  await page.dispatchEvent('#text', 'keydown', { key: 'Enter', isComposing: true });
  await page.evaluate(() => {
    const box = document.getElementById('text') as HTMLTextAreaElement;
    const event = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
    Object.defineProperty(event, 'keyCode', { value: 229 });
    box.dispatchEvent(event);
  });
  await expect(page.locator('#text')).toHaveValue('ime');
  await expect(page.locator('#messages li', { hasText: 'ime' })).toHaveCount(0);
  expect(sends).toBe(0);
  // A real send goes: the reply stands and exactly one send posted.
  await page.fill('#text', 'real');
  await page.press('#text', 'Enter');
  await expect(
    page.locator('#messages li', { hasText: 'You wrote 4 characters' }),
  ).toBeVisible({ timeout: 20_000 });
  expect(sends).toBe(1);
});

test('the day lines stand once per day change, out of the announcement', async ({ page }) => {
  // The seed's rows are dated 6-8 December 2026 and the page's "now" is the
  // real clock: fix it to the seed's day, or from 2027 on the year lands on
  // the lines and this test breaks.
  await page.clock.setFixedTime(new Date('2026-12-08T12:00:00Z'));
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The seed's conversation spans three days — the 6th, the 7th and the 8th.
  // One line per change, never two: a same-day line is removed, a second line
  // standing before another is gone.
  const lines = page.locator('#messages li.chat-day');
  await expect(lines).toHaveCount(3);
  await expect(lines.nth(0)).toHaveText('Sun 6 Dec');
  await expect(lines.nth(1)).toHaveText('Yesterday');
  await expect(lines.nth(2)).toHaveText('Today');
  // Every day line is created out of the live region: the changed day at
  // midnight is never read out, and the line stays in the tree.
  for (let index = 0; index < 3; index += 1) {
    await expect(lines.nth(index)).toHaveAttribute('aria-live', 'off');
  }
  // A day later, a new row walks the days: the "Today" line is corrected to
  // "Yesterday", and the group keeps its one line.
  await page.clock.setFixedTime(new Date('2026-12-09T12:00:00Z'));
  await page.fill('#text', 'today gone');
  await page.press('#text', 'Enter');
  await expect(page.locator('#messages li', { hasText: 'today gone' })).toBeVisible();
  await expect(lines).toHaveCount(3);
  await expect(lines.nth(2)).toHaveText('Yesterday');
});

test('two owner messages within five minutes stand as one run, and one after does not', async ({
  page,
}) => {
  await login(page);
  // The held polls stand before the page loads: the first poll is wait=0 and
  // goes through, every later one waits for the release — the fake's replies
  // stay out of the list, the user's rows stand side by side and the runs
  // turn on the gap between them alone.
  let release: () => void = () => {};
  const held = new Promise<void>((done) => {
    release = done;
  });
  await page.route(/\/chat\/messages\?.*wait=20/, async (route) => {
    await held;
    await route.continue();
  });
  await page.goto('/chat');
  await waitMessages(page);
  // The first send stands after the card row — a different side, no run.
  await page.fill('#text', 'run one');
  await page.press('#text', 'Enter');
  const first = page.locator('#messages li', { hasText: 'run one' });
  await expect(first).toBeVisible();
  await expect(page.locator('#send')).not.toHaveAttribute('aria-disabled', 'true');
  // Four and a half minutes on the clock: the next send is still within five
  // minutes of this one — the same side, so it stands as a run and its
  // sender's name hides.
  for (let tick = 0; tick < 9; tick += 1) {
    await code();
  }
  await page.fill('#text', 'run two');
  await page.press('#text', 'Enter');
  const second = page.locator('#messages li', { hasText: 'run two' });
  await expect(second).toBeVisible();
  await expect(page.locator('#send')).not.toHaveAttribute('aria-disabled', 'true');
  await expect(second).toHaveClass(/chat-run/);
  await expect(second.locator('.chat-sender')).toHaveClass(/visually-hidden/);
  // The clock moves past five minutes: the next send is its own run — the
  // gap alone keeps it out — and its name stands.
  for (let tick = 0; tick < 11; tick += 1) {
    await code();
  }
  await page.fill('#text', 'run three');
  await page.press('#text', 'Enter');
  const third = page.locator('#messages li', { hasText: 'run three' });
  await expect(third).toBeVisible();
  await expect(page.locator('#send')).not.toHaveAttribute('aria-disabled', 'true');
  await expect(third).not.toHaveClass(/chat-run/);
  await expect(third.locator('.chat-sender')).not.toHaveClass(/visually-hidden/);
  // The release lets the held polls through: the replies go in between the
  // owner's rows and the walk runs over them again — the second row stands
  // apart from the first now, its name back.
  release();
  await expect(second, 'the inserted reply ends the run').not.toHaveClass(/chat-run/, {
    timeout: 15_000,
  });
  await expect(second.locator('.chat-sender')).not.toHaveClass(/visually-hidden/, {
    timeout: 15_000,
  });
  await page.unroute(/\/chat\/messages\?.*wait=20/);
});

test("the answer's lines draw their icons and keep the estimate's words", async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The seeded answer's lines: the stored sentence, the estimate's wave and
  // the idea's bulb — drawn icons from chat-icons.js, never an emoji or a
  // tilde, and the estimate's words stay as text after it.
  const answer = page.locator('#messages li', { hasText: 'about two weeks' });
  await expect(answer.locator('svg')).toHaveCount(2);
  await expect(answer).toContainText('The passport expires in March.');
  await expect(answer).toContainText('about two weeks (guess)');
  await expect(answer).toContainText('book the photo first');
  const text = await answer.innerText();
  expect(text, 'the idea is drawn, not an emoji').not.toContain('💡');
  expect(text, 'the estimate is drawn, not a tilde').not.toContain('~');
  // The first button under the card message is the component's primary-soft.
  const card = page.locator('#messages li', { hasText: 'Rename the passport task?' });
  const buttons = card.locator('.chat-button');
  await expect(buttons.nth(0)).toHaveClass(/btn-primary-soft/);
  await expect(buttons.nth(1)).toHaveClass(/btn-secondary/);
});

test('the pressed card button carries aria-busy while its press is in flight', async ({
  page,
}) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The press is held on a promise the test releases: the busy look stands
  // while it is in flight, and the edited row arrives after.
  let release: () => void = () => {};
  const held = new Promise<void>((done) => {
    release = done;
  });
  await page.route('**/chat/press', async (route) => {
    await held;
    await route.continue();
  });
  const card = page.locator('#messages li', { hasText: 'Rename the passport task?' });
  const rowId = await card.getAttribute('data-id');
  const accept = card.locator('button', { hasText: 'Accept' });
  await accept.click();
  await expect(accept).toHaveAttribute('aria-busy', 'true');
  await expect(accept).toHaveAttribute('aria-disabled', 'true');
  release();
  const row = page.locator(`#messages li[data-id="${rowId}"]`);
  await expect(row).toContainText('Done: accepted', { timeout: 15_000 });
  await page.unroute('**/chat/press');
});

test('the box grows to eight lines and no further', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // Ten lines ask the box past its eight-line cap: the box stands at the cap —
  // eight line-heights plus its padding, as the script computes it — and the
  // text scrolls inside it. A box that never grows or that grows past the cap
  // fails the measure.
  await page.fill('#text', Array.from({ length: 10 }, (_, n) => `line ${n}`).join('\n'));
  const sizes = await page.locator('#text').evaluate((el) => {
    const box = el as HTMLTextAreaElement;
    const style = getComputedStyle(box);
    const line = parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.5;
    return {
      cap: line * 8 + parseFloat(style.paddingTop) + parseFloat(style.paddingBottom),
      clientHeight: box.clientHeight,
      scrollHeight: box.scrollHeight,
    };
  });
  expect(
    Math.abs(sizes.clientHeight - sizes.cap),
    'the box stands at the eight-line cap',
  ).toBeLessThanOrEqual(4);
  expect(sizes.scrollHeight, 'the ten lines scroll inside the capped box').toBeGreaterThan(
    sizes.clientHeight,
  );
});

test('Enter breaks the line on a touch device and the Send button sends', async ({
  browser,
  baseURL,
}, testInfo) => {
  test.skip(
    testInfo.project.name !== 'chromium',
    "the touch device stands only in Chromium: the mobile emulation is Chromium's",
  );
  const context = await browser.newContext({ baseURL, isMobile: true, hasTouch: true });
  const page = await context.newPage();
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  let sends = 0;
  page.on('request', (request) => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === '/chat/send') {
      sends += 1;
    }
  });
  // A coarse pointer: Enter breaks the line, it does not send.
  await page.fill('#text', 'touch');
  await page.press('#text', 'Enter');
  await expect(page.locator('#text')).toHaveValue('touch\n');
  expect(sends, 'the Enter broke the line').toBe(0);
  // The Send button sends the same words.
  await page.click('#send');
  await expect(
    page.locator('#messages li', { hasText: 'You wrote 6 characters' }),
  ).toBeVisible({ timeout: 20_000 });
  expect(sends).toBe(1);
  await context.close();
});

test('every send carries its key and a failed send keeps it', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  const keys: string[] = [];
  let first = true;
  await page.route('**/chat/send', async (route) => {
    const body = route.request().postData() ?? '';
    keys.push(body.match(/"key":"([^"]+)"/)?.[1] ?? '');
    if (first) {
      first = false;
      await route.abort();
      return;
    }
    await route.continue();
  });
  // The send is done when Send drops its busy look: the row alone can stand
  // from the poll while the send is still in flight.
  const done = () => expect(page.locator('#send')).not.toHaveAttribute('aria-disabled', 'true');
  // The first send fails: the words stand and the key went with them.
  await page.fill('#text', 'first');
  await page.press('#text', 'Enter');
  await expect(page.locator('#form-error')).toBeVisible();
  await expect(page.locator('#text')).toHaveValue('first');
  await done();
  // The retry files the same words under the same key.
  await page.press('#text', 'Enter');
  await expect(page.locator('#messages li', { hasText: 'first' })).toBeVisible({
    timeout: 15_000,
  });
  await done();
  expect(keys).toHaveLength(2);
  expect(keys[0]).toMatch(KEY);
  expect(keys[1], 'the retry keeps the key').toBe(keys[0]);
  // (a) Changed words take a new key: the made-for pair no longer matches.
  await page.fill('#text', 'third words');
  await page.press('#text', 'Enter');
  await expect(page.locator('#messages li', { hasText: 'third words' })).toBeVisible({
    timeout: 15_000,
  });
  await done();
  expect(keys).toHaveLength(3);
  expect(keys[2], 'changed words take a new key').not.toBe(keys[1]);
  // (b) The same words after the success take a new key too: the drop inside
  //     the stored block left, and a new one is made for the next send.
  await page.fill('#text', 'third words');
  await page.press('#text', 'Enter');
  await done();
  expect(keys).toHaveLength(4);
  expect(keys[3], 'the same words again take a new key').not.toBe(keys[2]);
  // The upload's form carries its key as a field of its own.
  const uploads: string[] = [];
  page.on('request', (request) => {
    if (new URL(request.url()).pathname === '/chat/upload') {
      uploads.push(request.postData() ?? '');
    }
  });
  await page.setInputFiles('#file', {
    name: 'note.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('x'),
  });
  await page.click('#send');
  await expect(page.locator('#messages li', { hasText: '(file: note.txt)' })).toBeVisible({
    timeout: 15_000,
  });
  expect(uploads, 'the upload went').toHaveLength(1);
  const key = uploads[0].match(/name="key"\s*([0-9a-f-]{36})/)?.[1] ?? '';
  expect(key).toMatch(KEY);
  expect(key, 'the file takes its own key').not.toBe(keys[2]);
  await page.unroute('**/chat/send');
});

test('the first batch stands out of the announcement', async ({ page }) => {
  // A mutation observer records the list's aria-live the moment the first row
  // goes in: the batch is painted quiet, and the polite region comes only
  // after it, on the script's zero-delay timer.
  await page.addInitScript(() => {
    const w = window as unknown as { liveAtFirstLi: string | null };
    w.liveAtFirstLi = null;
    const obs = new MutationObserver((mutations) => {
      for (const mutation of mutations) {
        for (const node of mutation.addedNodes) {
          if (node instanceof HTMLLIElement && w.liveAtFirstLi === null) {
            w.liveAtFirstLi = document.getElementById('messages')?.getAttribute('aria-live');
            obs.disconnect();
            return;
          }
        }
      }
    });
    obs.observe(document, { subtree: true, childList: true });
  });
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  const live = await page.evaluate(
    () => (window as unknown as { liveAtFirstLi: string | null }).liveAtFirstLi,
  );
  expect(live, 'the first batch is not announced').toBe('off');
});

test('the list observer keeps the bottom when only the list shrinks', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The list stands at the bottom; shrinking only its own box fires the
  // observer on the list, not the form's: the bottom stays where it was.
  await page.locator('#messages').evaluate((el) => {
    (el as HTMLElement).style.maxHeight = '120px';
  });
  await expect.poll(() => distanceFromBottom(page)).toBeLessThan(30);
});

test('scrolling back to the bottom re-pins and the resize holds it', async ({ page }) => {
  await login(page);
  await page.goto('/chat');
  await waitMessages(page);
  // The user scrolls up: the pin drops. Scrolling back to the bottom by hand
  // re-pins it, and a smaller window keeps the bottom where it was.
  await scrollToTop(page);
  await scrollToBottom(page);
  await page.setViewportSize({ width: 1280, height: 500 });
  await expect.poll(() => distanceFromBottom(page)).toBeLessThan(30);
});
