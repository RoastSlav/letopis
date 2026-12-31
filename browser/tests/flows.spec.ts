// The flow checks: every flow is clicked in both browsers and its
// result is checked on the page, not only the flash. The edit flow:
// preview, save, the change on the item page and in the log, the status
// buttons, and the edit conflict: the clock ticks (`/__tick`, or it is frozen)
// and a second tab moves the item, so the first tab's save answers the
// conflict and loses no text. The inbox: accept, reject, not now, the
// question's answer and the menu's count going down. The undo from
// the log: one change, the whole run, the old values back and the second undo
// refused in words.
import { test, expect, login, code } from '../fixtures';
import type { BrowserContext, Page } from '@playwright/test';

/**
 * Open the item titled `title` from the items list by its search: the search
 * field, Enter, the first row's link. The page it leaves must be clean — a
 * dirty edit form's leave guard cancels a plain navigation.
 */
async function openItem(page: Page, title: string): Promise<void> {
  await page.goto('/items');
  await page.fill('input[name=q]', title);
  await page.press('input[name=q]', 'Enter');
  // The search answered: the results page carries `q=` before its rows are
  // clicked.
  await page.waitForURL(/[?&]q=/);
  await page.locator('a[href^="/items/"]').first().click();
}

/**
 * The item's title in a fresh tab — the verification that never leaves a
 * dirty form: the new page shares the session, loads clean and reads the
 * stored value.
 */
async function titleInFreshTab(
  context: BrowserContext,
  title: string,
): Promise<string | null> {
  const verify = await context.newPage();
  try {
    await openItem(verify, title);
    return await verify.locator('h1').innerText();
  } finally {
    await verify.close();
  }
}

test('the edit flow: preview, save, the log and the status buttons', async ({ page, context }) => {
  test.setTimeout(120_000);
  await login(page);
  await openItem(page, 'Renew the passport');
  await expect(page.locator('h1')).toHaveText('Renew the passport');
  // Preview: the typed text renders as Markdown below the form and nothing
  // is written — the stored title stands in a fresh tab.
  await page.locator('a[href$="/edit"]').first().click();
  await page.locator('input[name=title]').fill('Renew the passport in spring');
  await page.locator('#edit-body').fill('with **the new photos**');
  await page.locator('button[name=do][value=preview]').click();
  await expect(page.locator('section.preview .md strong')).toHaveText('the new photos');
  expect(await titleInFreshTab(context, 'Renew the passport')).toBe('Renew the passport');
  // Save: the item page carries the new title, the "Saved." flash and the
  // undo; the change stands in the log too — the history's "See the change"
  // reaches the run, which holds the change and its undo.
  await page.locator('button[name=do][value=save]').click();
  await expect(page.locator('h1')).toHaveText('Renew the passport in spring');
  await expect(page.locator('.msg-ok')).toContainText('Saved.');
  await expect(page.locator('form[action^="/log/change/"] button')).toHaveCount(1);
  // The typed body stands on the item page too, rendered as Markdown.
  await expect(page.locator('main .md strong')).toHaveText('the new photos');
  await page.locator('a:has-text("See the change")').first().click();
  await expect(page.locator('h1')).toContainText('Renew the passport in spring');
  await expect(page.locator('.run-what-line')).toContainText('Renew the passport in spring');
  await expect(page.locator('button:has-text("Undo")').first()).toBeVisible();
  // Back on the item page the status buttons stand: "Mark done" presses the
  // task to done and the page says so.
  await page.locator('a[href^="/items/"]').first().click();
  await expect(page.locator('h1')).toHaveText('Renew the passport in spring');
  await page.locator('button:has-text("Mark done")').click();
  await expect(page.locator('.msg-ok')).toContainText('Marked done.');
  await expect(page.locator('.tag')).toHaveText('Done');
});

test('the edit conflict: the second tab moves the item and the first tab keeps its text', async ({
  page,
  context,
}) => {
  test.setTimeout(120_000);
  await login(page);
  await openItem(page, 'Second run note');
  await page.locator('a[href$="/edit"]').first().click();
  await page.locator('input[name=title]').fill('Conflict note A');
  await page.locator('#edit-body').fill('conflict body A');
  // The clock ticks, so the second tab's save lands on a newer base.
  await code();
  const other = await context.newPage();
  try {
    await openItem(other, 'Second run note');
    await other.locator('a[href$="/edit"]').first().click();
    await other.locator('input[name=title]').fill('Conflict note B');
    await other.locator('button[name=do][value=save]').click();
    await expect(other.locator('.msg-ok')).toContainText('Saved.');
  } finally {
    await other.close();
  }
  // The first tab's save answers the conflict: the comparison, the conscious
  // overwrite button, and its typed text kept.
  await page.locator('button[name=do][value=save]').click();
  await expect(page.locator('.msg-error')).toContainText(
    'This item changed after you opened it. Nothing was written.',
  );
  await expect(page.locator('main')).toContainText('Changes since you opened');
  await expect(page.locator('button:has-text("Save mine anyway")')).toBeVisible();
  await expect(page.locator('input[name=title]')).toHaveValue('Conflict note A');
  await expect(page.locator('#edit-body')).toHaveValue('conflict body A');
  // Nothing was written over the second tab's save.
  expect(await titleInFreshTab(context, 'Conflict note B')).toBe('Conflict note B');
});

