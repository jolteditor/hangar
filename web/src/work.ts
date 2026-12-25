/** What takes a while, such as creating a bay. It goes on while people do something else. */
import { useSyncExternalStore } from 'react'
import { ask, follow } from './api.ts'

export interface Work {
  id: number
  /** What is done, as in `Creating`. */
  verb: string
  /** What it is done to, as in `api`. */
  subject: string
  /** The bay that it is about, as in `ana/api`. */
  about: string
  /** What is being done now. */
  progress: string
  /** What the bay is made from, if there is none yet. */
  template?: string
  /** Why it failed. It stays until the person has seen it. */
  error?: string
}

/** A request. More than one are done one after the other. */
export interface Step {
  path: string
  body?: unknown
  /** Those that don't take a while have another than `POST`. */
  method?: 'PUT' | 'DELETE'
  /** What is done, and to what, if that isn't what the whole is called. */
  verb?: string
  subject?: string
  about?: string
}

type Begin = (step: Step) => Promise<{ done: Promise<void> }>

let all: Work[] = []
let next = 1
const listeners = new Set<() => void>()
let finished = () => {}

function set(changed: Work[]) {
  all = changed
  listeners.forEach((listener) => listener())
}

const update = (id: number, change: Partial<Work>) => set(all.map((work) => (work.id === id ? { ...work, ...change } : work)))

/** Has this be called after each step. */
export function onFinished(call: () => void) {
  finished = call
}

/** Returns once the server has begun with the first step, or throws why it refuses to. */
export async function start(verb: string, subject: string, about: string, steps: Step[], more: Partial<Work> = {}): Promise<void> {
  const id = next++
  const begin: Begin = async ({ path, body, method }) => {
    if (!method) return follow(path, body, (progress) => update(id, { progress }))
    await ask(method, path, body)
    return { done: Promise.resolve() }
  }
  const named = (step: Step) => ({ verb: step.verb ?? verb, subject: step.subject ?? subject, about: step.about ?? about })
  set([...all, { id, ...named(steps[0]), progress: '', ...more }])
  let first
  try {
    first = await begin(steps[0])
  } catch (error) {
    dismiss(id)
    throw error
  }
  void finish(id, first, steps.slice(1), begin, named)
}

async function finish(id: number, first: { done: Promise<void> }, rest: Step[], begin: Begin, named: (step: Step) => Partial<Work>) {
  try {
    await first.done
    for (const step of rest) {
      finished()
      update(id, { ...named(step), progress: '' })
      await (await begin(step)).done
    }
    dismiss(id)
  } catch (error) {
    update(id, { progress: '', error: (error as Error).message })
  }
  finished()
}

export function dismiss(id: number) {
  set(all.filter((work) => work.id !== id))
}

/** Shows none of it any more, as it is not for whoever signs in next. */
export function forget() {
  set([])
}

export function useWork(): Work[] {
  return useSyncExternalStore(
    (changed) => {
      listeners.add(changed)
      return () => listeners.delete(changed)
    },
    () => all,
  )
}

/** What is being done with this bay now. */
export function useWorkOn(about: string): Work | undefined {
  return useWork().find((work) => work.about === about && work.error === undefined)
}
