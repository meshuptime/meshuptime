import { zodResolver } from '@hookform/resolvers/zod'
import { useState } from 'react'
import { Controller, useForm, useWatch, type UseFormReturn } from 'react-hook-form'
import { z } from 'zod'
import { ApiError, type FieldError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import { MonitorPicker } from '@/features/incidents/monitor-picker'
import { applyFieldErrors } from '@/lib/forms'
import {
  DEFAULT_EVENTS,
  EVENTS,
  isStale,
  parseRecipients,
  useCreateChannel,
  useSaveChannel,
  type Channel,
  type ChannelEvent,
  type ChannelWrite,
} from './channel-queries'
import { hasControl } from '@/lib/validation'

const REF = /^[a-z0-9][a-z0-9_-]{0,63}$/
const REF_MESSAGE = 'Lowercase letters, digits, - and _; start with a letter or digit; at most 64 characters'
const EMAIL = /^[^\s@,;]+@[^\s@,;]+\.[^\s@,;]+$/

const TYPES = [
  ['webhook', 'Webhook'],
  ['slack', 'Slack'],
  ['discord', 'Discord'],
  ['email', 'Email'],
] as const


/** Slack and Discord webhook URLs are bearer secrets: they belong in a node-local secret, not in a replicated URL. */
function isChatWebhookUrl(u: string): boolean {
  let url: URL
  try {
    url = new URL(u.trim())
  } catch {
    return false
  }
  const host = url.hostname.toLowerCase()
  if (host === 'hooks.slack.com') return true
  return (host === 'discord.com' || host === 'discordapp.com') && url.pathname.startsWith('/api/webhooks/')
}

function urlProblem(u: string): string | null {
  const v = u.trim()
  if (!v) return 'A URL is required'
  if (v.length > 2000) return 'At most 2000 characters'
  let url: URL
  try {
    url = new URL(v)
  } catch {
    return 'Enter a full URL, for example https://example.com/hook'
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return 'The URL must start with http:// or https://'
  if (url.username || url.password) return 'The URL must not contain a username or password'
  return null
}

const schema = z
  .object({
    name: z
      .string()
      .trim()
      .min(1, 'A name is required')
      .max(100, 'At most 100 characters')
      .refine((t) => !hasControl(t), 'No control characters'),
    enabled: z.boolean(),
    type: z.enum(['webhook', 'slack', 'discord', 'email']),
    url: z.string(),
    secretRef: z.string().trim(),
    urlRef: z.string().trim(),
    to: z.string(),
    allMonitors: z.boolean(),
    monitors: z.array(z.string()),
    events: z.array(z.enum(EVENTS as [ChannelEvent, ...ChannelEvent[]])),
  })
  .superRefine((v, ctx) => {
    const bad = (path: string, message: string) => ctx.addIssue({ code: 'custom', path: [path], message })
    if (v.type === 'webhook') {
      const p = urlProblem(v.url)
      if (p) bad('url', p)
      if (v.secretRef && !REF.test(v.secretRef)) bad('secretRef', REF_MESSAGE)
    } else if (v.type === 'slack' || v.type === 'discord') {
      if (!v.urlRef) bad('urlRef', 'A secret name is required')
      else if (!REF.test(v.urlRef)) bad('urlRef', REF_MESSAGE)
    } else {
      const to = parseRecipients(v.to)
      const wrong = to.find((a) => !EMAIL.test(a))
      if (to.length === 0) bad('to', 'Add at least one recipient')
      else if (wrong) bad('to', `“${wrong}” is not an email address`)
      else if (to.length > 10) bad('to', 'At most 10 recipients')
      else if (new Set(to.map((a) => a.toLowerCase())).size !== to.length) bad('to', 'Recipients must be distinct')
    }
    if (!v.allMonitors) {
      if (v.monitors.length === 0) bad('monitors', 'Pick at least one monitor, or choose all monitors')
      else if (v.monitors.length > 100) bad('monitors', 'At most 100 monitors')
    }
    if (v.events.length === 0) bad('events', 'Pick at least one event')
  })
type Values = z.infer<typeof schema>

function toWrite(v: Values): ChannelWrite {
  const target: ChannelWrite['target'] =
    v.type === 'webhook'
      ? { type: 'webhook', url: v.url.trim(), ...(v.secretRef ? { secret_ref: v.secretRef } : {}) }
      : v.type === 'email'
        ? { type: 'email', to: parseRecipients(v.to) }
        : { type: v.type, url_ref: v.urlRef }
  return {
    name: v.name.trim(),
    enabled: v.enabled,
    events: EVENTS.filter((e) => v.events.includes(e)),
    monitors: v.allMonitors ? 'all' : v.monitors,
    target,
  }
}

function defaults(c: Channel | undefined): Values {
  const base: Values = {
    name: '',
    enabled: true,
    type: 'webhook',
    url: '',
    secretRef: '',
    urlRef: '',
    to: '',
    allMonitors: true,
    monitors: [],
    events: DEFAULT_EVENTS,
  }
  if (!c) return base
  const t = c.target
  return {
    ...base,
    name: c.name,
    enabled: c.enabled,
    type: t.type,
    url: t.type === 'webhook' ? t.url : '',
    secretRef: t.type === 'webhook' ? (t.secret_ref ?? '') : '',
    urlRef: t.type === 'slack' || t.type === 'discord' ? t.url_ref : '',
    to: t.type === 'email' ? t.to.join('\n') : '',
    allMonitors: c.monitors === 'all',
    monitors: c.monitors === 'all' ? [] : c.monitors,
    events: c.events,
  }
}

/** Shown when a write answers 412: the channel changed on another node. Never overwrite silently. */
export function StaleNotice({ onReload }: { onReload: () => void }) {
  return (
    <Alert variant="destructive">
      <AlertTitle>This channel changed elsewhere</AlertTitle>
      <AlertDescription>
        <p>Your change was not saved. Reload to see the latest version, then make the change again.</p>
        <Button className="mt-2" size="sm" variant="outline" type="button" onClick={onReload}>
          Reload
        </Button>
      </AlertDescription>
    </Alert>
  )
}

function FieldMessage({ message }: { message?: string }) {
  return message ? <p className="text-destructive text-sm">{message}</p> : null
}

/** Where the named secret lives; shown under every field that asks for a secret name. */
function SecretHelp({ children }: { children: React.ReactNode }) {
  return (
    <p className="text-muted-foreground text-xs">
      {children} Only the name goes in this form; the secret value is never entered here. Each node that delivers this channel
      holds the secret itself, in a file listed under <code className="font-mono">notifications.secrets</code> in that
      node’s configuration.
    </p>
  )
}

function TargetFields({ form }: { form: UseFormReturn<Values> }) {
  const type = useWatch({ control: form.control, name: 'type' })
  const url = useWatch({ control: form.control, name: 'url' })
  const errors = form.formState.errors
  if (type === 'webhook') {
    return (
      <>
        <div className="space-y-1.5">
          <Label htmlFor="ch-url">URL</Label>
          <Input
            id="ch-url"
            inputMode="url"
            autoComplete="off"
            aria-invalid={!!errors.url}
            {...form.register('url')}
          />
          <FieldMessage message={errors.url?.message} />
          <p className="text-muted-foreground text-xs">
            An http or https address. It is not a secret: it is replicated to every node and shown here, so don’t put
            credentials in it.
          </p>
          {isChatWebhookUrl(url) && (
            <Alert role="status">
              <AlertTitle>This URL is a secret</AlertTitle>
              <AlertDescription>
                A Slack or Discord webhook URL lets anyone post to your channel. Saved here it would be replicated to
                every node and shown to everyone who can read channels. Use the Slack or Discord type with a named
                node-local secret instead.
              </AlertDescription>
            </Alert>
          )}
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="ch-secret">Signing secret name (optional)</Label>
          <Input
            id="ch-secret"
            autoComplete="off"
            aria-invalid={!!errors.secretRef}
            {...form.register('secretRef')}
          />
          <FieldMessage message={errors.secretRef?.message} />
          <SecretHelp>Requests are signed (HMAC-SHA256) with the secret of this name when it is set.</SecretHelp>
        </div>
      </>
    )
  }
  if (type === 'email') {
    return (
      <div className="space-y-1.5">
        <Label htmlFor="ch-to">Recipients</Label>
        <Textarea id="ch-to" rows={3} aria-invalid={!!errors.to} {...form.register('to')} />
        <FieldMessage message={errors.to?.message} />
        <p className="text-muted-foreground text-xs">
          One to ten distinct addresses, separated by new lines or commas. Only nodes with SMTP configured can send.
        </p>
      </div>
    )
  }
  return (
    <div className="space-y-1.5">
      <Label htmlFor="ch-urlref">Webhook URL secret name</Label>
      <Input id="ch-urlref" autoComplete="off" aria-invalid={!!errors.urlRef} {...form.register('urlRef')} />
      <FieldMessage message={errors.urlRef?.message} />
      <SecretHelp>
        The {type === 'slack' ? 'Slack' : 'Discord'} webhook URL is itself a secret, so it is not stored in the
        channel; the channel names it.
      </SecretHelp>
    </div>
  )
}

function ChannelFormBody({
  channel,
  onDone,
  onReload,
}: {
  channel: Channel | undefined
  onDone: () => void
  onReload: () => void
}) {
  const create = useCreateChannel()
  const save = useSaveChannel()
  const form = useForm<Values>({ resolver: zodResolver(schema), defaultValues: defaults(channel) })
  const [error, setError] = useState<unknown>(null)
  const [unmatched, setUnmatched] = useState<FieldError[]>([])
  const errors = form.formState.errors
  const allMonitors = useWatch({ control: form.control, name: 'allMonitors' })
  const pending = create.isPending || save.isPending

  async function submit(v: Values) {
    setError(null)
    setUnmatched([])
    const body = toWrite(v)
    try {
      // The edit's ETag is the one the form was opened with: a newer one elsewhere must fail with 412.
      if (channel) await save.mutateAsync({ id: channel.id, etag: channel.etag, body })
      else await create.mutateAsync(body)
      onDone()
    } catch (e) {
      if (e instanceof ApiError && e.fieldErrors.length > 0) {
        const left = applyFieldErrors(form, e, {
          'target.url': 'url',
          'target.secret_ref': 'secretRef',
          'target.url_ref': 'urlRef',
          'target.to': 'to',
        })
        if (left.length === 0) return
        setUnmatched(left)
        return
      }
      setError(e)
    }
  }

  return (
    <form onSubmit={form.handleSubmit(submit)} className="space-y-4" noValidate>
      <div className="space-y-1.5">
        <Label htmlFor="ch-name">Name</Label>
        <Input id="ch-name" autoFocus aria-invalid={!!errors.name} {...form.register('name')} />
        <FieldMessage message={errors.name?.message} />
      </div>
      <Controller
        control={form.control}
        name="enabled"
        render={({ field }) => (
          <div className="flex items-center gap-2 text-sm">
            <Checkbox id="ch-enabled" checked={field.value} onCheckedChange={(c) => field.onChange(c === true)} />
            <label htmlFor="ch-enabled">Enabled</label>
          </div>
        )}
      />
      <fieldset className="space-y-1.5">
        <legend className="text-sm leading-none font-medium">Target type</legend>
        <div className="flex flex-wrap gap-4 pt-1" role="radiogroup" aria-label="Target type">
          {TYPES.map(([value, label]) => (
            <label key={value} className="flex items-center gap-1.5 text-sm">
              <input type="radio" value={value} {...form.register('type')} />
              {label}
            </label>
          ))}
        </div>
      </fieldset>
      <TargetFields form={form} />
      <fieldset className="space-y-1.5">
        <legend className="text-sm leading-none font-medium">Monitors</legend>
        <Controller
          control={form.control}
          name="allMonitors"
          render={({ field }) => (
            <div className="flex flex-wrap gap-4 pt-1" role="radiogroup" aria-label="Monitor selection">
              <label className="flex items-center gap-1.5 text-sm">
                <input type="radio" name="ch-monitor-selection" checked={field.value} onChange={() => field.onChange(true)} />
                All monitors
              </label>
              <label className="flex items-center gap-1.5 text-sm">
                <input type="radio" name="ch-monitor-selection" checked={!field.value} onChange={() => field.onChange(false)} />
                Selected monitors
              </label>
            </div>
          )}
        />
        {!allMonitors && (
          <Controller
            control={form.control}
            name="monitors"
            render={({ field }) => <MonitorPicker idPrefix="ch-mon" value={field.value} onChange={field.onChange} />}
          />
        )}
        <FieldMessage message={errors.monitors?.message} />
      </fieldset>
      <fieldset className="space-y-1.5">
        <legend className="text-sm leading-none font-medium">Events</legend>
        <Controller
          control={form.control}
          name="events"
          render={({ field }) => (
            <div className="grid grid-cols-2 gap-1.5 pt-1">
              {EVENTS.map((e) => (
                <div key={e} className="flex items-center gap-2 text-sm">
                  <Checkbox
                    id={`ch-ev-${e}`}
                    checked={field.value.includes(e)}
                    aria-describedby={e === 'announcement' ? 'ch-ev-announcement-help' : undefined}
                    onCheckedChange={(c) => field.onChange(c === true ? [...field.value, e] : field.value.filter((x) => x !== e))}
                  />
                  <label htmlFor={`ch-ev-${e}`}>{e}</label>
                  {e === 'announcement' && (
                    <span id="ch-ev-announcement-help" className="text-muted-foreground text-xs">
                      Sent once, when an announcement with Notify on is published. A channel's monitor selection doesn't apply to announcements.
                    </span>
                  )}
                </div>
              ))}
            </div>
          )}
        />
        <FieldMessage message={errors.events?.message} />
      </fieldset>
      {isStale(error) ? (
        <StaleNotice onReload={onReload} />
      ) : (
        error != null && <ProblemNotice error={error} />
      )}
      {unmatched.length > 0 && (
        <ul className="text-destructive list-disc pl-5 text-sm">
          {unmatched.map((f) => (
            <li key={`${f.field}:${f.message}`}>
              <span className="font-mono">{f.field}</span>: {f.message}
            </li>
          ))}
        </ul>
      )}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onDone}>
          Cancel
        </Button>
        <Button type="submit" disabled={pending}>
          {channel ? 'Save changes' : 'Create channel'}
        </Button>
      </DialogFooter>
    </form>
  )
}

/**
 * Create a channel (no `channel`) or replace one. The edit is based on the `channel` snapshot it was opened with,
 * so its ETag stays fixed even if a background refetch brings a newer one.
 */
export function ChannelDialog({
  open,
  onOpenChange,
  channel,
  onReload,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  channel?: Channel
  onReload: () => void
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{channel ? 'Edit channel' : 'New channel'}</DialogTitle>
          <DialogDescription>Where notifications about incidents, maintenance and announcements go.</DialogDescription>
        </DialogHeader>
        <ChannelFormBody channel={channel} onDone={() => onOpenChange(false)} onReload={onReload} />
      </DialogContent>
    </Dialog>
  )
}
