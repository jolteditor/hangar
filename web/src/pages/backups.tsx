/** Backups, and bays that are made from them. */
import { useState } from 'react'
import { useAbout, useBackups, useBays, useLimits, useOwnLimits, usePeople } from '../data.ts'
import { clock, count, fullDate, fullName, moment, part, size, taken } from '../format.ts'
import { Button, Check, Dialog, Failed, Field, Filter, Missing, Pairs, Panel, Section, Table, Tree, Use, type Column } from '../kit.tsx'
import { address, go, usePlace } from '../route.tsx'
import type { Backup, LimitsOf, Person } from '../types.ts'
import { start } from '../work.ts'
import { limitsFor } from './people.tsx'

interface Row extends Backup {
  /** Of its bay, as among everyone's. */
  of: string
  isDeleted: boolean
}

export function Backups({ me }: { me: Person }) {
  const { parts, query } = usePlace()
  const about = useAbout()
  const { data: backups, error } = useBackups(me.is_admin)
  const { data: bays } = useBays(me.is_admin)
  const [text, setText] = useState('')
  const [person, bay, only, all] = ['person', 'bay', 'only', 'all'].map((name) => query.get(name) ?? undefined)
  const filter = { person, bay, only }
  const known = new Set(bays?.map(fullName))
  const rows = (backups ?? [])
    .map((backup): Row => {
      const of = `${backup.owner}/${backup.bay}`
      return { ...backup, of, isDeleted: bays !== undefined && !known.has(of) }
    })
    .reverse()
  const newest = new Set(rows.filter((row, index) => rows.findIndex((other) => other.of === row.of) === index).map((row) => row.id))
  const shown = rows.filter(
    (row) =>
      (!person || row.owner === person) &&
      (!bay || row.of === bay) &&
      (only !== 'deleted' || row.isDeleted) &&
      (all || newest.has(row.id)) &&
      (!text || row.of.includes(text.trim().toLowerCase()) || row.template.includes(text.trim().toLowerCase())),
  )
  const chosen = parts[1]
  const backup = rows.find((row) => row.id === chosen)
  const name = (row: Row) => (me.is_admin ? row.of : row.bay)
  const columns: Column<Row>[] = [
    { name: 'Created', width: 22, by: (row) => row.created, cell: (row) => moment(row.created) },
    {
      name: 'Bay',
      width: 28,
      by: name,
      cell: (row) => (
        <span>
          {me.is_admin && <span className="mute">{row.owner}/</span>}
          <strong>{row.bay}</strong>
        </span>
      ),
    },
    { name: 'State', width: 16, cell: (row) => row.isDeleted && <span className="mute">Bay deleted</span> },
    { name: 'Template', width: 18, by: (row) => row.template, cell: (row) => <span title={row.template}>{row.template.split('/').pop()}</span> },
    { name: 'Size', width: 16, right: true, by: (row) => row.size, cell: (row) => row.size !== null && size(row.size) },
  ]
  const deleted = new Set(rows.filter((row) => row.isDeleted).map((row) => row.of)).size
  const groups = me.is_admin
    ? {
        name: 'People',
        leaves: [...new Set(rows.map((row) => row.owner))].sort().map((name) => ({ name, href: address(['backups'], { person: name }), icon: 'people' as const })),
      }
    : {
        name: 'Bays',
        leaves: [...new Set(rows.map((row) => row.of))]
          .sort()
          .map((of) => ({ name: of.split('/')[1], href: address(['backups'], { bay: of }), icon: 'bays' as const })),
      }
  const rules = about?.backups
  return (
    <>
      <Tree
        title="Backups"
        chosen={address(['backups'], filter)}
        of={[
          { name: 'All backups', href: '/backups' },
          ...(groups.leaves.length ? [{ ...groups, href: '' }] : []),
          { name: 'Deleted bays', href: '/backups?only=deleted', note: deleted },
        ]}
      />
      <main className="center">
        <Panel
          title={person ?? (bay && (me.is_admin ? bay : bay.split('/')[1])) ?? (only ? 'Deleted bays' : 'All backups')}
          className="fill"
          tools={
            <>
              <Check checked={!all} onChange={(event) => go(address(parts, { ...filter, all: event.target.checked ? undefined : '1' }), true)}>
                Newest of each bay
              </Check>
              <Filter label="Filter backups" value={text} onChange={setText} />
            </>
          }
        >
          <Failed error={error} />
          <Table
            label="Backups"
            columns={columns}
            rows={shown}
            id={(row) => row.id}
            href={(row) => address(['backups', row.id], { ...filter, all })}
            chosen={chosen}
            least={640}
            empty={backups && (rows.length ? 'No backup matches the filter.' : 'There are no backups.')}
          />
          {about && (
            <footer>
              {rules
                ? `Every ${rules.every === 1 ? 'hour' : `${rules.every} hours`}. The last ${rules.kept} of each bay are kept, and those of deleted bays for ${count(rules.kept_of_deleted, 'day')}.`
                : `This server does not back up bays.${me.is_admin ? ' To enable backups, set HANGAR_BACKUPS on the server.' : ''}`}
            </footer>
          )}
        </Panel>
      </main>
      {backup && <BackupPanel key={backup.id} backup={backup} me={me} closes={address(['backups'], { ...filter, all })} />}
      {chosen && backups && !backup && <Missing kind="backup" name="Backup" closes={address(['backups'], filter)} />}
    </>
  )
}