/**
 * The hostile Markdown stands inert in `scope`: no script, no image, no
 * iframe, no `javascript:` or `data:` link and no inline event attribute —
 * every hostile piece of the seed's body is escaped text, never markup.
 */
async function expectInert(page: Page, scope: string): Promise<void> {
  await expect(page.locator(`${scope} script`)).toHaveCount(0);
  await expect(page.locator(`${scope} img`)).toHaveCount(0);
  await expect(page.locator(`${scope} iframe`)).toHaveCount(0);
  await expect(
    page.locator(
      `${scope} a[href^="javascript:"], ${scope} a[href^="data:"], ${scope} a[href*="onerror"]`,
    ),
  ).toHaveCount(0);
  const handlers = await page.$$eval(`${scope}, ${scope} *`, (els) =>
    els
      .filter((el) => [...el.attributes].some((attr) => attr.name.toLowerCase().startsWith('on')))
      .length,
  );
  expect(handlers, `${scope} carries no event attribute`).toBe(0);
}

/**
 * The page's raw HTML matches none of the seed's hostile marks: no raw
 * script, no raw broken image, no hostile link scheme in any `href`.
 */
const HOSTILE_MARKS = ['<script>alert', '<img src=x', 'href="javascript:', 'href="data:'];

async function expectNoHostileMarkup(page: Page): Promise<void> {
  const html = (await page.content()).toLowerCase();
  for (const mark of HOSTILE_MARKS) {
    expect(html, `the page holds no "${mark}"`).not.toContain(mark);
  }
}

/**
 * The seed's Markdown stands rendered in `scope`: the heading, the bold and
 * italic words, the market link, the code spans, the lists, the quote and the
 * fenced block's literal text — and the seed's hostile pieces stand as
 * literal text, script and broken image included.
 */
async function expectRendered(page: Page, scope: string): Promise<void> {
  await expect(page.locator(`${scope} h4`)).toHaveText('Shopping');
  await expect(page.locator(`${scope} strong`).first()).toHaveText('oat milk');
  await expect(page.locator(`${scope} em`)).toHaveText('bread');
  await expect(page.locator(`${scope} a[href="https://example.org/market"]`)).toHaveText('market');
  await expect(page.locator(`${scope} code`).first()).toHaveText('code');
  await expect(page.locator(`${scope} ol li`).first()).toHaveText('first');
  await expect(page.locator(`${scope} blockquote`)).toContainText('a quote line');
  await expect(page.locator(`${scope} pre code`)).toContainText('let x = <tag>;');
  await expect(page.locator(scope)).toContainText('Hostile:');
  await expect(page.locator(scope)).toContainText('<script>alert(1)</script>');
  await expect(page.locator(scope)).toContainText('<img src=x onerror=alert(4)>');
}

test('the hostile Markdown renders inert in the preview and after a save', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page);
  await openItem(page, 'oat milk');
  // On the item page the seed's body stands rendered and inert.
  await expectRendered(page, 'main .md');
  await expectInert(page, 'main');
  await expectNoHostileMarkup(page);
  // In the preview the same body renders the same way, below the form.
  await page.locator('a[href$="/edit"]').first().click();
  await page.locator('button[name=do][value=preview]').click();
  await expectRendered(page, 'section.preview .md');
  await expectInert(page, 'section.preview');
  await expectNoHostileMarkup(page);
  // After a save the body stands the same way: append a word, save it, and
  // the item page renders the addition and keeps the seed's words inert.
  const body = await page.locator('#edit-body').inputValue();
  await page.locator('#edit-body').fill(`${body}\n\nsaved **and inert**`);
  await page.locator('button[name=do][value=save]').click();
  await expect(page.locator('h1')).toContainText('Buy oat milk');
  await expect(page.locator('.msg-ok')).toContainText('Saved.');
  await expectRendered(page, 'main .md');
  await expect(page.locator('main .md strong').nth(1)).toHaveText('and inert');
  await expectInert(page, 'main');
  await expectNoHostileMarkup(page);
});

/** The inbox card whose heading holds `title`. */
function card(page: Page, title: string) {
  return page.locator('.inbox-card').filter({ has: page.locator('h3', { hasText: title }) });
}

