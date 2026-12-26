/** The parts that pages are made of. */
import {
  useEffect,
  useId,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type FormEvent,
  type InputHTMLAttributes,
  type KeyboardEvent,
  type ReactNode,
  type SelectHTMLAttributes,
} from 'react'
import { go, Link } from './route.tsx'
import type { BayStatus, Entry, EnvironmentStatus } from './types.ts'

const ICONS = {
  bays: 'M2.5 3.5h4.5v4H2.5zM9 3.5h4.5v9H9zM2.5 9.5H7v3H2.5z',
  hosts: 'M2.5 3h11v4h-11zM2.5 9h11v4h-11zM5 5h.01M5 11h.01',
  people: 'M8 7.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5zM3 13.5c0-2.6 2.2-4 5-4s5 1.4 5 4',
  limits: 'M2.5 12.5h11M4.5 12.5V9M8 12.5V5.5M11.5 12.5V3',
  templates: 'M4 2.5h5l3 3v8H4zM9 2.5v3h3',
  backups: 'M2.5 4h11v3h-11zM3.5 7v5.5h9V7M6.5 9.5h3',
  log: 'M3 4h10M3 8h10M3 12h6',
  search: 'M7 11.5a4.5 4.5 0 1 0 0-9 4.5 4.5 0 0 0 0 9zM10.5 10.5l3 3',
  down: 'M4.5 6.5L8 10l3.5-3.5',
  up: 'M4.5 9.5L8 6l3.5 3.5',
  plus: 'M8 3.5v9M3.5 8h9',
  close: 'M4.5 4.5l7 7M11.5 4.5l-7 7',
}
export type IconName = keyof typeof ICONS

export function Icon({ name, size = 16 }: { name: IconName; size?: number }) {
  return (
    <svg className="icon" aria-hidden="true" width={size} height={size} viewBox="0 0 16 16">
      <path d={ICONS[name]} />
    </svg>
  )
}

const STATES = { running: 'Running', stopped: 'Stopped', suspended: 'Suspended', unavailable: 'Not reachable', frozen: 'Frozen' }

export function State({ of }: { of: BayStatus | EnvironmentStatus }) {
  return (
    <svg className={`state ${of}`} role="img" aria-label={STATES[of]} width="10" height="10" viewBox="0 0 10 10">
      <title>{STATES[of]}</title>
      <circle cx="5" cy="5" r="3.6" />
    </svg>
  )
}

/** Nearly all of something is in use from here on. */
const FULL = 0.85

export function Bar({ part, width }: { part: number; width?: number }) {
  const shown = Number.isFinite(part) ? Math.min(Math.max(part, 0), 1) : 1
  return (
    <svg className={shown >= FULL ? 'bar full' : 'bar'} aria-hidden="true" width={width ?? '100%'} height="4">
      <rect width="100%" height="4" rx="2" />
      <rect className="part" width={`${shown * 100}%`} height="4" rx="2" />
    </svg>
  )
}

/** A bar with what it is about, and how much of what. No limit has no bar. */
export function Use({ name, text, part }: { name: string; text: string; part: number | null }) {
  return (
    <div className="use">
      <div>
        <span>{name}</span>
        <span className="number">{text}</span>
      </div>
      {part !== null && <Bar part={part} />}
    </div>
  )
}

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & { look?: 'main' | 'danger' | 'small' | 'wide' | 'wide main' }

export function Button({ look, ...rest }: ButtonProps) {
  return <button type="button" className={`button ${look ?? ''}`} {...rest} />
}

/** For the head of a panel. */
export function Add({ children, href }: { children: ReactNode; href: string }) {
  return (
    <Link className="button small add" href={href}>
      <Icon name="plus" size={13} />
      {children}
    </Link>
  )
}

interface PanelProps {
  title: ReactNode
  tools?: ReactNode
  children: ReactNode
  className?: string
  /** Where to go when it is closed, if it can be. */
  closes?: string
}

