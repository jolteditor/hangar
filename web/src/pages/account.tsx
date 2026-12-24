/** The person's own account. */
import { useState, type FormEvent } from 'react'
import { ask, computer } from '../api.ts'
import { refresh, signedOut, useWays } from '../data.ts'
import { fullDate } from '../format.ts'
import { Button, Dialog, Failed, Field, Pairs, Panel } from '../kit.tsx'
import type { BrowserSignIn, GoTo, Person } from '../types.ts'

export const PASSWORD = { minLength: 15, maxLength: 1000, hint: 'At least 15 characters.', autoComplete: 'new-password' }

export async function signOut(everywhere: boolean) {
  await ask('POST', '/sign-out', { everywhere })
  signedOut()
}

/** Has the company's provider say who this is. It comes back to this server. */
export async function goToProvider(link: boolean, code: string | null = null) {
  const body: BrowserSignIn = { code, link, computer: computer() }
  const { address } = await ask<GoTo>('POST', '/browser/sign-in/provider', body)
  location.assign(address)
}

export function Account({ me }: { me: Person }) {
  const { data: ways } = useWays()
  const [isAsked, setAsked] = useState(false)
  const [error, setError] = useState<unknown>()
  return (
    <main className="center">
      <Panel title="Account" className="fill">
        <div className="block-of-settings">
          <h3>Profile</h3>
          <div>
            <Pairs
              of={[
                ['Name', me.name],
                ['Team', me.team ?? 'None'],
                ...(me.is_admin ? ([['Role', 'Administrator']] as [string, string][]) : []),
                ['Added', fullDate(me.created)],
              ]}
            />
          </div>
        </div>
        {me.has_password && ways?.has_passwords !== false && <Password name={me.name} />}
        {ways?.provider && (
          <div className="block-of-settings">
            <h3>Company account</h3>
            <div>
              <p className="mute">
                {me.has_provider
                  ? `Linked. You can sign in with ${ways.provider}.`
                  : `Not linked. Once linked, you can sign in with ${ways.provider} too.`}
              </p>
              {!me.has_provider && <Button onClick={() => goToProvider(true).catch(setError)}>Link company account</Button>}
              <Failed error={error} />
            </div>
          </div>
        )}
        <div className="block-of-settings">
          <h3>Sessions</h3>
          <div>
            <p className="mute">Ends all sessions, including those of the hangar command on other computers.</p>
            <Button onClick={() => setAsked(true)}>Sign out everywhere…</Button>
          </div>
        </div>
      </Panel>
      {isAsked && (
        <Dialog title="Sign out everywhere" onClose={() => setAsked(false)} action={() => signOut(true)} submit="Sign out" danger>
          <p>All your sessions end, including this one. Open terminals are disconnected. Bays continue to run.</p>
        </Dialog>
      )}
    </main>
  )
}

function Password({ name }: { name: string }) {
  const [old, setOld] = useState('')
  const [password, setPassword] = useState('')
  const [isBusy, setBusy] = useState(false)
  const [isDone, setDone] = useState(false)
  const [error, setError] = useState<unknown>()
  const change = async (event: FormEvent) => {
    event.preventDefault()
    setBusy(true)
    setDone(false)
    setError(undefined)
    try {
      await ask('PUT', '/me/password', { old, new: password })
      setOld('')
      setPassword('')
      setDone(true)
      refresh()
    } catch (error) {
      setError(error)
    }
    setBusy(false)
  }
  return (
    <div className="block-of-settings">
      <h3>Password</h3>
      <form onSubmit={change}>
        <input type="text" name="username" autoComplete="username" value={name} readOnly hidden />
        <Field
          label="Current password"
          type="password"
          required
          autoComplete="current-password"
          value={old}
          onChange={(event) => setOld(event.target.value)}
        />
        <Field label="New password" type="password" required value={password} onChange={(event) => setPassword(event.target.value)} {...PASSWORD} />
        <Failed error={error} />
        <Button type="submit" look="main" disabled={isBusy}>
          Change password
        </Button>
        {isDone && (
          <p className="mute" role="status">
            Password changed.
          </p>
        )}
      </form>
    </div>
  )
}
