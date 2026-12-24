/** Finds bays, people, hosts, templates, pages and actions by name. */
import { useEffect, useRef, useState, type KeyboardEvent } from 'react'
import { useBays, useHosts, usePeople, useTeams, useTemplates } from './data.ts'
import { fullName } from './format.ts'
import { Icon, State, type IconName } from './kit.tsx'
import { address, go } from './route.tsx'
import type { BayStatus, Person } from './types.ts'

export interface Section {
  name: string
  href: string
  icon: IconName
}

interface Found {
  name: string
  kind: string
  href: string
  icon: IconName
  status?: BayStatus
}

/** More than fits says nothing. */
const MOST = 50

export function Palette({ me, sections, onClose }: { me: Person; sections: Section[]; onClose: () => void }) {
  const { data: bays = [] } = useBays(me.is_admin)
  const { data: hosts = [] } = useHosts(me.is_admin)
  const { data: people = [] } = usePeople(me.is_admin)
  const { data: teams = [] } = useTeams(me.is_admin)
  const { data: templates = [] } = useTemplates()
  const [text, setText] = useState('')
  const [chosen, setChosen] = useState(0)
  const dialog = useRef<HTMLDialogElement>(null)
  const list = useRef<HTMLUListElement>(null)
  useEffect(() => {
    const element = dialog.current!
    element.showModal()
    return () => element.close()
  }, [])

  const all: Found[] = [
    ...bays.map((bay): Found => ({
      name: me.is_admin ? fullName(bay) : bay.name,
      kind: 'Bay',
      href: address(['bays', bay.owner, bay.name]),
      icon: 'bays',
      status: bay.status,
    })),
    ...sections.map((section): Found => ({ ...section, kind: 'Page' })),
    { name: 'New bay', kind: 'Action', href: '/bays?new=bay', icon: 'plus' },
    ...(me.is_admin
      ? [
          { name: 'Add host', kind: 'Action', href: '/hosts?new=host', icon: 'plus' as const },
          { name: 'Add person', kind: 'Action', href: '/people?new=person', icon: 'plus' as const },
          { name: 'Add team', kind: 'Action', href: '/people?new=team', icon: 'plus' as const },
          { name: 'Add template', kind: 'Action', href: '/templates?new=template', icon: 'plus' as const },
          ...people.map(({ name }): Found => ({ name, kind: 'Person', href: address(['people', name]), icon: 'people' })),
          ...teams.map(({ name }): Found => ({ name, kind: 'Team', href: address(['people'], { team: name }), icon: 'people' })),
          ...hosts.map(({ name }): Found => ({ name, kind: 'Host', href: address(['hosts', name]), icon: 'hosts' })),
          ...templates.map(({ name }): Found => ({ name, kind: 'Template', href: address(['templates', name]), icon: 'templates' })),
          ...people.map(({ name }): Found => ({ name: `Limits of ${name}`, kind: 'Page', href: address(['limits', 'person', name]), icon: 'limits' })),
        ]
      : []),
  ]
  const words = text.toLowerCase().split(/\s+/).filter(Boolean)
  const found = all
    .filter(({ name, kind }) => words.every((word) => `${name} ${kind}`.toLowerCase().includes(word)))
    // What starts with it is what is meant most often.
    .sort((one, other) => rank(other.name, words) - rank(one.name, words))
    .slice(0, MOST)
  const current = Math.min(chosen, found.length - 1)

  const open = (one: Found | undefined) => {
    if (!one) return
    onClose()
    go(one.href)
  }
  const press = (event: KeyboardEvent) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[event.key]
    if (event.key === 'Enter') {
      event.preventDefault()
      open(found[current])
    } else if (step && found.length) {
      event.preventDefault()
      const next = (current + step + found.length) % found.length
      setChosen(next)
      list.current?.children[next]?.scrollIntoView({ block: 'nearest' })
    }
  }
  return (
    <dialog
      ref={dialog}
      className="palette wide"
      aria-label="Find"
      onCancel={(event) => {
        event.preventDefault()
        onClose()
      }}
      onClick={(event) => event.target === dialog.current && onClose()}
    >
      <input
        autoFocus
        role="combobox"
        aria-expanded="true"
        aria-controls="found"
        aria-activedescendant={found.length ? `found-${current}` : undefined}
        aria-label="Find"
        placeholder={placeholder(me)}
        value={text}
        onKeyDown={press}
        onChange={(event) => {
          setText(event.target.value)
          setChosen(0)
        }}
      />
      <ul ref={list} id="found" role="listbox" aria-label="Found">
        {found.map((one, index) => (
          <li
            key={`${one.kind} ${one.href}`}
            id={`found-${index}`}
            role="option"
            aria-selected={index === current}
            onPointerMove={() => index !== current && setChosen(index)}
            onClick={() => open(one)}
          >
            {one.status ? <State of={one.status} /> : <Icon name={one.icon} size={14} />}
            {one.name}
            <span className="last">{one.kind}</span>
          </li>
        ))}
      </ul>
      {!found.length && <p className="empty">Nothing matches.</p>}
    </dialog>
  )
}

function rank(name: string, words: string[]): number {
  const [first] = words
  if (!first) return 0
  const parts = name.toLowerCase().split(/[/\s]/)
  return parts.includes(first) ? 2 : parts.some((part) => part.startsWith(first)) ? 1 : 0
}

export const placeholder = (me: Person) => (me.is_admin ? 'Find a bay, person, host or action' : 'Find a bay or action')
