/** Requests to the server. See `crates/hangar-types/src/api.rs` for what there is. */
import type { Event, Failure } from './types.ts'

const PATH = '/api/v1'

/** The server understood a request, and refused it. */
export class Refused extends Error {
  readonly status: number

  constructor(status: number, text: string) {
    super(text)
    this.status = status
  }
}

async function send(method: string, path: string, body?: unknown): Promise<Response> {
  const headers: HeadersInit = body === undefined ? {} : { 'Content-Type': 'application/json' }
  let response
  try {
    response = await fetch(PATH + path, { method, headers, body: JSON.stringify(body) })
  } catch {
    throw new Error('The server cannot be reached.')
  }
  if (!response.ok) {
    const failure = (await response.json().catch(() => null)) as Failure | null
    throw new Refused(response.status, failure?.error ?? `The server answered with the status ${response.status}`)
  }
  return response
}

export async function ask<T>(method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE', path: string, body?: unknown): Promise<T> {
  return (await send(method, path, body)).json() as Promise<T>
}

/**
 * Sends a request that takes a while. The first promise is fulfilled once the server has begun, and the second when it is done.
 */
export async function follow(path: string, body: unknown, progress: (text: string) => void): Promise<{ done: Promise<void> }> {
  const response = await send('POST', path, body ?? null)
  return { done: read(response, progress) }
}

async function read(response: Response, progress: (text: string) => void): Promise<void> {
  const lost = new Error('The connection to the server was lost. The operation may still complete.')
  const reader = response.body!.pipeThrough(new TextDecoderStream()).getReader()
  let rest = ''
  for (;;) {
    const { value, done } = await reader.read().catch(() => {
      throw lost
    })
    if (done) throw lost
    const lines = (rest + value).split('\n')
    rest = lines.pop()!
    for (const line of lines) {
      if (!line) continue
      const event = JSON.parse(line) as Event
      if (event === 'done') return
      if ('failed' in event) throw new Error(event.failed)
      progress(event.progress)
    }
  }
}

/** Has `told` be called when something has changed on the server, and `turned` when it can say so or no longer can. Returns what ends that. */
export function watch(told: () => void, turned: (isOpen: boolean) => void): () => void {
  let socket: WebSocket | undefined
  let timer: number | undefined
  let pause = 500
  const open = () => {
    socket = new WebSocket(PATH + '/changes')
    socket.onmessage = () => {
      pause = 500
      told()
    }
    socket.onopen = () => turned(true)
    socket.onclose = () => {
      turned(false)
      timer = setTimeout(open, pause)
      pause = Math.min(pause * 2, 15_000)
    }
  }
  open()
  return () => {
    clearTimeout(timer)
    if (socket) {
      socket.onclose = null
      socket.close()
    }
  }
}

/** Names this browser, for the audit log. */
export function computer(): string {
  const agent = navigator.userAgent
  const find = (names: [RegExp, string][]) => names.find(([pattern]) => pattern.test(agent))?.[1]
  const browser = find([
    [/Edg\//, 'Edge'],
    [/OPR\//, 'Opera'],
    [/Firefox\//, 'Firefox'],
    [/Chrome\//, 'Chrome'],
    [/Safari\//, 'Safari'],
  ])
  const system = find([
    [/iPhone|iPad/, 'iOS'],
    [/Android/, 'Android'],
    [/Mac OS X/, 'macOS'],
    [/Windows/, 'Windows'],
    [/Linux/, 'Linux'],
  ])
  return `${browser ?? 'Browser'}${system ? ` on ${system}` : ''}`
}
