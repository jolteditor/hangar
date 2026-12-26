/** Bays: everyone's for administrators, and otherwise the person's own. */
import { useMemo, useState } from 'react'
import { backUp, begin, CreateBay, DeleteBay, FirstBay, MoveBays, RebuildBay, ResizeBay, stop, suspend } from '../bays.tsx'
import { useAbout, useBackups, useBays, useEntries, useEnvironments, useHosts, useOwnLimits, useTeams } from '../data.ts'
import {
  action,
  ago,
  clock,
  count,
  dayOf,
  details,
  fullDate,
  fullName,
  isRunning,
  lacksBackup,
  moment,
  part,
  runs,
  size,
  typeOf,
} from '../format.ts'
import { Add, Bar, BayName, Button, Command, Failed, Filter, Missing, Pairs, Panel, Section, State, Table, Tree, Use, Who, type Column } from '../kit.tsx'
import { address, go, Link, usePlace } from '../route.tsx'
import type { LimitsOf, OwnedBay, Person } from '../types.ts'
import { useWork, useWorkOn, type Work } from '../work.ts'

/** A bay, or one that is being created. */
interface Row {
  id: string
  owner: string
  name: string
  template: string
  bay?: OwnedBay
  work?: Work
}

function MemoryCell({ bay, work }: Row, width: number) {
  if (work) return <span className="mute">{work.verb}…</span>
  if (!bay?.size) return null
  if (bay.used.memory === null) return (
      <span className="amount mute" style={{ paddingLeft: width + 8 }}>
        {size(bay.size.memory)}
      </span>
    )
  return (
    <span className="amount">
      <Bar part={bay.used.memory / bay.size.memory} width={width} />
      <span className="number">{part(bay.used.memory, bay.size.memory)}</span>
    </span>
  )
}

/** Of all that the bay has. */
const processors = (bay: OwnedBay | undefined) =>
  bay?.size && bay.used.processors !== null ? Math.min(bay.used.processors / bay.size.processors, 1) : null
const percent = (part: number | null) => (part === null ? '' : `${Math.round(part * 100)}%`)

