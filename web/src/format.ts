/** Numbers and times as people read them. */
import type { BayLimits, Environment, OwnedBay, OwnLimits, Size } from './types.ts'

export const GB = 2 ** 30
const MB = 2 ** 20

/** A number of gigabytes, with one digit after the point if that says something. */
export function gigabytes(bytes: number): string {
  const count = bytes / GB
  return count >= 100 || Number.isInteger(count) ? count.toFixed(0) : count.toFixed(1).replace(/\.0$/, '')
}

export function size(bytes: number): string {
  if (bytes >= 1024 * GB) return `${(bytes / GB / 1024).toFixed(1).replace(/\.0$/, '')} TB`
  if (bytes > 0 && bytes < GB) return `${Math.round(bytes / MB)} MB`
  return `${gigabytes(bytes)} GB`
}

/** As in `9.1 of 16 GB`. */
export function part(used: number, all: number): string {
  return `${gigabytes(used)} of ${gigabytes(all)} GB`
}

export function count(number: number, one: string, many = `${one}s`): string {
  return `${number} ${number === 1 ? one : many}`
}

const LANGUAGE = 'en-GB'
/** Three letters each, which British English doesn't have for September. */
const month = (time: Date) => time.toLocaleDateString('en-US', { month: 'short' })
const day = (time: Date) => new Date(time.getFullYear(), time.getMonth(), time.getDate()).getTime()

/** All times are in seconds since 1970. */
export function clock(time: number): string {
  return new Date(time * 1000).toLocaleTimeString(LANGUAGE, { hour: '2-digit', minute: '2-digit' })
}

export function date(time: number, now = Date.now()): string {
  const at = new Date(time * 1000)
  const isThisYear = at.getFullYear() === new Date(now).getFullYear()
  return isThisYear ? `${at.getDate()} ${month(at)}` : fullDate(time)
}

export function fullDate(time: number): string {
  const at = new Date(time * 1000)
  return `${at.getDate()} ${month(at)} ${at.getFullYear()}`
}

/** `Today`, `Yesterday`, or the date. */
export function dayOf(time: number, now = Date.now(), other = date): string {
  const days = Math.round((day(new Date(now)) - day(new Date(time * 1000))) / 86_400_000)
  return days === 0 ? 'Today' : days === 1 ? 'Yesterday' : other(time, now)
}

export function moment(time: number, now = Date.now()): string {
  return `${dayOf(time, now)}, ${clock(time)}`
}

export function ago(time: number, now = Date.now()): string {
  const minutes = Math.floor((now / 1000 - time) / 60)
  if (minutes < 1) return 'Just now'
  if (minutes < 60) return `${count(minutes, 'minute')} ago`
  if (minutes < 48 * 60) return `${count(Math.floor(minutes / 60), 'hour')} ago`
  return `${count(Math.floor(minutes / 60 / 24), 'day')} ago`
}

export function duration(seconds: number): string {
  if (seconds % 3600 === 0) return count(seconds / 3600, 'hour')
  return seconds % 60 === 0 ? count(seconds / 60, 'minute') : count(seconds, 'second')
}

export function architecture(name: string): string {
  return { x86_64: 'x86-64', aarch64: 'ARM64' }[name] ?? name
}

export function typeOf(bay: Pick<OwnedBay, 'type' | 'architecture'>): string {
  return `${bay.type === 'vm' ? 'VM' : 'Container'}, ${architecture(bay.architecture)}`
}

export const isRunning = (bay: OwnedBay) => bay.status === 'running'
/** Programs are in it, which end if it is stopped. */
export const hasPrograms = (bay: OwnedBay) => isRunning(bay) || bay.status === 'suspended'
export const fullName = (bay: Pick<OwnedBay, 'owner' | 'name'>) => `${bay.owner}/${bay.name}`

const add = (amounts: (number | null | undefined)[]) => amounts.reduce<number>((sum, amount) => sum + (amount ?? 0), 0)

