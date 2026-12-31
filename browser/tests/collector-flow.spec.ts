// The collector flow: a field set here, saved and standing on
// the reloaded page, then put back on the computer's own file and folded away;
// a refused value on a card with nothing set, whose Save stands inside the
// folded part until the refusal opens a field and puts it below, visible, and
// which writes nothing — then one field set on that card. The same flow runs
// again with JavaScript off.
import { test, expect, login } from '../fixtures';
import type { Locator, Page } from '@playwright/test';

/** The laptop card, whose stored keys the seed fills. */
const LAPTOP = '#client-laptop';

/** The card with nothing set here: a live collector with no stored keys. */
const BARE = '#client-a-computer-with-a-really-long-name-40ch';

/** The head's sum of what is set here. */
function state(card: Locator): Locator {
  return card.locator('.card-state');
}

/** The card's own Save button, never the "Remove these settings" one — by text
 * and not by role: a button inside a closed `<details>` stands out of the
 * accessibility tree, and a card with nothing set keeps its Save folded. */
function save(card: Locator): Locator {
  return card.locator('button', { hasText: /^\s*Save\s*$/ });
}

/** The Save button that stands inside a card's folded "Not set here" part. */
function foldedButton(card: Locator): Locator {
  return card.locator('details.system button', { hasText: /^\s*Save\s*$/ });
}

/** The flow itself, on whichever page it is given: with or without JavaScript. */
async function collectorFlow(page: Page): Promise<void> {
  await page.goto('/collector');
  const laptop = page.locator(LAPTOP);
  await expect(state(laptop)).toHaveText(
    "5 of 9 set here, the rest comes from the computer's own file.",
  );
  // Set a field here: the number changes and the save says so. The seed already
  // sets this field, so the save writes a value over it and unsets nothing.
  await laptop.locator('input[name=folders_max_files]').fill('1200');
  await save(laptop).click();
  await expect(page.locator('.msg-ok')).toContainText('Saved the settings for laptop.');
  // The value stands on the reloaded page, and the sum stands with it.
  await page.reload();
  await expect(laptop.locator('input[name=folders_max_files]')).toHaveValue('1200');
  await expect(state(laptop)).toHaveText(
    "5 of 9 set here, the rest comes from the computer's own file.",
  );
  // Back to the computer's own file: the field leaves the open fields and
  // folds into the closed part, and the sum drops by one.
  await laptop.locator('select[name=folders_max_files_mode]').selectOption('local');
  await save(laptop).click();
  await expect(page.locator('.msg-ok')).toContainText('Saved the settings for laptop.');
  await page.reload();
  await expect(state(laptop)).toHaveText(
    "4 of 9 set here, the rest comes from the computer's own file.",
  );
  const folded = laptop.locator('details.system');
  await expect(folded.locator('summary h3')).toHaveText('Not set here (5)');
  await expect(folded).not.toHaveAttribute('open', '');
  await expect(folded.locator('input[name=folders_max_files]')).toHaveCount(1);
  // A card with nothing set: its Save stands inside the folded part.
  const bare = page.locator(BARE);
  await expect(state(bare)).toHaveText(
    "Nothing set here, everything comes from the computer's own file.",
  );
  await expect(foldedButton(bare)).toHaveCount(1);
  // A refused value there: the words stand on the card, the field is marked and
  // the Save stands below the fields, visible.
  await bare.locator('details.system summary').click();
  await bare.locator('select[name=folders_max_files_mode]').selectOption('set');
  await bare.locator('input[name=folders_max_files]').fill('0');
  await save(bare).click();
  await expect(bare.locator('[role=alert]')).toContainText(
    'At most this many files: from 1 to 10000000',
  );
  await expect(bare.locator('input[name=folders_max_files]')).toHaveAttribute(
    'aria-invalid',
    'true',
  );
  await expect(foldedButton(bare)).toHaveCount(0);
  await expect(save(bare)).toBeVisible();
  // The refusal wrote nothing: a fresh read of the page still says nothing is
  // set here, and the field is empty.
  await page.goto('/collector');
  await expect(state(bare)).toHaveText(
    "Nothing set here, everything comes from the computer's own file.",
  );
  await expect(bare.locator('input[name=folders_max_files]')).toHaveValue('');
  // A field set here on that card: the value saves, stands after the reload and
  // the sum counts one.
  await bare.locator('details.system summary').click();
  await bare.locator('select[name=folders_max_files_mode]').selectOption('set');
  await bare.locator('input[name=folders_max_files]').fill('300');
  await save(bare).click();
  await expect(page.locator('.msg-ok')).toContainText(
    'Saved the settings for a-computer-with-a-really-long-name-40ch.',
  );
  await page.reload();
  await expect(state(bare)).toHaveText(
    "1 of 9 set here, the rest comes from the computer's own file.",
  );
  await expect(bare.locator('input[name=folders_max_files]')).toHaveValue('300');
}

test('the collector flow: set here, reload, back to the computer\'s own file', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page);
  await collectorFlow(page);
});

test('the collector flow works without JavaScript', async ({ browser, server }) => {
  test.setTimeout(120_000);
  const context = await browser.newContext({
    javaScriptEnabled: false,
    baseURL: server.addr,
  });
  const page = await context.newPage();
  await login(page);
  await collectorFlow(page);
  // Only true without JavaScript: the script that hides a field's value never
  // ran, so the number box of a field on the computer's own file stays visible.
  const box = page
    .locator(LAPTOP)
    .locator('.collector-field')
    .filter({ has: page.locator('input[name=folders_max_files]') })
    .locator('.collector-value');
  await expect(box).not.toHaveAttribute('hidden', '');
  await context.close();
});
