/** Who may use the server, and their teams. For administrators. */
import { useState } from 'react'
import { ask } from '../api.ts'
import { refresh, useBays, useEntries, useLimits, usePeople, useTeams, useWays } from '../data.ts'
import { date, fullName, moment, size, taken } from '../format.ts'
import { Add, BayName, Button, Check, Command, Dialog, Failed, Field, Filter, Missing, Pairs, Panel, Section, Select, Table, Tree, type Column } from '../kit.tsx'
import { address, go, Link, usePlace } from '../route.tsx'
import type { ChangePerson, Code, LimitsOf, OwnedBay, Person, Team, Whom } from '../types.ts'
import { Uses } from './bays.tsx'

interface Row extends Person {
  on: OwnedBay[]
}

/** Whom these limits are for, if it is a person. */
const personOf = (whom: Whom) => (typeof whom === 'object' && 'person' in whom ? whom.person : undefined)

/** The limits that apply to someone, and what their bays use. */
export function limitsFor(name: string, all: LimitsOf[], bays: OwnedBay[]): LimitsOf | undefined {
  const everyone = all.find(({ whom }) => whom === 'everyone')?.limits
  if (!everyone) return undefined
  const own = all.find(({ whom }) => personOf(whom) === name)?.limits
  const given = Object.entries(own ?? {}).filter(([, limit]) => limit !== null)
  return { whom: { person: name }, limits: { ...everyone, ...Object.fromEntries(given) }, used: taken(bays.filter((bay) => bay.owner === name)) }
}

export function People({ me }: { me: Person }) {
  const { parts, query } = usePlace()
  const { data: people, error } = usePeople()
  const { data: teams = [] } = useTeams()
  const { data: bays = [] } = useBays(true)
  const { data: ways } = useWays()
  const [text, setText] = useState('')
  const [team, only] = [query.get('team') ?? undefined, query.get('only') ?? undefined]
  const filter = { team, only }
  const chosen = parts[1]
  const all = (people ?? []).map((person): Row => ({ ...person, on: bays.filter((bay) => bay.owner === person.name) }))
  const rows = all.filter(
    (person) =>
      (!team || person.team === team) &&
      (only !== 'no-team' || person.team === null) &&
      (only !== 'administrators' || person.is_admin) &&
      (only !== 'disabled' || !person.is_enabled) &&
      (!text || person.name.includes(text.trim().toLowerCase())),
  )
  const provider = ways?.provider ?? 'Company account'
  const columns: Column<Row>[] = [
    { name: 'Name', width: 18, by: (person) => person.name, cell: (person) => <strong className={person.is_enabled ? '' : 'mute'}>{person.name}</strong> },
    { name: 'Team', width: 15, by: (person) => person.team, cell: (person) => person.team ?? <span className="mute">None</span> },
    {
      name: 'Role',
      width: 15,
      by: (person) => (person.is_enabled ? (person.is_admin ? 0 : 1) : 2),
      cell: (person) =>
        !person.is_enabled ? <span className="warn">Disabled</span> : person.is_admin ? 'Administrator' : <span className="mute">Member</span>,
    },
    { name: 'Signs in with', width: 20, by: (person) => method(person, provider), cell: (person) => method(person, provider) ?? <span className="mute">Code not used yet</span> },
    { name: 'Bays', width: 8, right: true, by: (person) => person.on.length, cell: (person) => person.on.length },
    { name: 'Memory', width: 11, right: true, by: (person) => taken(person.on).memory, cell: (person) => person.on.length > 0 && size(taken(person.on).memory!) },
    { name: 'Added', width: 13, right: true, by: (person) => person.created, cell: (person) => date(person.created) },
  ]
  const count = (is: (person: Person) => boolean) => all.filter(is).length
  const person = all.find((person) => person.name === chosen)
  const shown = teams.find(({ name }) => name === team)
  const close = () => go(address(parts, filter), true)
  return (
    <>
      <Tree
        title="People"
        chosen={address(['people'], filter)}
        of={[
          { name: 'Everyone', href: '/people', note: all.length },
          {
            name: 'Teams',
            href: '',
            leaves: [
              ...teams.map(({ name, people }) => ({ name, href: address(['people'], { team: name }), note: people.length, icon: 'people' as const })),
              { name: 'No team', href: '/people?only=no-team', note: count((person) => person.team === null), icon: 'people' as const },
            ],
          },
          { name: 'Administrators', href: '/people?only=administrators', note: count((person) => person.is_admin) },
          { name: 'Disabled', href: '/people?only=disabled', note: count((person) => !person.is_enabled) },
        ]}
      />
      <main className="center">
        <Panel
          title={team ?? { 'no-team': 'No team', administrators: 'Administrators', disabled: 'Disabled' }[only ?? ''] ?? 'Everyone'}
          className="fill"
          tools={
            <>
              <Filter label="Filter people" value={text} onChange={setText} />
              {shown && (
                <Button look="small" onClick={() => go(address(parts, { ...filter, edit: 'team' }))}>
                  Edit team…
                </Button>
              )}
              <Add href={address(parts, { ...filter, new: 'person' })}>Add person</Add>
              <Add href={address(parts, { ...filter, new: 'team' })}>Add team</Add>
            </>
          }
        >
          <Failed error={error} />
          <Table
            label="People"
            columns={columns}
            rows={rows}
            id={(person) => person.name}
            href={(person) => address(['people', person.name], filter)}
            chosen={chosen}
            empty={people && 'Nobody matches the filter.'}
          />
        </Panel>
      </main>
      {person && <PersonPanel key={person.name} person={person} me={me} teams={teams} provider={provider} closes={address(['people'], filter)} />}
      {chosen && people && !person && <Missing kind="account" name={chosen} closes={address(['people'], filter)} />}
      {query.get('new') === 'person' && <AddPerson teams={teams} team={team} onClose={close} />}
      {query.get('new') === 'team' && <EditTeam onClose={close} />}
      {query.has('edit') && shown && <EditTeam team={shown} onClose={close} />}
    </>
  )
}