/** What these bays take of their owners' limits. */
export function taken(bays: OwnedBay[]): BayLimits {
  return {
    bays: bays.length,
    memory: add(bays.map((bay) => bay.size?.memory)),
    processors: add(bays.map((bay) => bay.size?.processors)),
    disk: add(bays.map((bay) => bay.size?.disk)),
    unused: null,
  }
}

export interface Room {
  memory: number | null
  processors: number | null
  disk: number | null
}

/** The most that a bay can have now: a new one, or one that has this size already. Null where nothing is known to limit it. */
export function room(limits: OwnLimits | undefined, most: Size | null | undefined, now?: Size | null): Room {
  const left = (what: 'memory' | 'processors' | 'disk') => {
    const all = [limits?.person, limits?.team].flatMap((one) => {
      const limit = one?.limits[what]
      return limit == null ? [] : [Math.max(limit - (one?.used?.[what] ?? 0) + (now?.[what] ?? 0), 0)]
    })
    if (most?.[what] != null) all.push(most[what])
    return all.length ? Math.min(...all) : null
  }
  return { memory: left('memory'), processors: left('processors'), disk: left('disk') }
}

/** Whether there should be a newer backup of the bay, of which one is made after so many hours if it ran. */
export function lacksBackup(bay: OwnedBay, every: number, now = Date.now()): boolean {
  const late = now / 1000 - 2 * every * 3600
  return bay.backup === null ? bay.created < late : isRunning(bay) && bay.backup < late
}

export function runs(environment: Environment): boolean {
  return environment.status === 'running'
}

/** What the audit log's actions are called. */
const ACTIONS: Record<string, string> = {
  'backup.remove': 'Deleted a backup',
  'bay.backup': 'Backed up a bay',
  'bay.connect': 'Connected to a bay',
  'bay.create': 'Created a bay',
  'bay.move': 'Moved a bay',
  'bay.rebuild': 'Rebuilt a bay',
  'bay.remove': 'Deleted a bay',
  'bay.resize': 'Resized a bay',
  'bay.restore': 'Restored a bay',
  'bay.start': 'Started a bay',
  'bay.stop': 'Stopped a bay',
  'bay.suspend': 'Suspended a bay',
  'host.add': 'Added a host',
  'host.close': 'Closed a host',
  'host.join': 'Connected a host',
  'host.open': 'Opened a host',
  'host.remove': 'Removed a host',
  'team.add': 'Added a team',
  'team.change-group': 'Changed a team',
  'team.limit': 'Changed limits',
  'team.remove': 'Removed a team',
  'template.remove': 'Removed a template',
  'template.set': 'Changed a template',
  'user.add': 'Added a person',
  'user.change-password': 'Changed password',
  'user.change-team': 'Changed team',
  'user.demote': 'Removed administrator',
  'user.disable': 'Disabled a person',
  'user.enable': 'Enabled a person',
  'user.limit': 'Changed limits',
  'user.link': 'Linked an account',
  'user.make-code': 'Created a code',
  'user.promote': 'Made administrator',
  'user.recover': 'Recovered an account',
  'user.redeem-code': 'Used a code',
  'user.remove': 'Removed a person',
  'user.sign-in': 'Signed in',
  'user.sign-in-failed': 'Failed to sign in',
  'user.sign-out': 'Signed out',
}

export function action(name: string): string {
  return ACTIONS[name] ?? name
}

const LIMITS: Record<string, [string, (amount: number) => string]> = {
  bays: ['Bays', String],
  memory: ['Memory', size],
  processors: ['Processors', String],
  disk: ['Disk', size],
  unused: ['Suspend unused bays after', duration],
}

/** What the audit log says besides. For limits, that is `memory: 68719476736, bays: none`. */
export function details(name: string, text: string | null): string {
  if (!text || !name.endsWith('.limit')) return text ?? ''
  const one = (entry: string) => {
    const [what, amount] = entry.split(': ')
    const [title, written] = LIMITS[what] ?? [what, String]
    return `${title}: ${amount === 'none' ? 'none' : written(Number(amount))}`
  }
  return text.split(', ').map(one).join(', ')
}
