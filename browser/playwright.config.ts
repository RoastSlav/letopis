import { defineConfig, devices } from '@playwright/test';

// The browser checks: chromium and firefox, fully parallel. Two
// workers, not four: the machine may run other heavy jobs, and
// four browser contexts at once exhaust its memory and time out; two pass
// reliably. Nothing is kept after a passing run: trace, screenshots and
// video are off and only failures keep their output; the CI gate removes
// browser/test-results once the run passes.
export default defineConfig({
  testDir: './tests',
  fullyParallel: true,
  workers: 2,
  forbidOnly: true,
  reporter: 'line',
  // Top-level, not inside `use`: it is a config option, not a test option.
  preserveOutput: 'failures-only',
  use: {
    trace: 'off',
    screenshot: 'off',
    video: 'off',
  },
  projects: [
    { name: 'chromium', use: { ...devices['Desktop Chrome'] } },
    { name: 'firefox', use: { ...devices['Desktop Firefox'] } },
  ],
});
