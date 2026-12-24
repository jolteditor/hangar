import { defineConfig } from '@playwright/test'

const PORT = 7171
const address = `http://127.0.0.1:${PORT}`

/** Chrome uses the pages that the server has in it, so `npm run build` has to be first. */
export default defineConfig({
  testDir: 'tests',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  timeout: 30_000,
  expect: { timeout: 10_000 },
  use: { baseURL: address, channel: 'chrome', viewport: { width: 1440, height: 900 }, trace: 'retain-on-failure' },
  webServer: {
    command: `cargo build && cargo run -p hangar-server --example sample -- --port ${PORT} --address ${address}`,
    cwd: '..',
    wait: { stdout: /Ready at/ },
    timeout: 600_000,
    gracefulShutdown: { signal: 'SIGTERM', timeout: 10_000 },
  },
})
