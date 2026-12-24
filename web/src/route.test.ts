import { expect, test } from 'vitest'
import { address } from './route.tsx'

test('addresses have odd names encoded, and nothing that is not given', () => {
  expect(address(['bays'])).toBe('/bays')
  expect(address(['bays', 'ana', 'api'], { host: 'north 1', team: undefined })).toBe('/bays/ana/api?host=north+1')
  expect(address(['templates', 'a/b?c'])).toBe('/templates/a%2Fb%3Fc')
})