function method(person: Person, provider: string): string | null {
  const all = [person.has_password && 'Password', person.has_provider && provider].filter(Boolean)
  return all.length ? all.join(', ') : null
}

interface PersonProps {
  person: Row
  me: Person
  teams: Team[]
  provider: string
  closes: string
}

function PersonPanel({ person, me, teams, provider, closes }: PersonProps) {
  const { data: limits = [] } = useLimits()
  const [asked, setAsked] = useState<'code' | 'disable' | 'remove'>()
  const [error, setError] = useState<unknown>()
  // What is chosen, until the server has it.
  const [chosen, setChosen] = useState<Partial<ChangePerson>>({})
  const { team, is_admin } = { team: person.team, is_admin: person.is_admin, ...chosen }
  const last = useEntries({ who: person.name, action: 'user.sign-in,user.redeem-code' }, 1)?.[0]
  const path = address(['people', person.name])
  const change = async (change: Partial<ChangePerson>) => {
    await ask('PATCH', path, change)
    await refresh()
  }
  const attempt = async (changes: Partial<ChangePerson>) => {
    setError(undefined)
    setChosen(changes)
    await change(changes).catch(setError)
    setChosen({})
  }
  const remove = async () => {
    await ask('DELETE', path)
    go(closes)
    refresh()
  }
  const close = () => setAsked(undefined)
  const uses = limitsFor(person.name, limits, person.on)
  const followed = teams.find(({ name }) => name === person.team)?.group
  return (
    <Panel title={person.name} className="side" closes={closes}>
      <div className="actions">
        <Button disabled={!person.is_enabled} onClick={() => setAsked('code')}>
          New code…
        </Button>
        {person.is_enabled ? (
          <Button onClick={() => setAsked('disable')}>Disable…</Button>
        ) : (
          <Button onClick={() => attempt({ is_enabled: true })}>Enable</Button>
        )}
        <Button
          disabled={person.on.length > 0}
          title={person.on.length > 0 ? 'A person can be removed once they have no bays' : undefined}
          onClick={() => setAsked('remove')}
        >
          {person.on.length > 0 ? 'Remove' : 'Remove…'}
        </Button>
      </div>
      <div className="form">
        <Select
          label="Team"
          value={team ?? ''}
          hint={followed && `Follows the group ${followed} at ${provider}.`}
          onChange={(event) => attempt({ team: event.target.value || null })}
        >
          <option value="">None</option>
          {teams.map(({ name }) => (
            <option key={name}>{name}</option>
          ))}
        </Select>
        <Check checked={is_admin ?? false} onChange={(event) => attempt({ is_admin: event.target.checked })}>
          Administrator
        </Check>
        <Failed error={error} />
      </div>
      {uses && (
        <Section title="Use of limits">
          <Uses of={uses} />
          <Link href={address(['limits', 'person', person.name])}>Edit limits</Link>
        </Section>
      )}
      {person.on.length > 0 && (
        <Section title="Bays">
          <div className="each">
            {person.on.map((bay) => (
              <Link key={bay.name} href={address(['bays', bay.owner, bay.name])} title={fullName(bay)}>
                <BayName owner={bay.owner} name={bay.name} status={bay.status} />
                <span className="last mute">{bay.host}</span>
              </Link>
            ))}
          </div>
        </Section>
      )}
      <Section title="Sign-in">
        <Pairs
          of={[
            ['Method', method(person, provider) ?? 'Code not used yet'],
            ['Last sign-in', last ? moment(last.time) : 'None'],
          ]}
        />
      </Section>
      {asked === 'code' && <NewCode name={person.name} onClose={close} />}
      {asked === 'disable' && (
        <Dialog title={`Disable ${person.name}`} onClose={close} action={() => change({ is_enabled: false })} submit="Disable" danger>
          <p>
            {person.name} is signed out everywhere and cannot sign in until the account is enabled again. {person.on.length > 0 && 'Bays are kept, and those that are running continue to run.'}
          </p>
          {person.name === me.name && <p className="warn">This is your own account.</p>}
        </Dialog>
      )}
      {asked === 'remove' && (
        <Dialog title={`Remove ${person.name}`} onClose={close} action={remove} submit="Remove" danger>
          <p>This deletes the account, with its backups and limits. The audit log keeps its entries.</p>
        </Dialog>
      )}
    </Panel>
  )
}

