/** What all tests of the pages use. See `crates/hangar-server/examples/sample.rs` for who and what there is on their server. */
import { test as base, expect, type Page } from '@playwright/test'

export { expect }
export type { Page }

export const PASSWORD = 'correct horse battery staple'

/** Where the server is that has nothing but its administrator `admin`. */
export const EMPTY = 'http://127.0.0.1:7172'

/** Chrome says so of each request that the server refuses, which some tests are about. */
const REFUSED = /Failed to load resource: the server responded with a status of 4\d\d/

/** Fails when a page tells of an error, as when it has something that the server's policy doesn't allow. */
function listen(page: Page, errors: string[]) {
  page.on('pageerror', (error) => errors.push(String(error)))
  page.on('console', (message) => {
    if (message.type() === 'error' && !REFUSED.test(message.text())) errors.push(message.text())
  })
}

interface Fixtures {
  /** Opens a page in a browser of this person's own. */
  as: (name: string | null, path?: string) => Promise<Page>
}

export const test = base.extend<Fixtures>({
  as: async ({ browser, baseURL }, use) => {
    const errors: string[] = []
    const contexts: Awaited<ReturnType<typeof browser.newContext>>[] = []
    await use(async (name, path = '/') => {
      const context = await browser.newContext()
      contexts.push(context)
      if (name !== null) {
        const data = { name, password: PASSWORD, computer: 'A test' }
        const answer = await context.request.post('/api/v1/browser/sign-in', { data, headers: { Origin: baseURL! } })
        expect(answer.ok(), await answer.text()).toBe(true)
      }
      const page = await context.newPage()
      listen(page, errors)
      await page.goto(path)
      return page
    })
    for (const context of contexts) await context.close()
    expect(errors).toEqual([])
  },
})

/** The row of a table that begins with this. */
export function row(page: Page, name: string) {
  return page.getByRole('row').filter({ has: page.getByRole('rowheader', { name, exact: true }) })
}

export const button = (page: Page, name: string) => page.getByRole('button', { name, exact: true })
export const panel = (page: Page, name: string) => page.getByRole('region', { name, exact: true })
export const dialog = (page: Page, name: string) => page.getByRole('dialog', { name, exact: true })
