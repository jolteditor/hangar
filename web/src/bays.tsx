/** What can be done with bays, and the questions before it. */
import { useState, type ReactNode } from 'react'
import { useAbout, useBays, useHosts, useOwnLimits, useTemplates } from './data.ts'
import { architecture, count, fullName, GB, gigabytes, hasPrograms, isRunning, room, size, taken, type Room } from './format.ts'
import { Button, Check, Dialog, Failed, Field, Select } from './kit.tsx'
import { address, go } from './route.tsx'
import type { BayType, NewBay, OwnedBay, Person } from './types.ts'
import { start, type Step } from './work.ts'

/** Where the server has the bay for this person. Administrators can do less with other people's. */
export function pathOf(bay: OwnedBay, me: Person): string {
  return bay.owner === me.name ? address(['bays', bay.name]) : address(['all-bays', bay.owner, bay.name])
}

export function stop(bay: OwnedBay, me: Person): Promise<void> {
  return start('Stopping', bay.name, fullName(bay), [{ path: `${pathOf(bay, me)}/stop` }])
}

export function suspend(bay: OwnedBay, me: Person): Promise<void> {
  return start('Suspending', bay.name, fullName(bay), [{ path: `${pathOf(bay, me)}/suspend` }])
}

export function begin(bay: OwnedBay, me: Person): Promise<void> {
  return start(bay.status === 'suspended' ? 'Resuming' : 'Starting', bay.name, fullName(bay), [{ path: `${pathOf(bay, me)}/start` }])
}

export function backUp(bay: OwnedBay, me: Person): Promise<void> {
  return start('Backing up', bay.name, fullName(bay), [{ path: `${pathOf(bay, me)}/backup` }])
}

/** One after the other, as each keeps two hosts busy. */
function move(bays: OwnedBay[], host: string | null): Promise<void> {
  const step = (bay: OwnedBay): Step => ({
    path: address(['all-bays', bay.owner, bay.name, 'move']),
    body: { host },
    subject: fullName(bay),
    about: fullName(bay),
  })
  return start('Moving', '', '', bays.map(step))
}

const available = (amount: number | null) => (amount === null ? '' : `${gigabytes(Math.max(amount, 0))} GB available`)

interface SizeFields {
  memory: string
  processors: string
  disk: string
}

const bytes = (gigabytes: string) => (gigabytes === '' ? null : Math.round(Number(gigabytes) * GB))
const sizeOf = ({ memory, processors, disk }: SizeFields) => ({
  memory: bytes(memory),
  processors: processors === '' ? null : Number(processors),
  disk: bytes(disk),
})

function Sizes({ of, set, most, hints }: { of: SizeFields; set: (size: SizeFields) => void; most: Room; hints: SizeFields }) {
  const field = (what: keyof SizeFields, label: string, unit: string, least: number, limit: number | null) => (
    <>
      <label htmlFor={`size-${what}`}>{label}</label>
      <input
        id={`size-${what}`}
        type="number"
        required
        min={least}
        max={limit ?? undefined}
        step={what === 'processors' ? 1 : 'any'}
        value={of[what]}
        onChange={(event) => set({ ...of, [what]: event.target.value })}
      />
      <span className="mute">{unit}</span>
      <span className="hint">{hints[what]}</span>
    </>
  )
  const inGigabytes = (amount: number | null) => (amount === null ? null : amount / GB)
  return (
    <div className="size">
      {field('memory', 'Memory', 'GB', 0.5, inGigabytes(most.memory))}
      {field('processors', 'Processors', '', 1, most.processors)}
      {field('disk', 'Disk', 'GB', 5, inGigabytes(most.disk))}
    </div>
  )
}

const OTHER = 'other image'