function CodeDialog({ name, code, onClose }: { name: string; code: Code; onClose: () => void }) {
  const { data: ways } = useWays()
  const text = code.code.toUpperCase()
  const command = `hangar login ${location.origin} --code ${text}`
  return (
    <Dialog title={`Code for ${name}`} onClose={onClose} wide>
      <p>
        {name} can {ways?.has_passwords === false ? 'sign in' : 'choose a password'} with this code. It works once, until{' '}
        {moment(code.expires).replace(',', ' at')}.
      </p>
      <Command text={text} />
      <div className="lines">
        <span className="mute">Command, for a terminal</span>
        <Command text={ways?.has_passwords === false ? `${command} --link` : command} />
      </div>
      <p className="mute">The code is not shown again.</p>
    </Dialog>
  )
}

function NewCode({ name, onClose }: { name: string; onClose: () => void }) {
  const { data: ways } = useWays()
  const [code, setCode] = useState<Code>()
  if (code) return <CodeDialog key="code" name={name} code={code} onClose={onClose} />
  const create = async () => {
    setCode(await ask<Code>('POST', address(['people', name, 'code'])))
    refresh()
    return false as const
  }
  return (
    <Dialog key="ask" title={`New code for ${name}`} onClose={onClose} action={create} submit="Create code">
      <p>
        {ways?.has_passwords === false
          ? `${name} can link a company account with the code.`
          : `${name} can choose a new password with the code. The current one works until then.`}{' '}
        An earlier code no longer works.
      </p>
    </Dialog>
  )
}

function AddPerson({ teams, team: first, onClose }: { teams: Team[]; team?: string; onClose: () => void }) {
  const [name, setName] = useState('')
  const [team, setTeam] = useState(first ?? '')
  const [is_admin, setAdmin] = useState(false)
  const [code, setCode] = useState<Code>()
  if (code) return <CodeDialog key="code" name={name} code={code} onClose={onClose} />
  const add = async () => {
    const code = await ask<Code>('POST', '/people', { name, is_admin })
    try {
      if (team) await ask('PATCH', address(['people', name]), { team })
    } finally {
      // It can't be had again.
      setCode(code)
      refresh()
    }
    return false as const
  }
  return (
    <Dialog key="ask" title="Add person" onClose={onClose} action={add} submit="Add">
      <Field
        label="Name"
        required
        autoFocus
        autoComplete="off"
        maxLength={32}
        pattern="[a-z][a-z0-9_\-]*"
        title="Lowercase letters, digits, hyphens and underscores. The first character is a letter."
        hint="Lowercase letters, digits, hyphens and underscores. It is also the name of their user in bays."
        value={name}
        onChange={(event) => setName(event.target.value)}
      />
      {teams.length > 0 && (
        <Select label="Team" value={team} onChange={(event) => setTeam(event.target.value)}>
          <option value="">None</option>
          {teams.map(({ name }) => (
            <option key={name}>{name}</option>
          ))}
        </Select>
      )}
      <Check checked={is_admin} onChange={(event) => setAdmin(event.target.checked)}>
        Administrator
      </Check>
    </Dialog>
  )
}

/** A new team, or one that is there. */
function EditTeam({ team, onClose }: { team?: Team; onClose: () => void }) {
  const { data: ways } = useWays()
  const [name, setName] = useState('')
  const [group, setGroup] = useState(team?.group ?? '')
  const save = async () => {
    if (team) await ask('PATCH', address(['teams', team.name]), { group: group.trim() || null })
    else await ask('POST', '/teams', { name, group: group.trim() || null })
    refresh()
    if (!team) {
      go(address(['people'], { team: name }), true)
      return false as const
    }
  }
  const remove = async () => {
    await ask('DELETE', address(['teams', team!.name]))
    refresh()
    go('/people', true)
  }
  return (
    <Dialog
      title={team ? `Edit ${team.name}` : 'Add team'}
      onClose={onClose}
      action={save}
      submit={team ? 'Save' : 'Add'}
      other={team && { name: 'Remove team', action: remove }}
    >
      {!team && (
        <Field
          label="Name"
          required
          autoFocus
          maxLength={60}
          pattern="[A-Za-z0-9._\-]+"
          title="Letters, digits, hyphens, underscores and full stops."
          hint="Letters, digits, hyphens, underscores and full stops."
          value={name}
          onChange={(event) => setName(event.target.value)}
        />
      )}
      {ways?.provider || team?.group ? (
        <Field
          label={`Group at ${ways?.provider ?? 'the provider'}`}
          hint="Optional. The people of the group are in the team once they next sign in."
          value={group}
          onChange={(event) => setGroup(event.target.value)}
        />
      ) : (
        team && <p>People stay without a team when it is removed. The limits of the team no longer apply.</p>
      )}
    </Dialog>
  )
}
