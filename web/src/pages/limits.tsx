/** What people and teams may use. For administrators. */
import { useState } from 'react'
import { ask } from '../api.ts'
import { refresh, useBays, useEntries, useLimits, usePeople, useTeams } from '../data.ts'
import { clock, count, dayOf, details, duration, fullName, GB, size, taken } from '../format.ts'
import { Bar, BayName, Button, Failed, Panel, Section, Tree, type Leaf } from '../kit.tsx'
import { address, Link, usePlace } from '../route.tsx'
import type { BayLimits, LimitsOf, OwnedBay, Team, Whom } from '../types.ts'

type What = keyof BayLimits

const ROWS: { what: What; name: string; hint: string; unit: string; one: number; written: (amount: number) => string }[] = [
  { what: 'bays', name: 'Bays', hint: 'Number of bays, running or stopped', unit: '', one: 1, written: String },
  { what: 'memory', name: 'Memory', hint: 'Of all bays together', unit: 'GB', one: GB, written: size },
  { what: 'processors', name: 'Processors', hint: 'Of all bays together', unit: '', one: 1, written: String },
  { what: 'disk', name: 'Disk', hint: 'Of all bays together', unit: 'GB', one: GB, written: size },
  {
    what: 'unused',
    name: 'Suspend unused bays after',
    hint: 'Bays with no connections and little processor use. Stopped where they cannot be suspended.',
    unit: 'hours',
    one: 3600,
    written: duration,
  },
]

const NONE: BayLimits = { bays: null, memory: null, processors: null, disk: null, unused: null }
const hasSome = (limits?: BayLimits) => !!limits && Object.values(limits).some((limit) => limit !== null)
const isFor = (whom: Whom) => (other: LimitsOf) => JSON.stringify(other.whom) === JSON.stringify(whom)

export function Limits() {
  const { parts } = usePlace()
  const { data: limits, error } = useLimits()
  const { data: teams = [] } = useTeams()
  const { data: people = [] } = usePeople()
  const { data: bays = [] } = useBays(true)
  const [, kind, name] = parts
  const whom: Whom = kind === 'team' ? { team: name } : kind === 'person' ? { person: name } : 'everyone'
  const isKnown = whom === 'everyone' || (kind === 'team' ? teams : people).some((one) => one.name === name)
  const leaf = (whom: Whom, name: string, href: string): Leaf => ({
    name,
    href,
    icon: 'people',
    note: hasSome(limits?.find(isFor(whom))?.limits) && 'Own',
  })
  return (
    <>
      <Tree
        title="Limits"
        chosen={address(parts)}
        of={[
          { name: 'Everyone', href: '/limits' },
          { name: 'Teams', href: '', leaves: teams.map(({ name }) => leaf({ team: name }, name, address(['limits', 'team', name]))) },
          { name: 'People', href: '', leaves: people.map(({ name }) => leaf({ person: name }, name, address(['limits', 'person', name]))) },
        ].filter(({ leaves }) => leaves?.length !== 0)}
      />
      {limits && isKnown ? (
        <Edit
          key={address(parts)}
          whom={whom}
          all={limits}
          team={kind === 'person' ? teams.find(({ people }) => people.includes(name)) : undefined}
          bays={
            kind === 'person'
              ? bays.filter(({ owner }) => owner === name)
              : kind === 'team'
                ? bays.filter(({ owner }) => teams.find((team) => team.name === name)?.people.includes(owner))
                : []
          }
        />
      ) : (
        <main className="center">
          <Panel title="Limits" className="fill">
            <div className="text">{error ? <Failed error={error} /> : limits && 'There is nobody with this name.'}</div>
          </Panel>
        </main>
      )}
    </>
  )
}

interface EditProps {
  whom: Whom
  all: LimitsOf[]
  /** The person's. */
  team?: Team
  bays: OwnedBay[]
}