/** What a bay is made from. Without one that is chosen, the first of them is. */
function useTemplate(chosen?: string) {
  const about = useAbout()
  const { data: templates = [] } = useTemplates()
  const [template, setTemplate] = useState<string>()
  const [image, setImage] = useState('')
  const isKnown = chosen === undefined || templates.some(({ name }) => name === chosen)
  const names = isKnown ? templates.map(({ name }) => name) : [chosen, ...templates.map(({ name }) => name)]
  const current = template ?? chosen ?? names.find((name) => name === 'ubuntu') ?? names[0] ?? ''
  const fields = (
    <>
      <Select label="Template" value={current} onChange={(event) => setTemplate(event.target.value)}>
        {names.map((name) => (
          <option key={name}>{name}</option>
        ))}
        {about && !about.only_named_templates && <option value={OTHER}>Other image…</option>}
      </Select>
      {current === OTHER && (
        <Field
          label="Image"
          required
          placeholder="registry.example.com/team/image:1"
          hint="Any image that can start systemd."
          value={image}
          onChange={(event) => setImage(event.target.value)}
        />
      )}
    </>
  )
  return { template: current === OTHER ? image.trim() : current, fields }
}

/** The fields for a new bay of the person, and what creates it. */
function useNewBay(me: Person) {
  const about = useAbout()
  const limits = useOwnLimits()
  const { template, fields } = useTemplate()
  const [name, setName] = useState('')
  const [type, setType] = useState<BayType>()
  const [typed, setTyped] = useState<SizeFields>()
  const most = room(limits, about?.sizes?.most)
  const usual = about?.sizes?.usual
  const least = (one: number, other: number | null) => (other === null ? one : Math.min(one, other))
  const suggested: SizeFields = {
    memory: usual ? gigabytes(least(usual.memory, most.memory)) : '',
    processors: usual ? String(least(usual.processors, most.processors)) : '',
    disk: usual?.disk ? gigabytes(least(usual.disk, most.disk)) : '',
  }
  const size = typed ?? suggested
  const types = about?.types ?? []
  const bay_type = types.length === 1 ? types[0] : type
  const isFull = limits !== undefined && [limits.person, limits.team].some((one) => one?.limits.bays != null && (one.used?.bays ?? 0) >= one.limits.bays)
  const problem =
    about && !about.sizes ? 'No host is connected that could run a bay.' : isFull ? 'You have as many bays as your limits allow.' : undefined
  const create = async () => {
    const body: NewBay = { name, type: bay_type!, template, size: sizeOf(size) }
    await start('Creating', name, `${me.name}/${name}`, [{ path: '/bays', body }], { template })
  }
  const all = (
    <>
      <Field
        label="Name"
        required
        autoFocus
        maxLength={40}
        pattern="[a-z0-9]([a-z0-9\-]*[a-z0-9])?"
        title="Lowercase letters, digits and hyphens. A hyphen is not the first or last character."
        hint="Lowercase letters, digits and hyphens."
        value={name}
        onChange={(event) => setName(event.target.value)}
      />
      {types.length > 1 && (
        <fieldset className="choices" aria-label="Type">
          <label>
            <input type="radio" name="type" required checked={type === 'vm'} onChange={() => setType('vm')} />
            <strong>Virtual machine</strong>
            <span className="mute">Has a kernel of its own</span>
          </label>
          <label>
            <input type="radio" name="type" required checked={type === 'container'} onChange={() => setType('container')} />
            <strong>Container</strong>
            <span className="mute">Shares the kernel of its host</span>
          </label>
        </fieldset>
      )}
      {fields}
      <Sizes
        of={size}
        set={setTyped}
        most={most}
        hints={{
          memory: available(most.memory),
          processors: most.processors === null ? '' : `${most.processors} available`,
          disk: available(most.disk),
        }}
      />
      {problem && <p className="warn">{problem}</p>}
    </>
  )
  return { fields: all, create, isPossible: !problem }
}

export function CreateBay({ me, onClose }: { me: Person; onClose: () => void }) {
  const { fields, create, isPossible } = useNewBay(me)
  return (
    <Dialog title="New bay" onClose={onClose} action={create} submit="Create" disabled={!isPossible}>
      {fields}
    </Dialog>
  )
}

