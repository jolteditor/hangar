/** The machines that run bays. For administrators. */
import { useState } from 'react'
import { ask } from '../api.ts'
import { MoveBays } from '../bays.tsx'
import { refresh, useBays, useEntries, useHosts } from '../data.ts'
import { architecture, clock, date, dayOf, fullName, gigabytes, isRunning, moment, part, size, taken } from '../format.ts'
import { Add, Bar, BayName, Button, Check, Command, Dialog, Failed, Field, Missing, Pairs, Panel, Section, State, Table, Use, type Column } from '../kit.tsx'
import { address, go, Link, usePlace } from '../route.tsx'
import type { Code, Host, OwnedBay } from '../types.ts'

interface Row extends Host {
  on: OwnedBay[]
  allocated: number
  used: number
}

/** What is allocated of a host's memory, up to all. */
const share = ({ allocated, memory }: Row) => (memory ? allocated / memory : null)

export function Hosts() {
  const { parts, query } = usePlace()
  const { data: hosts, error } = useHosts()
  const { data: bays = [] } = useBays(true)
  const chosen = parts[1]
  const rows = (hosts ?? []).map((host): Row => {
    const on = bays.filter((bay) => bay.host === host.name)
    return { ...host, on, allocated: taken(on).memory ?? 0, used: on.reduce((sum, bay) => sum + (bay.used.memory ?? 0), 0) }
  })
  const columns: Column<Row>[] = [
    {
      name: 'Host',
      width: 18,
      by: (row) => row.name,
      cell: (row) => (
        <span className="bay-name">
          <State of={row.is_connected ? 'running' : 'unavailable'} />
          <strong>{row.name}</strong>
        </span>
      ),
    },
    { name: 'New bays', width: 13, cell: (row) => (!row.is_connected ? <span className="warn">Not connected</span> : row.is_open ? 'Open' : <span className="warn">Closed</span>) },
    { name: 'Bays', width: 8, right: true, by: (row) => row.bays, cell: (row) => row.bays },
    {
      name: 'Memory allocated',
      width: 25,
      by: share,
      cell: (row) =>
        row.memory !== null && (
          <span className="amount">
            <Bar part={share(row)!} width={72} />
            <span className="number">{part(row.allocated, row.memory)}</span>
          </span>
        ),
    },
    { name: 'In use', width: 12, right: true, by: (row) => row.used, cell: (row) => row.on.some(isRunning) && size(row.used) },
    { name: 'Processors', width: 12, right: true, by: (row) => row.processors, cell: (row) => row.processors },
    { name: 'Architecture', width: 12, cell: (row) => row.architecture && architecture(row.architecture) },
  ]
  const host = rows.find((row) => row.name === chosen)
  return (
    <>
      <main className="center">
        <Panel title="Hosts" className={hosts?.length === 0 ? 'fill' : ''} tools={<Add href={address(parts, { new: 'host' })}>Add host</Add>}>
          <Failed error={error} />
          <Table
            label="Hosts"
            columns={columns}
            rows={rows}
            id={(row) => row.name}
            href={(row) => address(['hosts', row.name])}
            chosen={chosen}
            least={680}
            empty={hosts && 'There are no hosts. A host is a machine that runs bays.'}
          />
        </Panel>
        <Scale rows={rows.filter((row) => row.memory)} />
      </main>
      {host && <HostPanel key={host.name} host={host} />}
      {chosen && hosts && !host && <Missing kind="host" name={chosen} closes="/hosts" />}
      {query.has('new') && <AddHost onClose={() => go(address(parts), true)} />}
    </>
  )
}

/** Each host's bays, as wide as the memory that they may use. */
function Scale({ rows }: { rows: Row[] }) {
  if (!rows.length) return null
  const most = Math.max(...rows.map((row) => Math.max(row.memory!, row.allocated)))
  return (
    <Panel title="Memory by host" className="fill" tools={<span className="mute">Width shows allocated memory</span>}>
      <div className="scroll">
        <div className="scale">
          {rows.map((row) => {
            const free = row.memory! - row.allocated
            return (
              <div key={row.name}>
                <strong title={row.name}>{row.name}</strong>
                <div className="host" style={{ width: `${(Math.max(row.memory!, row.allocated) / most) * 100}%` }}>
                  {row.on.map((bay) => {
                    const all = bay.size?.memory ?? 0
                    return (
                      <Link
                        key={fullName(bay)}
                        href={address(['bays', bay.owner, bay.name])}
                        title={`${fullName(bay)}: ${bay.used.memory === null ? size(all) : part(bay.used.memory, all)}`}
                        className={isRunning(bay) ? 'block running' : 'block'}
                        style={{ flex: `${all} 1 0` }}
                      >
                        <span>
                          <span className="mute">{bay.owner}</span>
                          <strong>{bay.name}</strong>
                        </span>
                        <span className="amount">
                          <span className="number all">{size(all)}</span>
                          <span className="number part">{bay.used.memory === null ? size(all) : part(bay.used.memory, all)}</span>
                          {bay.used.memory !== null && <Bar part={bay.used.memory / all} />}
                        </span>
                      </Link>
                    )
                  })}
                  {free > 0 && (
                    <div className="free" style={{ flex: `${free} 1 0` }}>
                      {gigabytes(free)} GB free
                    </div>
                  )}
                </div>
              </div>
            )
          })}
        </div>
      </div>
    </Panel>
  )
}

