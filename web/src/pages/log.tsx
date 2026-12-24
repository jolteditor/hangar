/** What people did. For administrators. */
import { useId, useState } from 'react'
import { useBays, useHosts, usePeople, useRecord, useAbout } from '../data.ts'
import { action, clock, count, dayOf, details, fullName } from '../format.ts'
import { Button, Failed, Icon, Panel, Table, Tree, Who, type Column } from '../kit.tsx'
import { address, go, usePlace } from '../route.tsx'
import type { Entry } from '../types.ts'

/** Kinds of actions, and what the server calls these. */
const KINDS: Record<string, { name: string; actions: string }> = {
  'sign-ins': { name: 'Sign-ins', actions: 'user.sign-in,user.sign-in-failed,user.sign-out,user.redeem-code' },
  bays: { name: 'Bays', actions: 'bay.*' },
  backups: { name: 'Backups', actions: 'backup.*,bay.backup,bay.restore' },
  hosts: { name: 'Hosts', actions: 'host.*' },
  people: {
    name: 'People and teams',
    actions:
      'user.add,user.remove,user.enable,user.disable,user.promote,user.demote,user.make-code,user.recover,user.link,user.change-*,team.add,team.remove,team.change-*',
  },
  limits: { name: 'Limits', actions: 'user.limit,team.limit' },
  templates: { name: 'Templates', actions: 'template.*' },
}

const day = (entry: Entry) => dayOf(entry.time)
const written = (time: number) => {
  const at = new Date(time * 1000)
  const year = at.getFullYear() === new Date().getFullYear() ? undefined : 'numeric'
  return at.toLocaleDateString('en-GB', { day: 'numeric', month: 'long', year })
}

/** As in `Today, 24 December`. */
const title = (entry: Entry) => (/^\w+$/.test(day(entry)) ? `${day(entry)}, ${written(entry.time)}` : written(entry.time))

const COLUMNS: Column<Entry>[] = [
  { name: 'Time', width: 8, cell: (entry) => <span className="mono mute">{clock(entry.time)}</span> },
  { name: 'Person', width: 11, cell: (entry) => <Who entry={entry} /> },
  { name: 'Action', width: 18, cell: (entry) => <span className={entry.action.endsWith('failed') ? 'warn' : ''}>{action(entry.action)}</span> },
  { name: 'Subject', width: 19, cell: (entry) => <strong>{entry.about === entry.who ? '' : entry.about}</strong> },
  { name: 'Details', width: 29, cell: (entry) => <span className="mute">{details(entry.action, entry.details)}</span> },
  { name: 'Address', width: 15, cell: (entry) => <span className="mono mute">{entry.address}</span> },
]

export function Log() {
  const { query } = usePlace()
  const about = useAbout()
  const { data: people = [] } = usePeople()
  const { data: bays = [] } = useBays(true)
  const { data: hosts = [] } = useHosts()
  const kind = query.get('kind') ?? undefined
  const [who, subject] = [query.get('who') ?? undefined, query.get('about') ?? undefined]
  const { data, error, hasNextPage, isFetchingNextPage, fetchNextPage } = useRecord({ who, about: subject, action: KINDS[kind ?? '']?.actions })
  const entries = data?.pages.flat() ?? []
  const names = people.map(({ name }) => name)
  const set = (change: Record<string, string | undefined>) => go(address(['log'], { kind, who, about: subject, ...change }))
  return (
    <>
      <Tree
        title="Audit log"
        chosen={address(['log'], { kind })}
        of={[
          { name: 'All actions', href: '/log' },
          ...Object.entries(KINDS).map(([kind, { name }]) => ({ name, href: address(['log'], { kind }) })),
        ]}
      />
      <main className="center">
        <Panel
          title={entries.length ? title(entries[0]) : 'Audit log'}
          className="fill"
          tools={
            <>
              <Search key={`who ${who}`} label="Person" value={who} choices={names} width={90} onSearch={(who) => set({ who })} />
              <Search
                key={`about ${subject}`}
                label="Bay, host or person"
                value={subject}
                choices={[...bays.map(fullName), ...hosts.map(({ name }) => name), ...names]}
                width={130}
                onSearch={(about) => set({ about })}
              />
            </>
          }
        >
          <Failed error={error} />
          <Table
            label="Audit log"
            columns={COLUMNS}
            rows={entries}
            id={(entry) => String(entry.id)}
            least={860}
            empty={data && 'There are no entries for this selection.'}
            before={(entry, last) => last && day(last) !== day(entry) && title(entry)}
          />
          {entries.length > 0 && (
            <footer>
              {hasNextPage ? (
                <Button disabled={isFetchingNextPage} onClick={() => fetchNextPage()}>
                  Load older
                </Button>
              ) : (
                about && `Entries are kept for ${count(about.keep_record, 'day')}.`
              )}
            </footer>
          )}
        </Panel>
      </main>
    </>
  )
}

interface SearchProps {
  label: string
  value?: string
  choices: string[]
  width: number
  onSearch: (value: string | undefined) => void
}

/** Looks for a name once it is complete: with Enter, or when one of the suggestions is chosen. */
function Search({ label, value = '', choices, width, onSearch }: SearchProps) {
  const id = useId()
  const [text, setText] = useState(value)
  const search = (text: string) => text.trim() !== value && onSearch(text.trim() || undefined)
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault()
        search(text)
      }}
    >
      <label className="filter">
        <Icon name="search" size={13} />
        <input
          type="search"
          aria-label={label}
          placeholder={label}
          list={id}
          style={{ width }}
          value={text}
          onBlur={() => search(text)}
          onChange={(event) => {
            setText(event.target.value)
            if (!event.target.value || choices.includes(event.target.value)) search(event.target.value)
          }}
        />
        <datalist id={id}>
          {[...new Set(choices)].map((choice) => (
            <option key={choice} value={choice} />
          ))}
        </datalist>
      </label>
    </form>
  )
}
