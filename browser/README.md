# Browser tests

Playwright tests of the web UI in Chromium and Firefox. They run the real `letopis-web` router over
an in-memory store with test data; each test gets a fresh server.

```sh
npm --prefix browser ci
npx --prefix browser playwright install chromium firefox
cargo build -p letopis-web --example browser_server
npm --prefix browser test
```

`LETOPIS_BROWSER_TESTS=1 cargo xtask ci` does the build and the run as part of CI.
