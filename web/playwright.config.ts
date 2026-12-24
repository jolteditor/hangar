import { defineConfig } from '@playwright/test'
import { EMPTY } from './tests/kit.ts'

const address = 'http://127.0.0.1:7171'

/** Runs `crates/hangar-server/examples/sample.rs`. */
const sample = (address: string, more = '') => ({
  command: `cargo run --quiet -p hangar-server --example sample -- --port ${new URL(address).port} --address ${address} ${more}`,
  cwd: '..',
  wait: { stdout: /Ready at/ },
  timeout: 600_000,
  gracefulShutdown: { signal: 'SIGTERM' as const, timeout: 10_000 },
})

/** Chrome uses the pages that the server has in it, so they have to be built first, and then the server: `npm test` does both. */
export default defineConfig({
  testDir: 'tests',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  timeout: 30_000,
  expect: { timeout: 10_000 },
  use: { baseURL: address, channel: 'chrome', viewport: { width: 1440, height: 900 }, trace: 'retain-on-failure' },
  webServer: [sample(address), sample(EMPTY, '--empty')],
})