function Edit({ whom, all, team, bays }: EditProps) {
  const [typed, setTyped] = useState<Partial<Record<What, string>>>({})
  const [error, setError] = useState<unknown>()
  const [isBusy, setBusy] = useState(false)
  const everyone = all.find(isFor('everyone'))?.limits ?? NONE
  const own = all.find(isFor(whom))?.limits ?? NONE
  const ofTeam = team && all.find(isFor({ team: team.name }))?.limits
  const isPerson = typeof whom === 'object' && 'person' in whom
  const name = typeof whom === 'object' ? ('person' in whom ? whom.person : whom.team) : 'Everyone'
  const used = whom === 'everyone' ? null : taken(bays)

  /** What applies to people who have none of their own, and whose it is. */
  const inherited = (what: What): [number | null, string] => {
    if (!isPerson) return [null, '']
    return what === 'unused' && ofTeam?.unused != null ? [ofTeam.unused, team!.name] : [everyone[what], 'Everyone']
  }
  const changes = ROWS.flatMap(({ what, one, written }) => {
    const text = typed[what]
    if (text === undefined) return []
    const to = text.trim() === '' ? null : Math.round(Number(text) * one)
    if (to === own[what]) return []
    const say = (amount: number | null) => (amount === null ? 'no limit' : written(amount))
    const [other] = inherited(what)
    return [{ what, to, text: `${say(own[what] ?? other)} to ${say(to ?? other)}` }]
  })
  const save = async () => {
    setBusy(true)
    setError(undefined)
    try {
      await ask('PATCH', '/limits', { whom, ...Object.fromEntries(changes.map(({ what, to }) => [what, to])) })
      refresh()
      setTyped({})
    } catch (error) {
      setError(error)
    }
    setBusy(false)
  }

  return (
    <>
      <main className="center">
        <Panel
          className="fill"
          title={name}
          tools={team && <span className="mute">{team.name} team</span>}
        >
          <form
            className="limits"
            onSubmit={(event) => {
              event.preventDefault()
              if (changes.length && !isBusy) void save()
            }}
          >
            <div className="scroll">
              <table aria-label={`Limits of ${name}`} style={{ minWidth: 680 }}>
                <thead>
                  <tr>
                    <th scope="col">Limit</th>
                    <th scope="col">Value</th>
                    <th scope="col">Source</th>
                    <th scope="col">{used && 'In use'}</th>
                  </tr>
                </thead>
                <tbody>
                  {ROWS.map(({ what, name, hint, unit, one, written }) => {
                    const change = changes.find((change) => change.what === what)
                    const now = change ? change.to : own[what]
                    const [other, from] = inherited(what)
                    const limit = now ?? other
                    const inUse = what !== 'unused' && used ? used[what]! : null
                    const shown = (amount: number | null) => (amount === null ? '' : String(Math.round((amount / one) * 100) / 100))
                    return (
                      <tr key={what}>
                        <th scope="row">
                          <label htmlFor={`limit-${what}`}>{name}</label>
                          <br />
                          <span className="hint">{hint}</span>
                        </th>
                        <td>
                          <span className="row">
                            <input
                              id={`limit-${what}`}
                              type="number"
                              min={what === 'unused' ? 0.25 : 0}
                              step={what === 'bays' || what === 'processors' ? 1 : 'any'}
                              placeholder={other === null ? 'None' : shown(other)}
                              className={change ? 'changed' : ''}
                              value={typed[what] ?? shown(own[what])}
                              onChange={(event) => setTyped({ ...typed, [what]: event.target.value })}
                            />
                            <span className="mute">{unit}</span>
                          </span>
                        </td>
                        <td>
                          {now !== null ? (
                            <>
                              <strong>
                                {isPerson ? 'Own limit' : 'Set here'}
                                {change && ', not saved'}
                              </strong>
                              {!change && (
                                <button type="button" className="link" onClick={() => setTyped({ ...typed, [what]: '' })}>
                                  {isPerson ? `Reset to ${other === null ? 'no limit' : written(other)}` : 'Remove limit'}
                                </button>
                              )}
                            </>
                          ) : (
                            <span className="mute">
                              {other === null ? 'No limit' : `From ${from}`}
                              {change && ', not saved'}
                            </span>
                          )}
                        </td>
                        <td>
                          {inUse !== null && (
                            <span className="amount">
                              {limit !== null && <Bar part={limit ? inUse / limit : 1} width={96} />}
                              <span className="number">{limit === null ? `${shown(inUse)} ${unit}` : `${shown(inUse)} of ${shown(limit)}`}</span>
                            </span>
                          )}
                        </td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
            <p className="text">
              {whom === 'everyone'
                ? 'These apply to each person without limits of their own. '
                : isPerson
                  ? ''
                  : 'These apply to all bays of the team together, in addition to the limits of each person. '}
              Existing bays keep what they have when a limit is lowered. New bays and larger sizes are refused.
            </p>
            {!!error && (
              <div className="text">
                <Failed error={error} />
              </div>
            )}
            {changes.length > 0 && (
              <footer className="changes">
                <span>{changes.map(({ what, text }) => `${ROWS.find((row) => row.what === what)!.name}: ${text}`).join(', ')}</span>
                <Button disabled={isBusy} onClick={() => setTyped({})}>
                  Discard
                </Button>
                <Button type="submit" look="main" disabled={isBusy}>
                  Save
                </Button>
              </footer>
            )}
          </form>
        </Panel>
      </main>
      <Aside whom={whom} name={name} bays={bays} />
    </>
  )
}

function Aside({ whom, name, bays }: { whom: Whom; name: string; bays: OwnedBay[] }) {
  const isTeam = typeof whom === 'object' && 'team' in whom
  const about = whom === 'everyone' ? 'everyone' : name
  const entries = useEntries({ about, action: isTeam ? 'team.limit' : 'user.limit' }, 5) ?? []
  const earlier = (
    <div className="each earlier">
      {entries.map((entry) => (
        <div key={entry.id}>
          <span>
            {details(entry.action, entry.details)}
            <br />
            <span className="mute">
              {entry.who ?? 'Server'}, {dayOf(entry.time).replace(/^(To|Yester)day$/, (day) => day.toLowerCase())}, {clock(entry.time)}
            </span>
          </span>
        </div>
      ))}
      {!entries.length && <span className="mute">None</span>}
    </div>
  )
  if (whom === 'everyone') {
    return (
      <Panel title="Earlier changes" className="side">
        <div className="form">{earlier}</div>
      </Panel>
    )
  }
  return (
    <Panel title={`Bays of ${name}`} className="side">
      <div className="form each">
        {bays.map((bay) => (
          <Link key={fullName(bay)} href={address(['bays', bay.owner, bay.name])}>
            <BayName owner={isTeam ? bay.owner : undefined} name={bay.name} status={bay.status} />
            <span className="mute">{bay.host}</span>
            <span className="last number">{bay.size && size(bay.size.memory)}</span>
          </Link>
        ))}
        {!bays.length && <span className="mute">{count(0, 'bay')}</span>}
      </div>
      <Section title="Earlier changes">{earlier}</Section>
    </Panel>
  )
}