/** The page of someone who has no bay yet. */
export function FirstBay({ me }: { me: Person }) {
  const { fields, create, isPossible } = useNewBay(me)
  const [error, setError] = useState<unknown>()
  return (
    <div className="first">
      <form
        onSubmit={(event) => {
          event.preventDefault()
          setError(undefined)
          create().catch(setError)
        }}
      >
        <div>
          <h3>Create a bay</h3>
          <p className="mute">
            A bay is a Linux system of your own. Its environments keep the networks and containers of your projects apart.
          </p>
        </div>
        {fields}
        <Failed error={error} />
        <div>
          <Button type="submit" look="main" disabled={!isPossible}>
            Create bay
          </Button>
        </div>
      </form>
    </div>
  )
}

export function ResizeBay({ bay, me, onClose }: { bay: OwnedBay; me: Person; onClose: () => void }) {
  const limits = useOwnLimits()
  const now = bay.size!
  const most = room(limits, bay.most, now)
  const [typed, setTyped] = useState<SizeFields>({
    memory: gigabytes(now.memory),
    processors: String(now.processors),
    disk: now.disk === null ? '' : gigabytes(now.disk),
  })
  // What isn't changed is sent as it is, and not as it is written.
  const wanted = sizeOf(typed)
  const keep = (what: 'memory' | 'disk') => (now[what] !== null && typed[what] === gigabytes(now[what]) ? now[what] : wanted[what])
  const body = { ...wanted, memory: keep('memory'), disk: keep('disk') }
  const path = pathOf(bay, me)
  const save = (then: Step[]) => start('Resizing', bay.name, fullName(bay), [{ path: `${path}/size`, body, method: 'PUT' }, ...then])
  const upTo = (amount: number | null) => (amount === null ? '' : `up to ${gigabytes(amount)} GB`)
  const hint = (...parts: string[]) => {
    const text = parts.filter(Boolean).join(', ')
    return text && text[0].toUpperCase() + text.slice(1)
  }
  const restart: Step[] = [
    { path: `${path}/stop`, verb: 'Stopping' },
    { path: `${path}/start`, verb: 'Starting' },
  ]
  return (
    <Dialog
      title={`Resize ${bay.name}`}
      onClose={onClose}
      action={() => save(hasPrograms(bay) ? restart : [])}
      submit={hasPrograms(bay) ? 'Save and restart' : 'Save'}
      other={hasPrograms(bay) ? { name: 'Save', action: () => save([]) } : undefined}
    >
      <Sizes
        of={typed}
        set={setTyped}
        most={most}
        hints={{
          memory: hint(`now ${gigabytes(now.memory)} GB`, upTo(most.memory)),
          processors: hint(most.processors === null ? '' : `up to ${most.processors}`),
          disk: hint(bay.used.disk === null ? '' : `${size(bay.used.disk)} in use`, upTo(most.disk)),
        }}
      />
      <p className="mute">
        {hasPrograms(bay)
          ? 'The new size is used when the bay next starts. Restarting ends the programs running in it.'
          : 'The new size is used when the bay next starts.'}
      </p>
    </Dialog>
  )
}

export function RebuildBay({ bay, me, onClose }: { bay: OwnedBay; me: Person; onClose: () => void }) {
  const about = useAbout()
  const { template, fields } = useTemplate(bay.template)
  const [backsUp, setBacksUp] = useState(true)
  const path = pathOf(bay, me)
  const rebuild = async () => {
    const steps: Step[] = [{ path: `${path}/rebuild`, body: { template }, verb: 'Rebuilding' }]
    if (about?.backups && backsUp) steps.unshift({ path: `${path}/backup`, verb: 'Backing up' })
    await start('Rebuilding', bay.name, fullName(bay), steps)
  }
  return (
    <Dialog title={`Rebuild ${bay.name}`} onClose={onClose} action={rebuild} submit="Rebuild">
      {fields}
      <div className="lines">
        <p>
          <strong>Kept:</strong> home folders, environments and backups.
        </p>
        <p>
          <strong>Replaced:</strong> the system, with all software and settings outside home folders.
        </p>
      </div>
      <p className="mute">{hasPrograms(bay) ? 'The bay restarts. Programs running in it end.' : 'The bay starts afterwards.'}</p>
      {about?.backups && (
        <Check checked={backsUp} onChange={(event) => setBacksUp(event.target.checked)}>
          Back up first
        </Check>
      )}
    </Dialog>
  )
}