export function Panel({ title, tools, children, className = '', closes }: PanelProps) {
  const id = useId()
  return (
    <section className={`panel ${className}${closes ? ' closes' : ''}`} aria-labelledby={id}>
      <header>
        <h2 id={id}>{title}</h2>
        {tools && <div className="tools">{tools}</div>}
        {closes && (
          <button type="button" className="plain" aria-label="Close panel" onClick={() => go(closes)}>
            <Icon name="close" size={14} />
          </button>
        )}
      </header>
      {children}
    </section>
  )
}

/** In place of the panel of something that an address names. It may have been deleted. */
export function Missing({ kind, name, closes }: { kind: string; name: string; closes: string }) {
  return (
    <Panel title={name} className="side" closes={closes}>
      <p className="text">This {kind} does not exist.</p>
    </Panel>
  )
}

export function Section({ title, link, children }: { title: string; link?: ReactNode; children: ReactNode }) {
  return (
    <div className="section">
      <h3>
        <span>{title}</span>
        {link}
      </h3>
      {children}
    </div>
  )
}

export function Pairs({ of }: { of: [string, ReactNode][] }) {
  return (
    <dl className="pairs">
      {of.map(([name, value]) => (
        <div key={name}>
          <dt>{name}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  )
}

export interface Leaf {
  name: string
  href: string
  note?: ReactNode
  icon?: IconName
}

/** Something to choose from. Groups are open unless someone closes them. */
export function Tree({ title, of, chosen }: { title: string; of: (Leaf & { leaves?: Leaf[] })[]; chosen: string }) {
  const [closed, setClosed] = useState<string[]>([])
  const leaf = ({ name, href, note, icon }: Leaf, inside: boolean) => (
    <Link key={href} href={href} className={inside ? 'leaf inside' : 'leaf'} aria-current={href === chosen ? 'true' : undefined}>
      {icon ? <Icon name={icon} size={14} /> : <span className="space" />}
      <span className="name">{name}</span>
      <span className="note">{note}</span>
    </Link>
  )
  return (
    <Panel title={title} className="tree">
      <nav aria-label={title}>
        {of.map((group) => {
          if (!group.leaves) return leaf(group, false)
          const isClosed = closed.includes(group.name)
          const toggle = () => setClosed(isClosed ? closed.filter((name) => name !== group.name) : [...closed, group.name])
          return (
            <div key={group.name}>
              <button type="button" className={isClosed ? 'leaf group closed' : 'leaf group'} aria-expanded={!isClosed} onClick={toggle}>
                <Icon name="down" size={14} />
                <span className="name">{group.name}</span>
              </button>
              {!isClosed && group.leaves.map((inner) => leaf(inner, true))}
            </div>
          )
        })}
      </nav>
    </Panel>
  )
}

export interface Column<T> {
  name: string
  /** In percent. */
  width: number
  right?: boolean
  cell: (row: T) => ReactNode
  /** What to sort by, if it can be. */
  by?: (row: T) => string | number | null
}

interface TableProps<T> {
  label: string
  columns: Column<T>[]
  rows: T[]
  id: (row: T) => string
  /** Where a row leads. */
  href?: (row: T) => string
  chosen?: string
  /** What it says without rows. */
  empty: ReactNode
  /** The least width, in pixels. It scrolls below. */
  least?: number
  /** A row before this one, as for another day. */
  before?: (row: T, last: T | undefined) => ReactNode
}

export function Table<T>({ label, columns, rows, id, href, chosen, empty, least = 720, before }: TableProps<T>) {
  const [sorted, setSorted] = useState<{ name: string; down: boolean } | null>(null)
  const by = columns.find((column) => column.name === sorted?.name)?.by
  const shown = by ? [...rows].sort((one, other) => compare(by(one), by(other), sorted!.down)) : rows
  const sort = (name: string) => setSorted(sorted?.name !== name ? { name, down: false } : sorted.down ? null : { name, down: true })
  // Has the arrow keys go from row to row.
  const move = (event: KeyboardEvent<HTMLTableSectionElement>) => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[event.key]
    const links = [...event.currentTarget.querySelectorAll<HTMLAnchorElement>('th a')]
    const to = links[links.indexOf(event.target as HTMLAnchorElement) + (step ?? 0)]
    if (!step || !links.includes(event.target as HTMLAnchorElement) || !to) return
    event.preventDefault()
    to.focus()
    to.click()
  }
  return (
    // Without links in it, it has to be reached with the keyboard itself, to scroll.
    <div className="scroll" tabIndex={href ? undefined : 0}>
      <table aria-label={label} style={{ minWidth: least }}>
        <thead>
          <tr>
            {columns.map((column) => {
              const down = sorted?.name === column.name ? sorted.down : undefined
              const order = down === undefined ? undefined : down ? 'descending' : 'ascending'
              return (
                <th key={column.name} scope="col" style={{ width: `${column.width}%` }} className={column.right ? 'right' : ''} aria-sort={order}>
                  {column.by ? (
                    <button type="button" onClick={() => sort(column.name)}>
                      {column.name}
                      {order && <Icon name={down ? 'down' : 'up'} size={12} />}
                    </button>
                  ) : (
                    column.name
                  )}
                </th>
              )
            })}
          </tr>
        </thead>
        <tbody onKeyDown={move}>
          {shown.map((row, index) => {
            const [first, ...others] = columns
            const to = href?.(row)
            const cells = (
              <tr
                key={id(row)}
                className={to ? 'choice' : ''}
                aria-selected={to ? id(row) === chosen : undefined}
                onClick={(event) => to && !(event.target as Element).closest('a, button') && go(to)}
              >
                <th scope="row">{to ? <Link href={to}>{first.cell(row)}</Link> : first.cell(row)}</th>
                {others.map((column) => (
                  <td key={column.name} className={column.right ? 'right' : ''}>
                    {column.cell(row)}
                  </td>
                ))}
              </tr>
            )
            const above = before?.(row, shown[index - 1])
            return above ? [<tr key={`before ${id(row)}`} className="between"><th colSpan={columns.length} scope="colgroup">{above}</th></tr>, cells] : cells
          })}
        </tbody>
      </table>
      {!rows.length && <p className="empty">{empty}</p>}
    </div>
  )
}

/** What isn't known is last either way. */
function compare(one: string | number | null, other: string | number | null, isDown: boolean): number {
  if (one === null || other === null) return one === other ? 0 : one === null ? 1 : -1
  const order = typeof one === 'string' ? one.localeCompare(String(other), 'en', { numeric: true }) : one - Number(other)
  return isDown ? -order : order
}

type FieldProps = InputHTMLAttributes<HTMLInputElement> & { label: string; hint?: ReactNode; error?: string }

export function Field({ label, hint, error, ...rest }: FieldProps) {
  const id = useId()
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <input id={id} aria-describedby={hint || error ? `${id}-hint` : undefined} aria-invalid={error ? true : undefined} {...rest} />
      {(error || hint) && (
        <span id={`${id}-hint`} className={error ? 'warn' : 'hint'}>
          {error ?? hint}
        </span>
      )}
    </div>
  )
}

type SelectProps = SelectHTMLAttributes<HTMLSelectElement> & { label: string; hint?: ReactNode }

export function Select({ label, hint, children, ...rest }: SelectProps) {
  const id = useId()
  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <select id={id} {...rest}>
        {children}
      </select>
      {hint && <span className="hint">{hint}</span>}
    </div>
  )
}