export function Bays({ me }: { me: Person }) {
  const { parts, query } = usePlace()
  const about = useAbout()
  const { data: bays, error } = useBays(me.is_admin)
  const { data: hosts = [] } = useHosts(me.is_admin)
  const { data: teams = [] } = useTeams(me.is_admin)
  const work = useWork()
  const [text, setText] = useState('')
  const [host, team, template] = ['host', 'team', 'template'].map((name) => query.get(name) ?? undefined)
  const chosen = parts.length === 3 ? `${parts[1]}/${parts[2]}` : undefined
  const bay = bays?.find((bay) => fullName(bay) === chosen)

  const all = useMemo<Row[]>(() => {
    const rows = (bays ?? []).map((bay): Row => {
      const id = fullName(bay)
      return { ...bay, id, bay, work: work.find((work) => work.about === id && work.error === undefined) }
    })
    const created = work
      .filter((work) => work.template !== undefined && work.error === undefined && !rows.some(({ id }) => id === work.about))
      .map((work): Row => {
        const [owner, name] = work.about.split('/')
        return { id: work.about, owner, name, template: work.template!, work }
      })
    return [...rows, ...created]
  }, [bays, work])
  const members = teams.find(({ name }) => name === team)?.people ?? []
  const rows = all.filter(
    (row) =>
      (!host || row.bay?.host === host) &&
      (!team || members.includes(row.owner)) &&
      (!template || row.template === template) &&
      (!text || [row.id, row.template, row.bay?.host].some((value) => value?.includes(text.trim().toLowerCase()))),
  )
  const filter = { host, team, template }

  const possible: Column<Row>[] = [
    {
      name: 'Bay',
      width: me.is_admin ? 25 : 24,
      by: (row) => row.id,
      cell: ({ owner, name, bay, work }) =>
        bay && !work ? (
          <BayName owner={me.is_admin ? owner : undefined} name={name} status={bay.status} />
        ) : (
          <span className="bay-name">
            <span className="spinner" />
            <span>
              {me.is_admin && <span className="mute">{owner}/</span>}
              <strong>{name}</strong>
            </span>
          </span>
        ),
    },
    { name: 'Host', width: 11, by: (row) => row.bay?.host ?? null, cell: (row) => row.bay?.host },
    { name: 'Template', width: me.is_admin ? 12 : 16, by: (row) => row.template, cell: (row) => <span title={row.template}>{short(row.template)}</span> },
    { name: 'Memory', width: me.is_admin ? 21 : 26, by: (row) => row.bay?.used.memory ?? null, cell: (row) => MemoryCell(row, me.is_admin ? 56 : 72) },
    { name: 'Processor', width: 11, right: true, by: (row) => processors(row.bay), cell: (row) => percent(processors(row.bay)) },
    { name: 'Disk', width: me.is_admin ? 8 : 10, right: true, by: (row) => row.bay?.used.disk ?? null, cell: ({ bay }) => bay?.used.disk != null && size(bay.used.disk) },
    {
      name: 'Backup',
      width: 12,
      by: (row) => row.bay?.backup ?? null,
      cell: ({ bay }) =>
        bay && (
          <span className={about?.backups && lacksBackup(bay, about.backups.every) ? 'warn' : 'mute'} title={bay.backup === null ? '' : moment(bay.backup)}>
            {bay.backup === null ? 'None' : ago(bay.backup)}
          </span>
        ),
    },
  ]
  const columns = possible.filter(({ name }) => (me.is_admin || name !== 'Host') && (about?.backups || name !== 'Backup'))

  if (error && !bays) return <Panel title="Bays" className="fill"><div className="text"><Failed error={error} /></div></Panel>
  const isFirst = !me.is_admin && bays?.length === 0 && all.length === 0
  const tools = (
    <>
      <Add href={address(parts.length ? parts : ['bays'], { ...filter, new: 'bay' })}>New bay</Add>
      {me.is_admin && <Filter label="Filter bays" value={text} onChange={setText} />}
    </>
  )
  const title = host ?? team ?? template ?? (me.is_admin ? 'All bays' : 'Bays')
  return (
    <>
      {me.is_admin && <Browse bays={bays ?? []} hosts={hosts.map(({ name }) => name)} teams={teams} chosen={address(['bays'], filter)} />}
      <main className="center">
        <Panel title={isFirst ? 'Bays' : title} className="fill" tools={isFirst ? undefined : tools}>
          {isFirst ? (
            <FirstBay me={me} />
          ) : (
            bays && (
              <Table
                label="Bays"
                columns={columns}
                rows={rows}
                id={(row) => row.id}
                href={(row) => address(['bays', row.owner, row.name], filter)}
                chosen={chosen}
                least={me.is_admin ? 720 : 640}
                empty={
                  all.length ? (
                    'No bay matches the filter.'
                  ) : hosts.length ? (
                    'There are no bays.'
                  ) : (
                    <>
                      There are no hosts for bays. <Link href="/hosts?new=host">Add a host</Link>
                    </>
                  )
                }
              />
            )
          )}
        </Panel>
        {me.is_admin ? <Newest /> : <OwnLimitsPanel />}
      </main>
      {bay && <BayPanel key={chosen} bay={bay} me={me} closes={address(['bays'], filter)} />}
      {chosen && bays && !all.some((row) => row.id === chosen) && <Missing kind="bay" name={chosen} closes={address(['bays'], filter)} />}
      {query.has('new') && <CreateBay me={me} onClose={() => go(address(parts, filter), true)} />}
    </>
  )
}

/** Without the registry and the folders of an image. */
const short = (template: string) => template.split('/').pop()!

function Browse({ bays, hosts, teams, chosen }: { bays: OwnedBay[]; hosts: string[]; teams: { name: string; people: string[] }[]; chosen: string }) {
  const by = (what: 'host' | 'team' | 'template', name: string, count: number, icon: 'hosts' | 'people' | 'templates') => ({
    name: short(name),
    href: address(['bays'], { [what]: name }),
    note: count,
    icon,
  })
  const templates = [...new Set(bays.map((bay) => bay.template))]
  const from = (template: string) => bays.filter((bay) => bay.template === template).length
  templates.sort((one, other) => from(other) - from(one) || one.localeCompare(other))
  const groups = [
    { name: 'Hosts', href: '', leaves: hosts.map((host) => by('host', host, bays.filter((bay) => bay.host === host).length, 'hosts')) },
    {
      name: 'Teams',
      href: '',
      leaves: teams.map(({ name, people }) => by('team', name, bays.filter((bay) => people.includes(bay.owner)).length, 'people')),
    },
    { name: 'Templates', href: '', leaves: templates.map((template) => by('template', template, from(template), 'templates')) },
  ]
  return (
    <Tree
      title="Browse"
      chosen={chosen}
      of={[{ name: 'All bays', href: '/bays', note: bays.length }, ...groups.filter((group) => group.leaves.length)]}
    />
  )
}