function BackupPanel({ backup, me, closes }: { backup: Row; me: Person; closes: string }) {
  const { data: bays = [] } = useBays(me.is_admin)
  const { data: people = [] } = usePeople(me.is_admin)
  const team = people.find((person) => person.name === backup.owner)?.team
  const [name, setName] = useState(backup.isDeleted ? backup.bay : `${backup.bay}-restored`)
  const [isAsked, setAsked] = useState(false)
  const [error, setError] = useState<unknown>()
  const isOwn = backup.owner === me.name
  const path = address([isOwn ? 'backups' : 'all-backups', backup.id])
  const isTaken = bays.some((bay) => bay.owner === backup.owner && bay.name === name)
  const restore = async () => {
    setError(undefined)
    try {
      await start('Restoring', name, `${backup.owner}/${name}`, [{ path: `${path}/restore`, body: { name } }], { template: backup.template })
      go('/bays')
    } catch (error) {
      setError(error)
    }
  }
  const remove = async () => {
    await start('Deleting the backup of', backup.bay, '', [{ path, method: 'DELETE' }])
    go(closes)
  }
  return (
    <Panel title={me.is_admin ? backup.of : backup.bay} className="side" closes={closes}>
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault()
          void restore()
        }}
      >
        <Field
          label="Restore as"
          required
          maxLength={40}
          pattern="[a-z0-9]([a-z0-9\-]*[a-z0-9])?"
          title="Lowercase letters, digits and hyphens. A hyphen is not the first or last character."
          hint={isOwn ? 'Creates a new bay.' : `Creates a new bay for ${backup.owner}.`}
          error={isTaken ? 'There is already a bay with this name.' : undefined}
          value={name}
          onChange={(event) => setName(event.target.value)}
        />
        <Failed error={error} />
        <div className="row">
          <Button type="submit" look="main" disabled={isTaken}>
            Restore
          </Button>
          <span className="last">
            <Button onClick={() => setAsked(true)}>Delete…</Button>
          </span>
        </div>
      </form>
      <Section title="Details">
        <Pairs
          of={[
            ['Created', `${fullDate(backup.created)}, ${clock(backup.created)}`],
            ['Size', backup.size === null ? 'Not known' : size(backup.size)],
            ...(me.is_admin ? ([['Owner', team ? `${backup.owner}, ${team}` : backup.owner]] as [string, string][]) : []),
            ['Template', backup.template],
            ['Bay', backup.isDeleted ? 'Deleted' : 'Exists'],
          ]}
        />
      </Section>
      {me.is_admin ? <LimitsOfOwner name={backup.owner} /> : <OwnLimits />}
      {isAsked && (
        <Dialog title="Delete backup" onClose={() => setAsked(false)} action={remove} submit="Delete" danger>
          <p>
            This deletes the backup of {me.is_admin ? backup.of : backup.bay} from {moment(backup.created)}. Other backups of the bay are kept.
          </p>
        </Dialog>
      )}
    </Panel>
  )
}

function OwnLimits() {
  const limits = useOwnLimits()
  return limits ? <LimitsLeft of={limits.person} /> : null
}

function LimitsOfOwner({ name }: { name: string }) {
  const { data: people = [] } = usePeople()
  const { data: limits = [] } = useLimits()
  const { data: bays = [] } = useBays(true)
  const uses = limitsFor(name, limits, bays)
  return uses && people.some((person) => person.name === name) ? <LimitsLeft of={uses} name={name} /> : null
}

/** Shows only what there is a limit of, as a new bay may not fit. */
function LimitsLeft({ of: { limits, used }, name }: { of: LimitsOf; name?: string }) {
  const { bays, memory } = limits
  if (bays === null && memory === null) return null
  const now = used ?? taken([])
  const isFull = (bays !== null && now.bays! >= bays) || (memory !== null && now.memory! >= memory)
  const whose = name ? `${name} has` : 'You have'
  const advice = name ? 'Raise the limit or resize a bay before restoring.' : 'Resize or delete a bay before restoring.'
  return (
    <Section title={name ? `Limits of ${name}` : 'Limits'}>
      {bays !== null && <Use name="Bays" text={`${now.bays} of ${bays}`} part={bays ? now.bays! / bays : 1} />}
      {memory !== null && <Use name="Memory" text={part(now.memory!, memory)} part={memory ? now.memory! / memory : 1} />}
      {isFull && (
        <p className="warn">
          {whose} no {memory !== null && now.memory! >= memory ? 'memory' : 'bay'} left. {advice}
        </p>
      )}
    </Section>
  )
}
