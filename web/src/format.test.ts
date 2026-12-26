import { expect, test } from 'vitest'
import { ago, dayOf, details, duration, GB, gigabytes, lacksBackup, moment, part, room, size, taken } from './format.ts'
import type { LimitsOf, OwnedBay } from './types.ts'

const at = (text: string) => new Date(text).getTime()
const now = at('2026-12-24T14:40:00')
const seconds = (text: string) => at(text) / 1000

test('amounts have as many digits as say something', () => {
  expect([9.1, 16, 104.4, 0.5].map((count) => gigabytes(count * GB))).toEqual(['9.1', '16', '104', '0.5'])
  expect([size(0), size(200 * 2 ** 20), size(8 * GB), size(1.5 * 1024 * GB)]).toEqual(['0 GB', '200 MB', '8 GB', '1.5 TB'])
  expect(part(9.12 * GB, 16 * GB)).toBe('9.1 of 16 GB')
  expect([duration(7200), duration(5400), duration(3600), duration(61)]).toEqual(['2 hours', '90 minutes', '1 hour', '61 seconds'])
})

test('times are told as people say them', () => {
  expect(moment(seconds('2026-12-24T11:36:00'), now)).toBe('Today, 11:36')
  expect(moment(seconds('2026-12-23T23:59:00'), now)).toBe('Yesterday, 23:59')
  expect(dayOf(seconds('2026-09-03T12:00:00'), now)).toBe('3 Sep')
  expect(dayOf(seconds('2025-12-24T12:00:00'), now)).toBe('24 Dec 2025')
  expect(ago(seconds('2026-12-24T14:39:30'), now)).toBe('Just now')
  expect(ago(seconds('2026-12-24T11:36:00'), now)).toBe('3 hours ago')
  expect(ago(seconds('2026-12-21T11:33:00'), now)).toBe('3 days ago')
})

const bay = (change: Partial<OwnedBay>): OwnedBay => ({
  owner: 'ana',
  host: 'north-1',
  name: 'api',
  type: 'vm',
  template: 'ubuntu',
  architecture: 'x86_64',
  status: 'running',
  created: seconds('2026-12-01T12:00:00'),
  size: { memory: 16 * GB, processors: 4, disk: 100 * GB },
  shared: [],
  backup: null,
  used: { processors: null, memory: null, disk: null },
  most: null,
  can_be_suspended: true,
  ...change,
})

test('a bay lacks a backup when two were not made', () => {
  const made = (text: string) => ({ backup: seconds(text) })
  expect(lacksBackup(bay({}), 24, now)).toBe(true)
  expect(lacksBackup(bay({ created: seconds('2026-12-23T14:00:00') }), 24, now)).toBe(false)
  expect(lacksBackup(bay(made('2026-12-23T11:00:00')), 24, now)).toBe(false)
  expect(lacksBackup(bay(made('2026-12-21T11:00:00')), 24, now)).toBe(true)
  // There is nothing new in one that didn't run.
  expect(lacksBackup(bay({ ...made('2026-12-21T11:00:00'), status: 'stopped' }), 24, now)).toBe(false)
})

const limits = (memory: number | null, used: number): LimitsOf => ({
  whom: 'everyone',
  limits: { bays: null, memory, processors: null, disk: null, unused: null },
  used: { bays: 1, memory: used, processors: 4, disk: 0, unused: null },
})

test('the room for a bay is what the tightest limit leaves', () => {
  const most = { memory: 128 * GB, processors: 32, disk: null }
  expect(room(undefined, undefined)).toEqual({ memory: null, processors: null, disk: null })
  expect(room({ person: limits(48 * GB, 16 * GB), team: null }, most)).toEqual({ memory: 32 * GB, processors: 32, disk: null })
  const both = { person: limits(48 * GB, 16 * GB), team: limits(128 * GB, 120 * GB) }
  expect(room(both, most).memory).toBe(8 * GB)
  // What the bay has already is not taken by another.
  expect(room(both, most, { memory: 16 * GB, processors: 4, disk: null }).memory).toBe(24 * GB)
  expect(room({ person: limits(8 * GB, 16 * GB), team: null }, most).memory).toBe(0)
})

test('bays take their whole size of a limit, also while they are stopped', () => {
  const all = [bay({}), bay({ name: 'docs', status: 'stopped' }), bay({ name: 'new', size: null })]
  expect(taken(all)).toMatchObject({ bays: 3, memory: 32 * GB, processors: 8, disk: 200 * GB })
})

test('the audit log has limits in words', () => {
  expect(details('user.limit', 'memory: 68719476736, unused: 7200, bays: none')).toBe('Memory: 64 GB, Suspend unused bays after: 2 hours, Bays: none')
  expect(details('bay.move', 'From north-1 to north-2')).toBe('From north-1 to north-2')
  expect(details('host.close', null)).toBe('')
})