/** The menu's Inbox badge stands at `count` — the exact text, never a prefix. */
async function expectCount(page: Page, count: string): Promise<void> {
  await expect(page.locator('.nav-count')).toHaveText(`${count}waiting`);
}

test('the inbox: accept, reject, not now, the question, and the count goes down', async ({
  page,
  context,
}) => {
  test.setTimeout(120_000);
  await login(page);
  await page.goto('/inbox');
  // Four proposals and one question wait: the menu's count stands at five.
  await expectCount(page, '5');
  // Reject: the card leaves the list, the count drops, the note says nothing
  // was changed.
  await card(page, 'Reject the spare idea')
    .getByRole('button', { name: 'Reject', exact: true })
    .click();
  await expect(page.locator('.msg-note')).toContainText('Rejected. Nothing was changed.');
  await expectCount(page, '4');
  await expect(card(page, 'Reject the spare idea')).toHaveCount(0);
  // Not now: the card leaves, the count drops, the note says asked again.
  await card(page, 'Defer the spare idea')
    .getByRole('button', { name: 'Not now', exact: true })
    .click();
  await expect(page.locator('.msg-note')).toContainText('Not now. You will be asked again.');
  await expectCount(page, '3');
  await expect(card(page, 'Defer the spare idea')).toHaveCount(0);
  // Accept: the change is made — the passport task stands renamed, in a fresh
  // tab, with its markup escaped as text.
  await card(page, 'Rename the passport task')
    .getByRole('button', { name: 'Accept', exact: true })
    .click();
  await expect(page.locator('.msg-ok')).toContainText('Accepted. The change is made.');
  await expectCount(page, '2');
  expect(await titleInFreshTab(context, 'Renew the passport')).toContain('<i>soon</i>');
  // Answer the question: the Done press closes the card and the count drops
  // to the one that still waits — the hidden sensitive proposal. The card's
  // own link to its item is read before the press: the search excludes
  // finished items, so the done task stands beyond it.
  const askHref = await card(page, 'Renew the passport').locator('h3 a').getAttribute('href');
  expect(askHref, 'the question card links its item').not.toBeNull();
  await card(page, 'Renew the passport')
    .getByRole('button', { name: 'Done', exact: true })
    .click();
  await expect(page.locator('.msg-ok')).toContainText('Marked as done.');
  await expectCount(page, '1');
  await expect(card(page, 'Renew the passport')).toHaveCount(0);
  await expect(page.locator('main')).toContainText('A sensitive proposal');
  // The question's item stands done on its own page.
  await page.goto(askHref ?? '/items');
  await expect(page.locator('.tag')).toHaveText('Done');
});

test('the undo from the log: one change, the whole run, and the second undo refused', async ({
  page,
  context,
}) => {
  test.setTimeout(120_000);
  await login(page);
  await openItem(page, 'the second title');
  await expect(page.locator('h1')).toHaveText('the second title');
  // The run behind the change: the history's newest "See the change" row.
  await page.locator('a:has-text("See the change")').first().click();
  const runUrl = page.url();
  await expect(page.locator('.run-what-line')).toHaveCount(3);
  await expect(page.locator('.run-undo button')).toHaveText('Undo all 3 changes');
  // A second tab stands on the same run page before any undo — its buttons
  // stay as they were rendered.
  const other = await context.newPage();
  await other.goto(runUrl);
  // One change: the first row's Undo takes the title back; the item page
  // shows the old value while the other two fields stand new.
  await page.locator('.row-undo').first().locator('button').click();
  await expect(page.locator('.msg-ok')).toContainText('1 change undone.');
  await page.locator('.run-what-line a[href^="/items/"]').first().click();
  await expect(page.locator('h1')).toHaveText('Pay the electricity bill');
  await expect(page.locator('main .md')).toContainText('the second body');
  // The third field stands new until the whole run goes back.
  await expect(page.locator('main')).toContainText('the seed waits');
  // The second undo is refused in words: the stale tab presses the same row.
  await other.locator('.row-undo').first().locator('button').click();
  await expect(other.locator('.msg-note')).toContainText('That was already undone.');
  // The whole run: the remaining two changes go back at once, and the item
  // page shows every old value again.
  await page.goto(runUrl);
  await expect(page.locator('.run-undo button')).toHaveText('Undo all 2 changes');
  await page.locator('.run-undo button').click();
  await expect(page.locator('.msg-ok')).toContainText('2 changes undone.');
  await page.locator('.run-what-line a[href^="/items/"]').first().click();
  await expect(page.locator('h1')).toHaveText('Pay the electricity bill');
  await expect(page.locator('main')).not.toContainText('the second body');
  await expect(page.locator('main .md')).toHaveCount(0);
  await expect(page.locator('main')).not.toContainText('the seed waits');
  await other.close();
});
