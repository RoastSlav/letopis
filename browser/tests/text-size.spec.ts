// The doubled-text and no-JavaScript checks: at 200 % text
// (the root font size doubled) and with JavaScript off, at 1280 and 390 px —
// no sideways overflow, the menu stands and the page's own controls are
// visible. The chat without JavaScript shows only its sentence: the
// `<noscript>` line stands and the chat's parts stay hidden.
import { test, expect, login } from '../fixtures';
import { UNLINKED, crawl, measureInPage, missingRoutes, waitMessages, zoomed } from '../checks';

/** The two widths checked (1280 and 390). */
const WIDTHS = [1280, 390] as const;

/** The chat's hidden-by-design parts, without JavaScript: the state line, the
 * two message buttons, the form and its two notices. */
const CHAT_PARTS = ['#state', '#older', '#new-messages', '#chat-form', '#unsent', '#chosen', '#form-error'];

/** The findings of one page at one view: the frame's, minus the menu the
 * anonymous login page never carries. */
function frameFaults(url: string, found: string[]): string[] {
  return found.filter(
    (line) => /^(OVERFLOW|MENU|CONTROL|CENTERING)/.test(line) && !(url === '/login' && line.startsWith('MENU')),
  );
}

test('doubled text and no JavaScript keep the frame', async ({ page, server }) => {
  test.setTimeout(240_000);
  await login(page);
  const pages = await crawl(page);
  expect(pages.length, 'the crawl found pages').toBeGreaterThan(10);
  expect(missingRoutes(pages), 'the unit routes all stand in the crawl').toEqual([]);
  // The chat check below only means something with the chat in the list
  // (6).
  expect(pages, 'the crawl reaches the chat').toContain('/chat');
  const faults: string[] = [];
  // The doubled text: the root font size at 200 %, measured per page.
  for (const width of WIDTHS) {
    await page.setViewportSize({ width, height: width < 500 ? 844 : 900 });
    for (const url of [...pages, ...UNLINKED.map((route) => route.url)]) {
      await page.goto(url);
      await page.evaluate(() => {
        document.documentElement.style.fontSize = '200%';
      });
      expect(
        await page.evaluate(() => getComputedStyle(document.documentElement).fontSize),
        `${url} doubled the root font size`,
      ).toBe('32px');
      // The chat measures with its messages standing.
      if (url === '/chat') await waitMessages(page);
      for (const found of frameFaults(url, await page.evaluate(measureInPage, zoomed))) {
        faults.push(`${url} ${found} at 200 % ${width}`);
      }
    }
  }
  // JavaScript off: a fresh context without it, logged in over the same jar.
  const context = await page.context().browser()?.newContext({ javaScriptEnabled: false });
  expect(context, 'the no-JavaScript context').toBeTruthy();
  if (!context) return;
  const plain = await context.newPage();
  const html = await (await plain.goto(server.addr + '/login')).text();
  const csrf = html.match(/name="csrf" value="([^"]+)"/)?.[1] ?? '';
  const code = (await (await context.request.get(server.addr + '/__tick')).text()).trim();
  const answer = await context.request.post(server.addr + '/login', {
    form: { password: 'correct horse battery', code, csrf, next: '/' },
    headers: { origin: server.addr },
    maxRedirects: 0,
  });
  expect(answer.status(), 'the login stands without JavaScript').toBe(303);
  for (const width of WIDTHS) {
    await plain.setViewportSize({ width, height: width < 500 ? 844 : 900 });
    for (const url of [...pages, ...UNLINKED.map((route) => route.url)]) {
      await plain.goto(server.addr + url);
      if (url === '/chat') {
        // The chat shows only its sentence: the line stands, its parts stay hidden.
        await expect(plain.locator('noscript'), `${url} at ${width} shows its sentence`).toBeVisible();
        for (const part of CHAT_PARTS) {
          // One part stands to be hidden — a missing element would pass
          // `toBeHidden` empty (6).
          await expect(plain.locator(part), `${url} at ${width} has ${part}`).toHaveCount(1);
          await expect(plain.locator(part), `${url} at ${width} hides ${part}`).toBeHidden();
        }
        continue;
      }
      for (const found of frameFaults(url, await plain.evaluate(measureInPage, zoomed))) {
        faults.push(`${url} ${found} without JavaScript at ${width}`);
      }
    }
  }
  await context.close();
  expect(faults, 'the frame faults').toEqual([]);
});

// Wrapped summary rows (1): at 320 px with the root font doubled
// the summaries wrap over several lines — every line's pitch stands at most 1.7
// times the largest font inside the summary. The old CSS (the row's height as
// the line height) measured 88 px between the lines of "More about this
// record" against its 44 px font.
test('wrapped summaries keep their line pitch at 320 px and doubled text', async ({ page }) => {
  test.setTimeout(120_000);
  await login(page);
  await page.setViewportSize({ width: 320, height: 700 });
  const pages = await crawl(page);
  expect(pages.length, 'the crawl found pages').toBeGreaterThan(10);
  const faults: string[] = [];
  for (const url of pages) {
    await page.goto(url);
    await page.evaluate(() => {
      document.documentElement.style.fontSize = '200%';
    });
    for (const found of await page.evaluate(measureInPage, zoomed)) {
      if (found.startsWith('LINEPITCH')) faults.push(`${url} ${found}`);
    }
  }
  expect(faults, 'the wrapped summaries keep their pitch').toEqual([]);
});
