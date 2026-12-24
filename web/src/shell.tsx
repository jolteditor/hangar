/** What is around each page. */
import { useEffect, useRef, useState } from 'react'
import { watch } from './api.ts'
import { refresh, useAbout, useBays, useHosts } from './data.ts'
import { ago, count, isRunning } from './format.ts'
import { Icon, Panel } from './kit.tsx'
import { Account, signOut } from './pages/account.tsx'
import { Backups } from './pages/backups.tsx'
import { Bays } from './pages/bays.tsx'
import { Hosts } from './pages/hosts.tsx'
import { Limits } from './pages/limits.tsx'
import { Log } from './pages/log.tsx'
import { People } from './pages/people.tsx'
import { Templates } from './pages/templates.tsx'
import { Palette, placeholder, type Section } from './palette.tsx'
import { go, Link, usePlace } from './route.tsx'
import { setTheme, theme, THEMES, type Theme } from './theme.ts'
import type { Person } from './types.ts'
import { dismiss, useWork } from './work.ts'

const FOR_ADMINISTRATORS: Section[] = [
  { name: 'Bays', href: '/bays', icon: 'bays' },
  { name: 'Hosts', href: '/hosts', icon: 'hosts' },
  { name: 'People', href: '/people', icon: 'people' },
  { name: 'Limits', href: '/limits', icon: 'limits' },
  { name: 'Templates', href: '/templates', icon: 'templates' },
  { name: 'Backups', href: '/backups', icon: 'backups' },
  { name: 'Audit log', href: '/log', icon: 'log' },
]
const ACCOUNT: Section = { name: 'Account', href: '/account', icon: 'people' }
const FOR_PEOPLE = [...FOR_ADMINISTRATORS.filter(({ href }) => ['/bays', '/backups'].includes(href)), ACCOUNT]

/** Several things often change at once. */
const TIME_TO_GATHER = 250

export function Shell({ me }: { me: Person }) {
  const { path, parts } = usePlace()
  const [isFinding, setFinding] = useState(false)
  const [isLost, setLost] = useState(false)
  const sections = me.is_admin ? FOR_ADMINISTRATORS : FOR_PEOPLE
  const all = me.is_admin ? [...sections, ACCOUNT] : sections
  const section = all.find(({ href }) => href === `/${parts[0]}`)

  useEffect(() => {
    let timer: number | undefined
    const gather = () => {
      clearTimeout(timer)
      timer = setTimeout(refresh, TIME_TO_GATHER)
    }
    const stop = watch(gather, (isOpen) => {
      setLost(!isOpen)
      // The session may be what has ended.
      if (!isOpen) gather()
    })
    return () => {
      clearTimeout(timer)
      stop()
    }
  }, [])
  useEffect(() => {
    const press = (event: KeyboardEvent) => {
      if (event.key.toLowerCase() !== 'k' || !(event.metaKey || event.ctrlKey) || event.shiftKey || event.altKey) return
      event.preventDefault()
      // A dialog has a question to answer first.
      if (!document.querySelector('dialog[open]')) setFinding(true)
    }
    window.addEventListener('keydown', press)
    return () => window.removeEventListener('keydown', press)
  }, [])
  useEffect(() => {
    if (path === '/') go('/bays', true)
  }, [path])
  useEffect(() => {
    document.title = section ? `${section.name} - Hangar` : 'Hangar'
  }, [section])

  return (
    <div className="shell">
      <header>
        <div className="brand">
          <strong>Hangar</strong>
          <span>{location.host}</span>
        </div>
        <button type="button" className="find" onClick={() => setFinding(true)}>
          <Icon name="search" size={14} />
          <span>{placeholder(me)}</span>
          <kbd>{/Mac|iPhone|iPad/.test(navigator.userAgent) ? '⌘K' : 'Ctrl K'}</kbd>
        </button>
        <UserMenu me={me} />
        <h1 className="unseen">{section?.name ?? 'Hangar'}</h1>
      </header>
      <div className="middle">
        <nav className="stripe" aria-label="Pages">
          {sections.map(({ name, href, icon }) => (
            <Link key={href} href={href} aria-current={section?.href === href ? 'page' : undefined}>
              <Icon name={icon} size={18} />
              {name}
            </Link>
          ))}
        </nav>
        <Page me={me} name={section?.href} />
      </div>
      <Status me={me} isLost={isLost} />
      <Notices />
      {isFinding && <Palette me={me} sections={all} onClose={() => setFinding(false)} />}
    </div>
  )
}

