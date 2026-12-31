// The fixtures and helpers of the browser tests. Every test gets one
// fresh `browser_server` — the example, built by the CI gate into
// `target/debug/examples/browser_server` — on port 0: the fixture spawns it,
// reads its `listening on` line, sets `baseURL` to the address it printed and
// stops it by the child's handle afterwards. The helpers log in with the test
// password and read the current code from the server's `/__tick` route.
// It adds `emptyTest`: the same server started with `LETOPIS_BROWSER_EMPTY`
// set, the empty server.
import path from 'node:path';
import { spawn, type ChildProcess } from 'node:child_process';
import { test as base, expect, type Page } from '@playwright/test';

/** The example the CI gate builds: one debug binary, run per test. */
const SERVER = path.resolve(__dirname, '..', 'target', 'debug', 'examples', 'browser_server');

/** The user's password in the test server (the support's `PASSWORD`). */
export const PASSWORD = 'correct horse battery';

/** The address the running server listens on, set by the `server` fixture. */
let listening = '';

/** What the `server` fixture hands a test: the address it listens on. */
type Server = { addr: string };

/**
 * Spawn the example with the given environment switches, hand its address to
 * `use` and stop it by the child's handle afterwards — the shape of the
 * `server` fixture, shared by the seeded and the empty server.
 */
async function withServer(
  extraEnv: Record<string, string>,
  use: (server: Server) => Promise<void>,
): Promise<void> {
  const child = spawn(SERVER, [], {
    stdio: ['ignore', 'pipe', 'inherit'],
    // The shell's `LETOPIS_BROWSER_ADDR` never leaks in: the fixture needs
    // port 0 and reads the address from the `listening on` line.
    env: { ...process.env, LETOPIS_BROWSER_ADDR: '127.0.0.1:0', ...extraEnv },
  });
  // Subscribed right after the spawn: a server that exits before it
  // listens or dies mid-test must not make the teardown hang.
  const closed = exited(child);
  try {
    listening = await readListening(child);
    await use({ addr: listening });
  } finally {
    // Stopped by the child's handle only — also after a failed or timed
    // out startup, so no server is ever left running.
    child.kill();
    await closed;
  }
}

/** The fixture set every test stands on: the fresh server and the `baseURL`. */
const fixtureSet = {
  server: async ({}, use: (server: Server) => Promise<void>) => {
    await withServer({}, use);
  },
  baseURL: async ({ server }: { server: Server }, use: (addr: string) => Promise<void>) => {
    await use(server.addr);
  },
};

/**
 * The test object of the browser tests: one fresh server per test with
 * `baseURL` set to it, and `expect` for assertions.
 */
export const test = base.extend(fixtureSet);

/**
 * The test object over the empty server: the same fixture with
 * `LETOPIS_BROWSER_EMPTY` set, so every page answers from an empty store.
 */
export const emptyTest = base.extend({
  ...fixtureSet,
  server: async ({}, use: (server: Server) => Promise<void>) => {
    await withServer({ LETOPIS_BROWSER_EMPTY: '1' }, use);
  },
});

export { expect };

/** Read the `listening on <addr>` line the server prints once it binds. */
function readListening(child: ChildProcess): Promise<string> {
  return new Promise((resolve, reject) => {
    let seen = '';
    const timer = setTimeout(
      () => reject(new Error('browser_server did not print its address within 10s')),
      10_000,
    );
    child.stdout?.on('data', (chunk: Buffer) => {
      seen += chunk.toString();
      const found = seen.match(/listening on (http:\/\/\S+)/);
      if (found) {
        clearTimeout(timer);
        resolve(found[1]);
      }
    });
    child.on('error', (err) => {
      clearTimeout(timer);
      reject(err);
    });
    child.on('exit', (code) => {
      clearTimeout(timer);
      reject(new Error(`browser_server exited before it listened (code ${code})`));
    });
  });
}

/** Wait until the killed child is gone. */
function exited(child: ChildProcess): Promise<void> {
  return new Promise((resolve) => {
    child.once('close', () => resolve());
  });
}

/**
 * The current six-digit code of the running server: `/__tick` advances its
 * fake clock 30 s and answers the code of the new step.
 */
export async function code(): Promise<string> {
  const answer = await fetch(`${listening}/__tick`);
  if (!answer.ok) {
    throw new Error(`/__tick answered ${answer.status}`);
  }
  return (await answer.text()).trim();
}

/**
 * Log in with the given code: the login page, the test password and the code.
 * On success the server sends the browser to the `next` target (`/` by
 * default); the caller asserts where it lands. `login` passes the current code
 * from `/__tick`; a test that holds a code in hand — the reused-code refusal,
 * the step-up's replay — passes that one.
 */
export async function loginWith(page: Page, givenCode: string): Promise<void> {
  await page.goto('/login');
  await page.fill('input[name=password]', PASSWORD);
  await page.fill('input[name=code]', givenCode);
  await page.click('button:has-text("Log in")');
}

/**
 * Log in with the test password and the current code. On success the server
 * sends the browser to the `next` target (`/` by default); the caller asserts
 * where it lands.
 */
export async function login(page: Page): Promise<void> {
  await loginWith(page, await code());
}

/**
 * The text answer of one of the harness's control routes (`/__w1` and the
 * rest): the same fetch the `code` helper runs, for the ids and words the
 * tests read back.
 */
export async function control(path: string): Promise<string> {
  const answer = await fetch(`${listening}${path}`);
  if (!answer.ok) {
    throw new Error(`${path} answered ${answer.status}`);
  }
  return (await answer.text()).trim();
}