export function Check({ children, ...rest }: InputHTMLAttributes<HTMLInputElement> & { children: ReactNode }) {
  return (
    <label className="check">
      <input type="checkbox" {...rest} />
      {children}
    </label>
  )
}

/** Hides what doesn't have this text. */
export function Filter({ label, value, onChange, placeholder = 'Filter' }: { label: string; value: string; onChange: (value: string) => void; placeholder?: string }) {
  return (
    <label className="filter">
      <Icon name="search" size={13} />
      <input type="search" aria-label={label} placeholder={placeholder} value={value} onChange={(event) => onChange(event.target.value)} />
    </label>
  )
}

/** Something to paste elsewhere. */
export function Command({ text, label = 'Copy' }: { text: string; label?: string }) {
  const [isCopied, setCopied] = useState(false)
  const code = useRef<HTMLElement>(null)
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text)
      setCopied(true)
      setTimeout(() => setCopied(false), 2_000)
    } catch {
      // Browsers don't let pages do so without HTTPS. The person can copy what is selected.
      getSelection()?.selectAllChildren(code.current!)
    }
  }
  return (
    <div className="command">
      <code ref={code}>{text}</code>
      <Button onClick={copy}>{isCopied ? 'Copied' : label}</Button>
    </div>
  )
}

export function Failed({ error }: { error: unknown }) {
  return error ? (
    <p className="error" role="alert">
      {error instanceof Error ? error.message : String(error)}
    </p>
  ) : null
}

