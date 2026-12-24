import { button, dialog, EMPTY, expect, test } from './kit.ts'

test.use({ baseURL: EMPTY })

test('a new server says what is to be done first', async ({ as }) => {
  const page = await as('admin', '/bays')
  await page.getByRole('link', { name: 'Add a host' }).click()
  await page.getByLabel('Name').fill('first')
  await button(page, 'Add').click()
  await expect(dialog(page, 'Add host first').locator('code')).toContainText('hangar-host join')
  await button(page, 'Close').click()
  await expect(page.getByRole('contentinfo')).toContainText('0 of 1 host connected')
  await page.getByRole('link', { name: 'Backups' }).click()
  await expect(page.getByText('This server does not back up bays.')).toBeVisible()
})

test('a server without a provider has passwords only', async ({ as }) => {
  const page = await as(null)
  await expect(button(page, 'Sign in')).toBeVisible()
  await expect(page.getByRole('button')).toHaveText(['Sign in', 'Use a code from an administrator'])
})
