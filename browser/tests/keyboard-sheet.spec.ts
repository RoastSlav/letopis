// The disclosures by keyboard alone: the phone's More sheet
// opens from its button with Enter, the Tab walk reaches the sheet's own links,
// Escape closes it and returns the focus to the button; the page's `<details>`
// parts open and close from their summary the same way; the collector's value
// field follows its select — the one script-driven disclosure beside the sheet.
import { test, expect, login } from '../fixtures';
import type { Locator, Page } from '@playwright/test';

// The phone's view: the More button and the sheet are the phone's.
test.use({ viewport: { width: 390, height: 844 } });

/** Tab to the target, bounded: until it is the active element or the walk fails. */
async function tabTo(page: Page, target: Locator): Promise<void> {
  for (let i = 0; i < 300; i++) {
    if (await target.evaluate((el) => el === document.activeElement)) return;
    await page.keyboard.press('Tab');
  }
  throw new Error('tabTo: the target never took the focus by Tab alone');
}

/** Whether the More sheet stands open (the browser's own popover state). */
function sheetOpen(page: import('@playwright/test').Page): Promise<boolean> {
  return page
    .locator('#more-sheet')
    .evaluate((el) => el.matches(':popover-open'));
}

test('the More sheet opens and closes by keyboard and Escape returns the focus', async ({
  page,
}) => {
  await login(page);
  await page.goto('/');
  const more = page.locator('button.nav-more');
  await more.focus();
  await page.keyboard.press('Enter');
  await expect.poll(() => sheetOpen(page), 'the sheet stands open').toBe(true);
  // The Tab walk reaches the sheet's own links.
  await page.keyboard.press('Tab');
  expect(
    await page.evaluate(() =>
      document.getElementById('more-sheet')?.contains(document.activeElement) === true,
    ),
    'the focus stands inside the sheet',
  ).toBe(true);
  // Escape closes it and returns the focus to the button that opened it.
  await page.keyboard.press('Escape');
  await expect.poll(() => sheetOpen(page), 'the sheet stands closed').toBe(false);
  expect(
    await page.evaluate(() => document.activeElement === document.querySelector('button.nav-more')),
    'the focus returns to the More button',
  ).toBe(true);
  // The button opens it again with Enter — the walk never lost it.
  await page.keyboard.press('Enter');
  await expect.poll(() => sheetOpen(page), 'the sheet stands open again').toBe(true);
  await page.keyboard.press('Escape');
  await expect.poll(() => sheetOpen(page), 'the sheet stands closed again').toBe(false);
});

test('a details part opens and closes by keyboard from its summary', async ({ page }) => {
  await login(page);
  await page.goto('/settings/budget');
  const details = page.locator('details.system').first();
  await expect(details).toHaveJSProperty('open', false);
  await details.locator('summary').focus();
  await page.keyboard.press('Enter');
  await expect(details).toHaveJSProperty('open', true);
  await page.keyboard.press('Enter');
  await expect(details).toHaveJSProperty('open', false);
  // The summary keeps the focus, so the walk continues from it.
  expect(
    await page.evaluate(() =>
      document.querySelector('details.system summary') === document.activeElement,
    ),
    'the focus stays on the summary',
  ).toBe(true);
});

test('the collector value field follows its select by keyboard alone', async ({ page }) => {
  await login(page);
  await page.goto('/collector');
  // The value fields stand in the closed "Not set here" drawer: the walk opens
  // it by keyboard first — Enter on its summary.
  await tabTo(page, page.locator('details.system summary').first());
  await page.keyboard.press('Enter');
  const field = page
    .locator('[data-field]')
    .filter({ has: page.locator('[data-value]') })
    .first();
  const select = field.locator('select');
  // The wrapper is the `div`; the control inside carries `data-value` too.
  const value = field.locator('div.collector-value');
  // The select is reached by Tab, and the arrows carry it to "Set here".
  await tabTo(page, select);
  for (let i = 0; i < 3 && (await select.inputValue()) !== 'set'; i++) {
    await page.keyboard.press('ArrowDown');
  }
  expect(await select.inputValue(), 'the select says "Set here"').toBe('set');
  // The field appears, and the Tab walk reaches the value control inside it.
  await expect(value).toBeVisible();
  await page.keyboard.press('Tab');
  expect(
    await page.evaluate(() => document.activeElement?.closest('[data-value]') !== null),
    'the Tab lands on the value control',
  ).toBe(true);
  // Back to the computer's own file: Shift+Tab walks the focus back to the
  // select — the keyboard's own backward step — the arrow carries it back,
  // and the field hides.
  await page.keyboard.press('Shift+Tab');
  expect(
    await select.evaluate((el) => el === document.activeElement),
    'Shift+Tab carries the focus back to the select',
  ).toBe(true);
  for (let i = 0; i < 3 && (await select.inputValue()) !== 'local'; i++) {
    await page.keyboard.press('ArrowUp');
  }
  expect(await select.inputValue(), "the select says the computer's own file").toBe('local');
  await expect(value).toBeHidden();
});
