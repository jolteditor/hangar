/** For those who aren't signed in. */
import { useState, type FormEvent } from 'react'
import { ask, computer } from '../api.ts'
import { signedIn, useWays } from '../data.ts'
import { Button, Failed, Field } from '../kit.tsx'
import type { Person } from '../types.ts'
import { goToProvider, PASSWORD } from './account.tsx'

type Shown = 'password' | 'code'

export function SignIn() {
  const { data: ways, error: missing } = useWays()
  const [shown, setShown] = useState<Shown>()
  const [name, setName] = useState('')
  const [password, setPassword] = useState('')
  const [code, setCode] = useState('')
  const [isBusy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>()
  const run = async (action: () => Promise<void>) => {
    setBusy(true)
    setError(undefined)
    try {
      await action()
    } catch (error) {
      setError(error)
    }
    setBusy(false)
  }
  const show = (what: Shown) => () => {
    setShown(what)
    setError(undefined)
    setPassword('')
  }
  const isCode = shown === 'code'
  // Administrators have passwords also where others don't.
  const hasPassword = shown === 'password' || (ways?.has_passwords ?? false)
  const send = (event: FormEvent) => {
    event.preventDefault()
    if (isBusy) return
    void run(async () => {
      if (isCode && !ways?.has_passwords) return goToProvider(false, code.trim())
      const person = isCode
        ? await ask<Person>('POST', '/browser/sign-in/code', { code: code.trim(), password, computer: computer() })
        : await ask<Person>('POST', '/browser/sign-in', { name: name.trim(), password, computer: computer() })
      signedIn(person)
    })
  }
  const provider = ways?.provider
  const withCode = isCode ? code.trim() : null
  return (
    <div className="sign-in">
      <header className="brand">
        <strong>Hangar</strong>
      </header>
      <main>
        <form onSubmit={send} aria-label="Sign in">
          <div>
            <h1>Sign in</h1>
            <p className="mute">{location.host}</p>
          </div>
          {!isSecureContext && (
            <p className="warn">The connection to this server is not encrypted. Others on the network could read your password.</p>
          )}
          {missing && <Failed error={missing} />}
          {ways && (
            <>
              {provider && !isCode && (
                <Button look="wide main" disabled={isBusy} onClick={() => run(() => goToProvider(false))}>
                  Continue with {provider}
                </Button>
              )}
              {provider && !isCode && hasPassword && <div className="or">or with a password</div>}
              {isCode && <Field label="Code" required autoFocus autoComplete="off" value={code} onChange={(event) => setCode(event.target.value)} />}
              {isCode && ways.has_passwords && (
                <Field label="New password" type="password" required value={password} onChange={(event) => setPassword(event.target.value)} {...PASSWORD} />
              )}
              {!isCode && hasPassword && (
                <>
                  <Field label="Name" required autoFocus autoComplete="username" autoCapitalize="none" value={name} onChange={(event) => setName(event.target.value)} />
                  <Field label="Password" type="password" required autoComplete="current-password" value={password} onChange={(event) => setPassword(event.target.value)} />
                </>
              )}
              <Failed error={error} />
              {(isCode || hasPassword) && (
                <Button type="submit" look={provider && !isCode ? 'wide' : 'wide main'} disabled={isBusy}>
                  {!isCode ? 'Sign in' : ways.has_passwords ? 'Set password and sign in' : `Continue with ${provider}`}
                </Button>
              )}
              {isCode && ways.has_passwords && provider && (
                <Button look="wide" disabled={isBusy || !withCode} onClick={() => run(() => goToProvider(false, withCode))}>
                  Use {provider} instead of a password
                </Button>
              )}
              <div className="links">
                {!isCode && (
                  <button type="button" className="link" onClick={show('code')}>
                    Use a code from an administrator
                  </button>
                )}
                {!isCode && !hasPassword && (
                  <button type="button" className="link" onClick={show('password')}>
                    Sign in with a password
                  </button>
                )}
                {isCode && (
                  <button type="button" className="link" onClick={() => setShown(undefined)}>
                    Sign in without a code
                  </button>
                )}
              </div>
            </>
          )}
        </form>
      </main>
    </div>
  )
}
