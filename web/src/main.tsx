import { QueryClientProvider } from '@tanstack/react-query'
import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { client, refresh, useMe } from './data.ts'
import { Button, Failed } from './kit.tsx'
import { SignIn } from './pages/signin.tsx'
import { Shell } from './shell.tsx'
import './styles.css'
import { showTheme } from './theme.ts'
import { forget, onFinished } from './work.ts'

function App() {
  const { data: me, error, refetch } = useMe()
  const name = me?.name
  useEffect(forget, [name])
  if (me) return <Shell me={me} />
  if (me === null) return <SignIn />
  if (!error) return null
  return (
    <div className="sign-in">
      <main>
        <form>
          <h1>Hangar</h1>
          <Failed error={error} />
          <Button look="wide" onClick={() => refetch()}>
            Try again
          </Button>
        </form>
      </main>
    </div>
  )
}

showTheme()
onFinished(() => void refresh())
createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={client}>
      <App />
    </QueryClientProvider>
  </StrictMode>,
)