function Page({ me, name }: { me: Person; name?: string }) {
  switch (name) {
    case '/bays':
      return <Bays me={me} />
    case '/hosts':
      return <Hosts />
    case '/people':
      return <People me={me} />
    case '/limits':
      return <Limits />
    case '/templates':
      return <Templates />
    case '/backups':
      return <Backups me={me} />
    case '/log':
      return <Log />
    case '/account':
      return <Account me={me} />
    default:
      return (
        <main className="center">
          <Panel title="Page not found" className="fill">
            <p className="text">
              There is no page with this address. <Link href="/bays">Go to bays</Link>
            </p>
          </Panel>
        </main>
      )
  }
}

function UserMenu({ me }: { me: Person }) {
  const [isOpen, setOpen] = useState(false)
  const [current, setCurrent] = useState<Theme>(theme)
  const element = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!isOpen) return
    const press = (event: KeyboardEvent) => event.key === 'Escape' && setOpen(false)
    const click = (event: Event) => !element.current?.contains(event.target as Node) && setOpen(false)
    window.addEventListener('keydown', press)
    window.addEventListener('pointerdown', click)
    return () => {
      window.removeEventListener('keydown', press)
      window.removeEventListener('pointerdown', click)
    }
  }, [isOpen])
  return (
    <div className="user" ref={element}>
      <button type="button" className="plain" aria-expanded={isOpen} aria-controls="user-menu" onClick={() => setOpen(!isOpen)}>
        {me.name}
        <Icon name="down" size={14} />
      </button>
      {isOpen && (
        <div className="menu" id="user-menu">
          <Link href="/account" onClick={() => setOpen(false)}>
            Account
          </Link>
          <fieldset>
            <legend>Appearance</legend>
            {Object.entries(THEMES).map(([name, title]) => (
              <label key={name}>
                <input
                  type="radio"
                  name="appearance"
                  checked={current === name}
                  onChange={() => {
                    setTheme(name as Theme)
                    setCurrent(name as Theme)
                  }}
                />
                {title}
              </label>
            ))}
          </fieldset>
          <button type="button" onClick={() => signOut(false)}>
            Sign out
          </button>
        </div>
      )}
    </div>
  )
}

/** What is being done, and how the server is. */
function Status({ me, isLost }: { me: Person; isLost: boolean }) {
  const about = useAbout()
  const { data: bays } = useBays(me.is_admin)
  const { data: hosts } = useHosts(me.is_admin)
  const work = useWork().filter(({ error }) => error === undefined)
  const running = bays?.filter(isRunning).length
  const connected = hosts?.filter((host) => host.is_connected).length
  const newest = Math.max(...(bays ?? []).map(({ backup }) => backup ?? 0), 0)
  return (
    <footer>
      {isLost && (
        <span className="warn" role="status">
          Connection to the server lost. Reconnecting…
        </span>
      )}
      {work.length > 0 && (
        <span className="working" role="status">
          <span className="spinner" />
          {work[0].verb} {work[0].subject}
          {work[0].progress && `: ${work[0].progress}`}
          {work.length > 1 && `, and ${work.length - 1} more`}
        </span>
      )}
      {me.is_admin && hosts && (
        <span className={connected! < hosts.length ? 'warn' : ''}>
          {connected === hosts.length ? `${count(connected, 'host')} connected` : `${connected} of ${count(hosts.length, 'host')} connected`}
        </span>
      )}
      {bays && (
        <span>
          {!bays.length ? 'No bays' : me.is_admin ? `${count(bays.length, 'bay')}, ${running} running` : `${count(running!, 'bay')} running`}
        </span>
      )}
      {me.is_admin && about?.backups && newest > 0 && <span>Last backup {ago(newest).toLowerCase()}</span>}
      <span>{about && `Hangar ${about.version}`}</span>
    </footer>
  )
}

/** What failed, until the person has seen it. */
function Notices() {
  const failed = useWork().filter(({ error }) => error !== undefined)
  return (
    <div className="notices" role="alert">
      {failed.map(({ id, verb, subject, error }) => (
        <div className="notice" key={id}>
          <strong>
            {verb} {subject} failed
          </strong>
          <button type="button" className="plain" aria-label="Dismiss" onClick={() => dismiss(id)}>
            <Icon name="close" size={14} />
          </button>
          <p>{error}</p>
        </div>
      ))}
    </div>
  )
}