function HostPanel({ host }: { host: Row }) {
  const { data: hosts = [] } = useHosts()
  const [asked, setAsked] = useState<'move' | 'remove' | 'code'>()
  const [isClosing, setClosing] = useState(true)
  const [error, setError] = useState<unknown>()
  const closed = useEntries({ about: host.name, action: 'host.close' }, 1, !host.is_open)?.[0]
  // The server is the host in a cluster, which has nodes of its own.
  const isCluster = host.is_connected && host.memory === null
  const change = async (is_open: boolean) => {
    setError(undefined)
    try {
      await ask('PATCH', address(['hosts', host.name]), { is_open })
    } catch (error) {
      setError(error)
    }
    refresh()
  }
  const remove = async () => {
    await ask('DELETE', address(['hosts', host.name]))
    go('/hosts')
    refresh()
  }
  const day = (time: number) => dayOf(time, Date.now(), (time) => `on ${date(time)}`).toLowerCase()
  return (
    <Panel title={host.name} className="side" closes="/hosts">
      {!isCluster && (
        <div className="actions">
          <Button onClick={() => change(!host.is_open)}>{host.is_open ? 'Close' : 'Open'}</Button>
          <Button disabled={!host.on.length || !host.is_connected || hosts.length < 2} onClick={() => setAsked('move')}>
            Move bays…
          </Button>
          {!host.is_connected && <Button onClick={() => setAsked('code')}>New code…</Button>}
          <Button disabled={host.bays > 0} onClick={() => setAsked('remove')}>
            {host.bays > 0 ? 'Remove' : 'Remove…'}
          </Button>
        </div>
      )}
      <p className="about">
        {isCluster
          ? 'This is the cluster that the server runs in. It decides which node a bay is on.'
          : !host.is_open
            ? `${closed ? `Closed ${day(closed.time)} at ${clock(closed.time)}${closed.who ? ` by ${closed.who}` : ''}.` : 'Closed for new bays.'} A host can be removed once it has no bays.`
            : 'A closed host gets no new bays. A host can be removed once it has no bays.'}
      </p>
      {!!error && (
        <div className="about">
          <Failed error={error} />
        </div>
      )}
      {host.memory !== null && (
        <Section title="Use">
          <Use name="Memory allocated" text={part(host.allocated, host.memory)} part={share(host)} />
          <Use name="Memory in use" text={part(host.used, host.memory)} part={host.used / host.memory} />
        </Section>
      )}
      <Section title="Details">
        <Pairs
          of={[
            ['Processors', host.processors ?? 'Not known'],
            ['Architecture', host.architecture ? architecture(host.architecture) : 'Not known'],
            ['Connection', host.is_connected ? 'Connected' : <span className="warn">Not connected</span>],
          ]}
        />
      </Section>
      {host.on.length > 0 && (
        <Section title="Bays">
          <div className="each">
            {host.on.map((bay) => (
              <Link key={fullName(bay)} href={address(['bays', bay.owner, bay.name])}>
                <BayName owner={bay.owner} name={bay.name} status={bay.status} />
                <span className="last number">{bay.size && size(bay.size.memory)}</span>
              </Link>
            ))}
          </div>
        </Section>
      )}
      {asked === 'move' && (
        <MoveBays bays={host.on} onClose={() => setAsked(undefined)} before={async () => { if (host.is_open && isClosing) await change(false) }}>
          {host.is_open && (
            <Check checked={isClosing} onChange={(event) => setClosing(event.target.checked)}>
              Close {host.name} for new bays
            </Check>
          )}
        </MoveBays>
      )}
      {asked === 'code' && <AddHost name={host.name} onClose={() => setAsked(undefined)} />}
      {asked === 'remove' && (
        <Dialog title={`Remove ${host.name}`} onClose={() => setAsked(undefined)} action={remove} submit="Remove" danger>
          <p>The machine is disconnected from this server. It can be added again with a new code.</p>
        </Dialog>
      )}
    </Panel>
  )
}

/** Asks for a name, and then shows the command for the machine. */
function AddHost({ name: known, onClose }: { name?: string; onClose: () => void }) {
  const [name, setName] = useState(known ?? '')
  const [code, setCode] = useState<Code>()
  // One that is there already is connected only if it is again.
  const { data: hosts = [] } = useHosts(true, code ? 1_000 : undefined)
  const add = async () => {
    setCode(await ask<Code>('POST', '/hosts', { name }))
    refresh()
    return false as const
  }
  if (!code) {
    return (
      <Dialog key="name" title={known ? `New code for ${known}` : 'Add host'} onClose={onClose} action={add} submit={known ? 'Create code' : 'Add'}>
        {known ? (
          <p>The code connects a machine as this host, for example after it was set up again. An earlier code no longer works.</p>
        ) : (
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
      </Dialog>
    )
  }
  const isConnected = hosts.some((host) => host.name === name && host.is_connected)
  return (
    <Dialog key="code" title={`Add host ${name}`} onClose={onClose} wide>
      <p>Run this command on the machine. The code works once, until {moment(code.expires).toLowerCase().replace(',', ' at')}.</p>
      <Command text={`hangar-host join ${location.origin} ${code.code.toUpperCase()}`} />
      <div className="row mute" role="status">
        <State of={isConnected ? 'running' : 'stopped'} />
        {isConnected ? 'Connected' : 'Not connected'}
      </div>
    </Dialog>
  )
}