function Newest() {
  const entries = useEntries({}, 5) ?? []
  return (
    <Panel title="Audit log" className="few" tools={<Link href="/log">Show all</Link>}>
      <div className="scroll">
        <table aria-label="Newest entries of the audit log" style={{ minWidth: 640 }}>
          <tbody>
            {entries.map((entry) => (
              <tr key={entry.id}>
                <td className="mute mono" style={{ width: '7%' }} title={moment(entry.time)}>
                  {clock(entry.time)}
                </td>
                <td style={{ width: '9%' }}>
                  <Who entry={entry} />
                </td>
                <td style={{ width: '20%' }}>{action(entry.action)}</td>
                <td style={{ width: '20%' }}>{entry.about !== entry.who && entry.about}</td>
                <td className="mute">{details(entry.action, entry.details)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </Panel>
  )
}

/** How much of these limits is used. */
export function Uses({ of: { limits, used } }: { of: LimitsOf }) {
  const one = (name: string, what: 'bays' | 'memory' | 'processors' | 'disk') => {
    const [limit, now] = [limits[what], used?.[what] ?? 0]
    const isSize = what === 'memory' || what === 'disk'
    const text = limit === null ? (isSize ? size(now) : String(now)) : isSize ? part(now, limit) : `${now} of ${limit}`
    return <Use key={name} name={name} text={text} part={limit === null ? null : limit === 0 ? 1 : now / limit} />
  }
  return (
    <>
      {one('Bays', 'bays')}
      {one('Memory', 'memory')}
      {one('Processors', 'processors')}
      {one('Disk', 'disk')}
    </>
  )
}

function OwnLimitsPanel() {
  const limits = useOwnLimits()
  if (!limits) return null
  const { person, team } = limits
  const hasSome = ({ limits }: LimitsOf) => [limits.bays, limits.memory, limits.processors, limits.disk].some((limit) => limit !== null)
  return (
    <>
      <Panel title="Limits">
        <div className="own-limits">
          <Uses of={person} />
        </div>
      </Panel>
      {team && hasSome(team) && (
        <Panel title={`Limits of the team ${(team.whom as { team: string }).team}`}>
          <div className="own-limits">
            <Uses of={team} />
          </div>
        </Panel>
      )}
    </>
  )
}

type Asked = 'resize' | 'rebuild' | 'delete' | 'move'

function BayPanel({ bay, me, closes }: { bay: OwnedBay; me: Person; closes: string }) {
  const about = useAbout()
  const work = useWorkOn(fullName(bay))
  const { data: hosts = [] } = useHosts(me.is_admin)
  const { data: teams = [] } = useTeams(me.is_admin)
  const { data: backups = [] } = useBackups(me.is_admin)
  const [asked, setAsked] = useState<Asked>()
  const [error, setError] = useState<unknown>()
  const isOwn = bay.owner === me.name
  const isBusy = !!work || bay.status === 'unavailable'
  const kept = backups.filter((backup) => backup.owner === bay.owner && backup.bay === bay.name).reverse()
  const run = (action: typeof stop) => () => {
    setError(undefined)
    action(bay, me).catch(setError)
  }
  const ask = (what: Asked) => () => setAsked(what)
  const close = () => setAsked(undefined)
  const link = (name: string, what: Asked) =>
    isOwn && (
      <button type="button" disabled={isBusy} onClick={ask(what)}>
        {name}
      </button>
    )

  const used = processors(bay)
  const uses = bay.size && (
    <>
      <Use
        name="Memory"
        text={bay.used.memory === null ? size(bay.size.memory) : part(bay.used.memory, bay.size.memory)}
        part={bay.used.memory === null ? null : bay.used.memory / bay.size.memory}
      />
      <Use name="Processor" text={used === null ? count(bay.size.processors, 'processor') : `${percent(used)} of ${bay.size.processors}`} part={used} />
      {(bay.size.disk !== null || bay.used.disk !== null) && (
        <Use
          name="Disk"
          text={bay.used.disk === null ? size(bay.size.disk!) : bay.size.disk === null ? size(bay.used.disk) : part(bay.used.disk, bay.size.disk)}
          part={bay.used.disk === null || bay.size.disk === null ? null : bay.used.disk / bay.size.disk}
        />
      )}
    </>
  )
  const team = teams.find(({ people }) => people.includes(bay.owner))?.name
  const facts: [string, string][] = me.is_admin
    ? [
        ['Owner', team ? `${bay.owner}, ${team}` : bay.owner],
        ['Host', bay.host],
        ['Template', bay.template],
        ['Type', typeOf(bay)],
        ['Created', fullDate(bay.created)],
      ]
    : [
        ['Template', bay.template],
        ['Created', fullDate(bay.created)],
      ]

  return (
    <Panel title={<BayName owner={me.is_admin ? bay.owner : undefined} name={bay.name} status={bay.status} />} className="side" closes={closes}>
      <div className="actions">
        {isOwn && (bay.status === 'stopped' || bay.status === 'suspended') && (
          <Button disabled={isBusy} onClick={run(begin)}>
            {bay.status === 'suspended' ? 'Resume' : 'Start'}
          </Button>
        )}
        {isOwn && bay.can_be_suspended && isRunning(bay) && (
          <Button disabled={isBusy} onClick={run(suspend)}>
            Suspend
          </Button>
        )}
        {!(isOwn && bay.status === 'stopped') && (
          <Button disabled={isBusy || bay.status === 'stopped'} onClick={run(stop)}>
            Stop
          </Button>
        )}
        {isOwn && about?.backups && (
          <Button disabled={isBusy} onClick={run(backUp)}>
            Back up
          </Button>
        )}
        {me.is_admin && (
          <Button disabled={isBusy || hosts.length < 2} title={hosts.length < 2 ? 'There is no other host' : undefined} onClick={ask('move')}>
            Move…
          </Button>
        )}
        <Button disabled={!!work} onClick={ask('delete')}>
          Delete…
        </Button>
      </div>
      {work ? (
        <p className="about row">
          <span className="spinner" />
          <span>
            {work.verb}
            {work.progress ? `: ${work.progress}` : '…'}
          </span>
        </p>
      ) : (
        bay.status === 'unavailable' && <p className="about warn">The bay cannot be reached, as its host is not connected.</p>
      )}
      {!!error && (
        <div className="about">
          <Failed error={error} />
        </div>
      )}
      {uses && (
        <Section title={isOwn ? 'Size' : 'Use'} link={link('Resize…', 'resize')}>
          {uses}
        </Section>
      )}
      <Section title={me.is_admin ? 'Details' : 'System'} link={link('Rebuild…', 'rebuild')}>
        <Pairs of={facts} />
      </Section>
      {(about?.backups || kept.length > 0) && (
        <Section
          title="Backups"
          link={kept.length > 0 && <Link href={address(['backups'], { bay: fullName(bay), all: '1' })}>Show all</Link>}
        >
          {!kept.length ? (
            <p className="mute">None</p>
          ) : me.is_admin ? (
            <div className="each">
              {kept.slice(0, 3).map((backup) => (
                <div key={backup.id}>
                  <span>{moment(backup.created)}</span>
                  <span className="last mute">{backup.size !== null && size(backup.size)}</span>
                  <Link href={address(['backups', backup.id], { all: '1' })}>Restore</Link>
                </div>
              ))}
            </div>
          ) : (
            <Pairs
              of={[
                ['Newest', `${dayOf(kept[0].created)}, ${clock(kept[0].created)}`],
                ['Kept', String(kept.length)],
              ]}
            />
          )}
        </Section>
      )}
      {isOwn && <Environments bay={bay} />}
      {asked === 'resize' && <ResizeBay bay={bay} me={me} onClose={close} />}
      {asked === 'rebuild' && <RebuildBay bay={bay} me={me} onClose={close} />}
      {asked === 'delete' && <DeleteBay bay={bay} me={me} backups={kept.length} onClose={close} />}
      {asked === 'move' && <MoveBays bays={[bay]} onClose={close} />}
    </Panel>
  )
}

function Environments({ bay }: { bay: OwnedBay }) {
  const all = useEnvironments()?.filter((environment) => environment.bay === bay.name)
  if (!all) return null
  const first = all.find(runs) ?? all[0]
  return (
    <>
      <Section title="Environments">
        {all.length ? (
          <div className="each">
            {all.map((environment) => (
              <div key={environment.name}>
                <State of={environment.status} />
                <strong>{environment.name}</strong>
                <span className="last mono mute">{environment.folder}</span>
              </div>
            ))}
          </div>
        ) : (
          <p className="mute">None</p>
        )}
      </Section>
      {first ? (
        <Section title="Open a terminal">
          <Command text={`hangar shell ${first.name} --bay ${bay.name}`} />
        </Section>
      ) : (
        <Section title="Create an environment">
          <Command text={`hangar create main --bay ${bay.name}`} />
        </Section>
      )}
    </>
  )
}
