/** What the server knows, as pages use it. It is asked again after changes, and now and then for what bays use. */
import { QueryCache, QueryClient, useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { ask, Refused } from './api.ts'
import { address } from './route.tsx'
import type {
  About,
  Backup,
  Entry,
  Everything,
  Host,
  LimitsOf,
  OwnedBay,
  OwnLimits,
  Person,
  Team,
  Template,
  Ways,
} from './types.ts'

/** Bays tell what they use every half a minute. */
const TIME_TO_ASK = 15_000

const ME = ['me']
/** This is the same for everyone. */
const WAYS = '/sign-in'

export const client = new QueryClient({
  queryCache: new QueryCache({
    onError: (error, query) => {
      // The session has ended. That page is for signing in then.
      if (error instanceof Refused && error.status === 401 && query.queryKey[0] !== ME[0]) signedOut()
    },
  }),
  defaultOptions: {
    queries: { retry: (failures, error) => !(error instanceof Refused) && failures < 2, staleTime: 2_000 },
  },
})

/** Has the pages be for this person from now on, or for nobody. What others knew is forgotten. */
function become(person: Person | null) {
  client.setQueryData(ME, person)
  client.removeQueries({ predicate: ({ queryKey }) => queryKey[0] !== ME[0] && queryKey[0] !== WAYS })
}

export function signedOut() {
  // Several requests may find out at the same time that the session has ended.
  if (client.getQueryData(ME) !== null) become(null)
}
export const signedIn = (person: Person) => become(person)

/** Asks for everything again that is shown, and is done when that is known. */
export function refresh(): Promise<void> {
  return client.invalidateQueries()
}

/** The person, or null if nobody is signed in. */
export function useMe() {
  const me = async () => {
    try {
      return await ask<Person>('GET', '/me')
    } catch (error) {
      if (error instanceof Refused && error.status === 401) return null
      throw error
    }
  }
  return useQuery({ queryKey: ME, queryFn: me, staleTime: 60_000 })
}

function useAnswer<T>(path: string, options: { enabled?: boolean; every?: number } = {}) {
  return useQuery({
    queryKey: [path],
    queryFn: () => ask<T>('GET', path),
    enabled: options.enabled,
    refetchInterval: options.every,
  })
}

export const useWays = () => useAnswer<Ways>(WAYS)
export const useAbout = () => useAnswer<About>('/server').data
/** Everyone's bays for administrators, and otherwise the person's own. */
export const useBays = (isAdmin: boolean) => useAnswer<OwnedBay[]>(isAdmin ? '/all-bays' : '/own-bays', { every: TIME_TO_ASK })
export const useEnvironments = () => useAnswer<Everything>('/bays').data?.environments
export const useBackups = (isAdmin: boolean) => useAnswer<Backup[]>(isAdmin ? '/all-backups' : '/backups')
export const useOwnLimits = () => useAnswer<OwnLimits>('/me/limits').data
export const useTemplates = () => useAnswer<Template[]>('/templates')
// For administrators only.
export const useHosts = (enabled = true, every = TIME_TO_ASK) => useAnswer<Host[]>('/hosts', { enabled, every })
export const usePeople = (enabled = true) => useAnswer<Person[]>('/people', { enabled })
export const useTeams = (enabled = true) => useAnswer<Team[]>('/teams', { enabled })
export const useLimits = () => useAnswer<LimitsOf[]>('/limits')

export interface Wanted {
  who?: string
  about?: string
  action?: string
}

/** The newest few entries of the audit log. */
export function useEntries(wanted: Wanted, limit: number, enabled = true) {
  return useAnswer<Entry[]>(address(['record'], { ...wanted, limit: String(limit) }), { enabled, every: TIME_TO_ASK }).data
}

const PAGE = 100

/** All of them, a page at a time. */
export function useRecord(wanted: Wanted) {
  return useInfiniteQuery({
    queryKey: ['record', wanted],
    queryFn: ({ pageParam }) =>
      ask<Entry[]>('GET', address(['record'], { ...wanted, limit: String(PAGE), before: pageParam === null ? undefined : String(pageParam) })),
    initialPageParam: null as number | null,
    getNextPageParam: (last) => (last.length < PAGE ? undefined : last[last.length - 1].id),
    refetchInterval: TIME_TO_ASK,
  })
}