export function DeleteBay({ bay, me, backups, onClose }: { bay: OwnedBay; me: Person; backups: number; onClose: () => void }) {
  const about = useAbout()
  const [typed, setTyped] = useState('')
  const isOwn = bay.owner === me.name
  const remove = async () => {
    await start('Deleting', isOwn ? bay.name : fullName(bay), fullName(bay), [{ path: pathOf(bay, me), method: 'DELETE' }])
    onClose()
    go('/bays')
    return false as const
  }
  const kept =
    backups && about?.backups
      ? ` ${backups === 1 ? 'Its backup is' : `Its ${backups} backups are`} kept for ${count(about.backups.kept_of_deleted, 'day')}.`
      : ''
  return (
    <Dialog
      title={`Delete ${isOwn ? bay.name : fullName(bay)}`}
      onClose={onClose}
      action={remove}
      submit="Delete"
      danger
      disabled={typed !== bay.name}
    >
      <p>
        This deletes the bay and all files in it, including home folders.
        {kept}
      </p>
      <Field label={`Enter “${bay.name}” to confirm`} autoFocus autoComplete="off" value={typed} onChange={(event) => setTyped(event.target.value)} />
    </Dialog>
  )
}

interface MoveProps {
  /** All on the same host. */
  bays: OwnedBay[]
  onClose: () => void
  children?: ReactNode
  before?: () => Promise<void>
}

export function MoveBays({ bays, onClose, children, before }: MoveProps) {
  const { data: hosts = [] } = useHosts()
  const { data: all = [] } = useBays(true)
  const [host, setHost] = useState('')
  const [from] = bays
  const others = hosts.filter(({ name }) => name !== from.host)
  const wanted = Math.max(...bays.map((bay) => bay.size?.memory ?? 0))
  const run = async () => {
    await before?.()
    await move(bays, host || null)
  }
  return (
    <Dialog
      title={bays.length === 1 ? `Move ${fullName(from)}` : `Move ${bays.length} bays from ${from.host}`}
      onClose={onClose}
      action={run}
      submit="Move"
    >
      <fieldset className="choices" role="radiogroup" aria-label="Host">
        <label>
          <input type="radio" name="host" checked={host === ''} onChange={() => setHost('')} />
          <strong>Automatic</strong>
          <span className="mute">Host with the most free memory</span>
        </label>
        {others.map(({ name, is_connected, is_open, memory, architecture: kind }) => {
          const free = (memory ?? 0) - (taken(all.filter((bay) => bay.host === name)).memory ?? 0)
          const why = !is_connected
            ? 'Not connected'
            : !is_open
              ? 'Closed for new bays'
              : kind !== from.architecture
                ? `Other architecture: ${architecture(kind ?? '')}`
                : ''
          return (
            <label key={name} className={why ? 'off' : ''}>
              <input type="radio" name="host" disabled={!!why} checked={host === name} onChange={() => setHost(name)} />
              <strong>{name}</strong>
              <span className="mute">{why}</span>
              <span className={free < wanted && !why ? 'last number warn' : 'last number'}>{gigabytes(Math.max(free, 0))} GB free</span>
            </label>
          )
        })}
      </fieldset>
      {children}
      <p className="mute">
        {bays.length === 1
          ? isRunning(from)
            ? 'The bay is stopped while its disk is copied, and starts again afterwards. Programs running in it end.'
            : hasPrograms(from)
              ? 'Only the disk of the bay is copied. Programs that are suspended in it end.'
              : 'The bay cannot be used while its disk is copied.'
          : 'Each bay is stopped while its disk is copied, and starts again afterwards if it was running. Programs running in it end.'}
      </p>
    </Dialog>
  )
}
