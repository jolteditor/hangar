/** What bays are made from. For administrators. */
import { useState } from 'react'
import { ask } from '../api.ts'
import { refresh, useAbout, useBays, useTemplates } from '../data.ts'
import { fullName } from '../format.ts'
import { Add, BayName, Button, Dialog, Failed, Field, Missing, Panel, Section, Table, type Column } from '../kit.tsx'
import { address, go, Link, usePlace } from '../route.tsx'
import type { OwnedBay, Template } from '../types.ts'

interface Row extends Template {
  bays: OwnedBay[]
}

const IMAGE = { pattern: '[A-Za-z0-9._:\\/@\\-]+', title: 'The name of an image, as Docker has it.', maxLength: 500, spellCheck: false }

export function Templates() {
  const { parts, query } = usePlace()
  const about = useAbout()
  const { data: templates, error } = useTemplates()
  const { data: bays = [] } = useBays(true)
  const chosen = parts[1]
  const rows = (templates ?? []).map((template): Row => ({ ...template, bays: bays.filter((bay) => bay.template === template.name) }))
  const columns: Column<Row>[] = [
    { name: 'Name', width: 24, by: (row) => row.name, cell: (row) => <strong>{row.name}</strong> },
    {
      name: 'Image',
      width: 60,
      by: (row) => row.image,
      cell: (row) => (row.image ? <span className="mono">{row.image}</span> : <span className="mute">Included with Hangar</span>),
    },
    { name: 'Bays', width: 16, right: true, by: (row) => row.bays.length, cell: (row) => row.bays.length },
  ]
  const template = rows.find((row) => row.name === chosen)
  return (
    <>
      <main className="center">
        <Panel title="Templates" className="fill" tools={<Add href={address(parts, { new: 'template' })}>Add template</Add>}>
          <Failed error={error} />
          <Table
            label="Templates"
            columns={columns}
            rows={rows}
            id={(row) => row.name}
            href={(row) => address(['templates', row.name])}
            chosen={chosen}
            least={560}
            empty={templates && 'There are no templates.'}
          />
          {about && (
            <footer>
              {about.only_named_templates
                ? 'Only these templates are allowed.'
                : 'Other images are allowed. To allow only templates with an image in this list, set HANGAR_ONLY_NAMED_TEMPLATES on the server.'}
            </footer>
          )}
        </Panel>
      </main>
      {template && <TemplatePanel key={template.name} template={template} />}
      {chosen && templates && !template && <Missing kind="template" name={chosen} closes="/templates" />}
      {query.has('new') && <AddTemplate known={rows} onClose={() => go(address(parts), true)} />}
    </>
  )
}

function TemplatePanel({ template }: { template: Row }) {
  const saved = template.image ?? ''
  const [image, setImage] = useState(saved)
  const [isAsked, setAsked] = useState(false)
  const [error, setError] = useState<unknown>()
  const isChanged = image.trim() !== saved
  const save = async () => {
    setError(undefined)
    try {
      await ask('PUT', address(['templates', template.name]), { image: image.trim() })
    } catch (error) {
      setError(error)
    }
    refresh()
  }
  const remove = async () => {
    await ask('DELETE', address(['templates', template.name]))
    go('/templates')
    refresh()
  }
  return (
    <Panel title={template.name} className="side" closes="/templates">
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault()
          void save()
        }}
      >
        <Field
          label="Image"
          required
          placeholder={template.image ? undefined : 'Included with Hangar'}
          hint={template.image ? 'Existing bays use the new image once they are rebuilt.' : 'An image with this name takes the place of the included one.'}
          value={image}
          onChange={(event) => setImage(event.target.value)}
          {...IMAGE}
        />
        <Failed error={error} />
        <div className="row">
          <Button type="submit" look="main" disabled={!isChanged || !image.trim()}>
            Save
          </Button>
          <Button disabled={!isChanged} onClick={() => setImage(saved)}>
            Discard
          </Button>
          {template.image && (
            <span className="last">
              <Button onClick={() => setAsked(true)}>Remove…</Button>
            </span>
          )}
        </div>
      </form>
      <Section title="Bays">
        {template.bays.length ? (
          <div className="each">
            {template.bays.map((bay) => (
              <Link key={fullName(bay)} href={address(['bays', bay.owner, bay.name])}>
                <BayName owner={bay.owner} name={bay.name} status={bay.status} />
              </Link>
            ))}
          </div>
        ) : (
          <p className="mute">None</p>
        )}
      </Section>
      {isAsked && (
        <Dialog title={`Remove ${template.name}`} onClose={() => setAsked(false)} action={remove} submit="Remove" danger>
          <p>
            This removes the name. {template.bays.length > 0 && 'Existing bays are kept and continue to use the image.'}
          </p>
        </Dialog>
      )}
    </Panel>
  )
}

function AddTemplate({ known, onClose }: { known: Template[]; onClose: () => void }) {
  const [name, setName] = useState('')
  const [image, setImage] = useState('')
  const isTaken = known.some((template) => template.name === name && template.image !== null)
  const add = async () => {
    await ask('PUT', address(['templates', name]), { image: image.trim() })
    refresh()
    go(address(['templates', name]), true)
    return false as const
  }
  return (
    <Dialog title="Add template" onClose={onClose} action={add} submit="Add" disabled={isTaken}>
      <Field
        label="Name"
        required
        autoFocus
        maxLength={40}
        pattern="[a-z0-9][a-z0-9._\-]*"
        title="Lowercase letters, digits, full stops, underscores and hyphens. The first character is a letter or a digit."
        hint="Lowercase letters, digits, full stops, underscores and hyphens."
        error={isTaken ? 'There is already a template with this name.' : undefined}
        value={name}
        onChange={(event) => setName(event.target.value)}
      />
      <Field
        label="Image"
        required
        placeholder="registry.example.com/team/image:1"
        hint="Any image that can start systemd."
        value={image}
        onChange={(event) => setImage(event.target.value)}
        {...IMAGE}
      />
    </Dialog>
  )
}
