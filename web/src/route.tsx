/** Which page the browser's address means. */
import { useSyncExternalStore, type AnchorHTMLAttributes, type MouseEvent } from 'react'

const MOVED = 'hangar-moved'

function subscribe(changed: () => void): () => void {
  window.addEventListener('popstate', changed)
  window.addEventListener(MOVED, changed)
  return () => {
    window.removeEventListener('popstate', changed)
    window.removeEventListener(MOVED, changed)
  }
}

export interface Place {
  /** The parts of the path, such as `['bays', 'ana', 'api']`. */
  parts: string[]
  query: URLSearchParams
  /** The path as it is written. */
  path: string
}

export function usePlace(): Place {
  const address = useSyncExternalStore(subscribe, () => location.pathname + location.search)
  const { pathname, searchParams } = new URL(address, location.origin)
  const parts = pathname.split('/').filter(Boolean).map(decodeURIComponent)
  return { parts, query: searchParams, path: pathname }
}

export function go(to: string, replace = false) {
  if (to === location.pathname + location.search) return
  history[replace ? 'replaceState' : 'pushState'](null, '', to)
  window.dispatchEvent(new window.Event(MOVED))
}

/** An address with these parts, and these in its query unless they are empty. */
export function address(parts: string[], query: Record<string, string | undefined> = {}): string {
  const given = Object.entries(query).filter((entry): entry is [string, string] => entry[1] !== undefined)
  const rest = new URLSearchParams(given).toString()
  return '/' + parts.map(encodeURIComponent).join('/') + (rest && `?${rest}`)
}

export function Link({ href, onClick, ...rest }: AnchorHTMLAttributes<HTMLAnchorElement> & { href: string }) {
  const click = (event: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(event)
    // Others open a tab or a window.
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
    event.preventDefault()
    go(href)
  }
  return <a href={href} {...rest} onClick={click} />
}