interface DialogProps {
  title: string
  onClose: () => void
  children: ReactNode
  /** What it does. It closes when that has succeeded, unless it says false. Without this, there is only a button to close it. */
  action?: () => Promise<void | false>
  /** What the button for it says. */
  submit?: string
  danger?: boolean
  disabled?: boolean
  /** Another way to go on, before the main one. */
  other?: { name: string; action: () => Promise<void> }
  wide?: boolean
}

/** A question before the page goes on. */
export function Dialog({ title, onClose, children, action, submit, danger, disabled, other, wide }: DialogProps) {
  const element = useRef<HTMLDialogElement>(null)
  const id = useId()
  const [error, setError] = useState<unknown>()
  const [isBusy, setBusy] = useState(false)
  useEffect(() => {
    const dialog = element.current!
    dialog.showModal()
    return () => dialog.close()
  }, [])
  const run = async (action: () => Promise<void | false>) => {
    setBusy(true)
    setError(undefined)
    try {
      if ((await action()) !== false) onClose()
    } catch (error) {
      setError(error)
    }
    setBusy(false)
  }
  const send = (event: FormEvent) => {
    event.preventDefault()
    if (!isBusy && !disabled) void run(action ?? (async () => {}))
  }
  return (
    <dialog
      ref={element}
      className={wide ? 'wide' : ''}
      aria-labelledby={id}
      onCancel={(event) => {
        event.preventDefault()
        onClose()
      }}
    >
      <form onSubmit={send}>
        <h2 id={id}>{title}</h2>
        <div className="body">
          {children}
          <Failed error={error} />
        </div>
        <footer>
          {action ? (
            <>
              <Button onClick={onClose}>Cancel</Button>
              {other && (
                <Button disabled={isBusy || disabled} onClick={() => run(other.action)}>
                  {other.name}
                </Button>
              )}
              <Button type="submit" look={danger ? 'danger' : 'main'} disabled={isBusy || disabled}>
                {submit}
              </Button>
            </>
          ) : (
            <Button type="submit" look="main">
              Close
            </Button>
          )}
        </footer>
      </form>
    </dialog>
  )
}

/** The name of a bay among everyone's, or among the person's own. */
export function BayName({ owner, name, status }: { owner?: string; name: string; status: BayStatus }) {
  return (
    <span className="bay-name">
      <State of={status} />
      <span>
        {owner && <span className="mute">{owner}/</span>}
        <strong>{name}</strong>
      </span>
    </span>
  )
}

/** Who did it. Without a person, it was the server itself, unless it came from somewhere, such as a host with its code. */
export function Who({ entry }: { entry: Entry }) {
  return entry.who ?? <span className="mute">{!entry.address ? 'Server' : entry.action === 'host.join' ? 'Host' : 'Unknown'}</span>
}
