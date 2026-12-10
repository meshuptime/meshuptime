import { zodResolver } from '@hookform/resolvers/zod'
import { useEffect, useId, useState, type ReactNode } from 'react'
import {
  type Control,
  type FieldErrors,
  useController,
  useWatch,
  useForm,
  type UseFormReturn,
} from 'react-hook-form'
import { ApiError, type FieldError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { applyFieldErrors, hasPath } from '@/lib/forms'
import {
  CHECK_TYPES,
  defaultCheck,
  defaultPolicy,
  HEALTH_RULE_LABELS,
  HEALTH_RULES,
  healthFormValues,
  isDefaultHealth,
  isOneRunner,
  minFreshness,
  type CheckType,
  monitorWriteSchema,
  type MonitorFormValues,
  type MonitorWrite,
  POLICY_MODES,
  type PolicyMode,
  toWriteBody,
} from './schema'

const TYPE_LABELS: Record<CheckType, string> = {
  http: 'HTTP',
  tcp: 'TCP',
  dns: 'DNS',
  tls: 'TLS certificate',
  heartbeat: 'Heartbeat',
}
/** Server field paths that name a form field differently. */
const FIELD_MAP = { 'health.freshness_secs': 'health.freshness_seconds' }
const POLICY_LABELS: Record<PolicyMode, string> = {
  round_robin: 'One node, rotating',
  single: 'One node, same node',
  all_eligible: 'Every eligible node',
  regions: 'Specific regions',
  replicated: 'A fixed number of nodes',
}

function fieldMessage(errors: FieldErrors | undefined, path: string): string | undefined {
  let cur: unknown = errors
  for (const part of path.split('.')) {
    if (typeof cur !== 'object' || cur === null) return undefined
    cur = (cur as Record<string, unknown>)[part]
  }
  return findMessage(cur)
}

function findMessage(e: unknown): string | undefined {
  if (typeof e !== 'object' || e === null) return undefined
  const m = (e as { message?: unknown }).message
  if (typeof m === 'string' && m) return m
  for (const v of Object.values(e)) {
    const found = findMessage(v)
    if (found) return found
  }
  return undefined
}

function Field({ label, id, error, hint, children }: { label: string; id: string; error?: string; hint?: string; children: ReactNode }) {
  return (
    <div className="space-y-1.5">
      <Label htmlFor={id}>{label}</Label>
      {children}
      {hint && !error && <p className="text-muted-foreground text-xs">{hint}</p>}
      {error && <p className="text-destructive text-sm">{error}</p>}
    </div>
  )
}

type Form = UseFormReturn<MonitorFormValues, unknown, MonitorWrite>

/** A text input bound to a form path; `parse` turns the text into the stored value. */
type ParsedFieldProps = Parameters<typeof ParsedFieldInner>[0]
/** Keyed by path so a different field at the same position never keeps stale text. */
function ParsedField(props: ParsedFieldProps) {
  return <ParsedFieldInner key={props.name} {...props} />
}

function ParsedFieldInner({
  control,
  name,
  label,
  format,
  parse,
  hint,
  multiline = false,
}: {
  control: Control<MonitorFormValues, unknown, MonitorWrite>
  name: string
  label: string
  format: (v: never) => string
  parse: (text: string) => unknown
  hint?: string
  multiline?: boolean
}) {
  const id = useId()
  const { field, fieldState } = useController({ control, name: name as never })
  const [text, setText] = useState(() => format(field.value as never))
  const message = findMessage(fieldState.error)
  const props = {
    id,
    value: text,
    onBlur: field.onBlur,
    'aria-invalid': message ? true : undefined,
    onChange: (e: { target: { value: string } }) => {
      setText(e.target.value)
      field.onChange(parse(e.target.value))
    },
  }
  return (
    <Field label={label} id={id} error={message} hint={hint}>
      {multiline ? <Textarea rows={3} {...props} /> : <Input {...props} />}
    </Field>
  )
}

const tokens = (t: string) => t.split(/[\s,]+/).filter(Boolean)
const listText = (v: string[] | undefined) => (v ?? []).join(', ')
const headerText = (h: Record<string, string> | undefined) =>
  Object.entries(h ?? {}).map(([k, v]) => `${k}: ${v}`).join('\n')
const parseHeaders = (t: string) => {
  const out: Record<string, string> = {}
  for (const line of t.split('\n')) {
    if (!line.trim()) continue
    const i = line.indexOf(':')
    if (i < 0) out[line.trim()] = ''
    else out[line.slice(0, i).trim()] = line.slice(i + 1).trim()
  }
  return out
}

function Text({ form, name, label, hint, type = 'text' }: { form: Form; name: string; label: string; hint?: string; type?: 'text' | 'number' }) {
  const id = useId()
  const message = fieldMessage(form.formState.errors, name)
  return (
    <Field label={label} id={id} error={message} hint={hint}>
      <Input
        id={id}
        type={type}
        aria-invalid={message ? true : undefined}
        {...form.register(name as never, type === 'number' ? { valueAsNumber: true } : undefined)}
      />
    </Field>
  )
}

function Select({ form, name, label, options, onChange }: { form: Form; name: string; label: string; options: [string, string][]; onChange?: (v: string) => void }) {
  const id = useId()
  const reg = form.register(name as never)
  return (
    <Field label={label} id={id} error={fieldMessage(form.formState.errors, name)}>
      <NativeSelect
        id={id}
        {...reg}
        onChange={(e) => {
          void reg.onChange(e)
          onChange?.(e.target.value)
        }}
      >
        {options.map(([v, l]) => (
          <option key={v} value={v}>
            {l}
          </option>
        ))}
      </NativeSelect>
    </Field>
  )
}

function CheckFields({ form }: { form: Form }) {
  const type = useWatch({ control: form.control, name: 'check' }).type
  switch (type) {
    case 'http':
      return (
        <>
          <Text form={form} name="check.url" label="URL" hint="http or https, without credentials" />
          <Select form={form} name="check.method" label="Method" options={[['get', 'GET'], ['head', 'HEAD'], ['post', 'POST']]} />
          <ParsedField
            control={form.control}
            name="check.expected_status"
            label="Expected status codes"
            hint="Comma-separated, at most 20. Empty accepts 200–399."
            format={listText as never}
            parse={(t) => tokens(t).map(Number)}
          />
          <Text form={form} name="check.body_contains" label="Body contains" hint="At most 1024 bytes" />
          <ParsedField
            control={form.control}
            name="check.headers"
            label="Request headers"
            hint="One per line as Name: value, at most 20."
            multiline
            format={headerText as never}
            parse={parseHeaders}
          />
          <label className="flex items-center gap-2 text-sm">
            <input type="checkbox" {...form.register('check.follow_redirects' as never)} /> Follow redirects
          </label>
        </>
      )
    case 'tcp':
      return (
        <>
          <Text form={form} name="check.host" label="Host" />
          <Text form={form} name="check.port" label="Port" type="number" />
        </>
      )
    case 'dns':
      return (
        <>
          <Text form={form} name="check.name" label="Record name" />
          <Select
            form={form}
            name="check.record_type"
            label="Record type"
            options={['a', 'aaaa', 'cname', 'mx', 'txt', 'ns'].map((r) => [r, r.toUpperCase()])}
          />
          <ParsedField
            control={form.control}
            name="check.expected"
            label="Expected values"
            hint="Comma-separated, at most 20. Empty accepts any answer."
            format={listText as never}
            parse={tokens}
          />
        </>
      )
    case 'tls':
      return (
        <>
          <Text form={form} name="check.host" label="Host" />
          <Text form={form} name="check.port" label="Port" type="number" />
          <Text form={form} name="check.min_days_remaining" label="Minimum days remaining" type="number" hint="Fails when the certificate expires sooner." />
        </>
      )
    case 'heartbeat':
      return <Text form={form} name="check.grace_seconds" label="Grace (seconds)" type="number" hint="How late a heartbeat may be before the monitor fails." />
  }
}

function PolicyFields({ form }: { form: Form }) {
  const mode = useWatch({ control: form.control, name: 'policy' })?.mode
  const checkType = useWatch({ control: form.control, name: 'check' }).type
  const [reset, setReset] = useState(false)

  /** Switching to a one-runner mode clears the multi-node rules in the form itself, and says so. */
  function changeMode(m: string) {
    form.setValue('policy', defaultPolicy(m as PolicyMode))
    const health = form.getValues('health')
    if (!isOneRunner(m) || !health) return
    const rule = health.rule === 'regions'
    if (rule || health.min_fresh > 1) {
      if (rule) {
        form.setValue('health.rule', 'majority')
        form.setValue('health.regions', [])
      }
      form.setValue('health.min_fresh', 1)
      setReset(true)
    }
  }
  if (checkType === 'heartbeat') {
    // The body is sent as every eligible node (`toWriteBody`); the server refuses one-runner modes.
    return (
      <p className="text-muted-foreground text-xs">
        Heartbeat monitors are pinged, not checked: any node accepts a ping, and health follows the newest one.
      </p>
    )
  }
  return (
    <>
      <Select
        form={form}
        name="policy.mode"
        label="Run on"
        options={POLICY_MODES.map((m) => [m, POLICY_LABELS[m]])}
        onChange={changeMode}
      />
      {mode === 'regions' && (
        <>
          <ParsedField
            control={form.control}
            name="policy.regions"
            label="Regions"
            hint="Comma-separated region names."
            format={listText as never}
            parse={tokens}
          />
          <Text form={form} name="policy.per_region" label="Nodes per region" type="number" />
        </>
      )}
      {mode === 'replicated' && <Text form={form} name="policy.replicas" label="Replicas" type="number" />}
      {mode === 'all_eligible' && (
        <p className="text-muted-foreground text-xs">Every node checks this monitor. Rotating sends one request per interval.</p>
      )}
      {reset && isOneRunner(mode) && (
        <p className="text-muted-foreground text-xs">
          Health rule and fresh verdicts apply only when several nodes check; they were reset.
        </p>
      )}
    </>
  )
}

function HealthFields({ form, hadHealth }: { form: Form; hadHealth: boolean }) {
  // null until the user toggles: then it follows "customised, or has errors".
  const [open, setOpen] = useState<boolean | null>(null)
  const panelId = useId()
  const rule = useWatch({ control: form.control, name: 'health' })?.rule
  const interval = useWatch({ control: form.control, name: 'interval_seconds' })
  const oneRunner = isOneRunner(useWatch({ control: form.control, name: 'policy' })?.mode)
  const hasError = !!form.formState.errors.health
  // A submit that leaves health errors, or new health errors arriving, reopen the section even after a toggle.
  const submitCount = form.formState.submitCount
  const [seen, setSeen] = useState({ submitCount, hasError })
  if (seen.submitCount !== submitCount || seen.hasError !== hasError) {
    setSeen({ submitCount, hasError })
    if (hasError) setOpen(null)
  }
  const shown = open ?? (hadHealth || hasError)
  const min = Number.isFinite(interval) ? minFreshness(interval) : undefined
  return (
    <div className="space-y-4 rounded-md border p-3">
      <button
        type="button"
        className="flex w-full items-center justify-between text-sm font-medium"
        aria-expanded={shown}
        aria-controls={panelId}
        onClick={() => setOpen(!shown)}
      >
        Health policy
        <span className="text-muted-foreground text-xs font-normal">{shown ? 'Hide' : 'Show'}</span>
      </button>
      {shown && (
        <div id={panelId} className="space-y-4">
          <p className="text-muted-foreground text-xs">
            {oneRunner
              ? 'One node runs each check, so health follows the newest run. The defaults suit most monitors.'
              : "How the nodes' verdicts combine into this monitor's health. The defaults suit most monitors."}
          </p>
          {!oneRunner && (
            <Select
              form={form}
              name="health.rule"
              label="Rule"
              options={HEALTH_RULES.map((r) => [r, HEALTH_RULE_LABELS[r]])}
              onChange={(r) => {
                if (r !== 'regions') form.setValue('health.regions', [])
              }}
            />
          )}
          {!oneRunner && rule === 'regions' && (
            <ParsedField
              control={form.control}
              name="health.regions"
              label="Health regions"
              hint="Comma-separated, 1 to 20 names."
              format={listText as never}
              parse={tokens}
            />
          )}
          <div className={oneRunner ? 'grid gap-4 sm:grid-cols-2' : 'grid gap-4 sm:grid-cols-3'}>
            <Text form={form} name="health.fail_after" label="Fail after" type="number" hint="Consecutive failures, 1 to 10" />
            <Text form={form} name="health.recover_after" label="Recover after" type="number" hint="Consecutive successes, 1 to 10" />
            {!oneRunner && <Text form={form} name="health.min_fresh" label="Minimum fresh verdicts" type="number" hint="1 to 1000" />}
          </div>
          <ParsedField
            control={form.control}
            name="health.freshness_seconds"
            label="Freshness window (seconds)"
            hint={`Empty uses three times the larger of the interval and 60 s.${min ? ` Otherwise ${min} to 604800.` : ''}`}
            format={((v: number | null | undefined) => (v == null ? '' : String(v))) as never}
            parse={(t) => (t.trim() === '' ? null : Number(t))}
          />
        </div>
      )}
    </div>
  )
}

export function MonitorForm({
  initial,
  submitLabel,
  pending,
  error,
  onSubmit,
  onCancel,
}: {
  initial: MonitorWrite
  submitLabel: string
  pending: boolean
  /** The last failed submit; field errors land on their fields. */
  error: unknown
  onSubmit: (body: MonitorWrite) => void
  onCancel?: () => void
}) {
  const form = useForm<MonitorFormValues, unknown, MonitorWrite>({ resolver: zodResolver(monitorWriteSchema), defaultValues: { ...initial, health: healthFormValues(initial.health) } })
  const fieldErrors = error instanceof ApiError ? error.fieldErrors : []

  useEffect(() => {
    if (error instanceof ApiError && error.fieldErrors.length > 0) applyFieldErrors(form, error, FIELD_MAP)
  }, [error, form])

  // Entries naming no form field (checked against the form's current values) get a notice.
  const unmatched: FieldError[] = fieldErrors.filter((fe) => !hasPath(form.getValues(), FIELD_MAP[fe.field as keyof typeof FIELD_MAP] ?? fe.field))

  const showNotice = error !== null && error !== undefined && !(error instanceof ApiError && error.fieldErrors.length > 0 && unmatched.length === 0)
  const checkType = useWatch({ control: form.control, name: 'check' }).type
  const nameId = useId()
  const typeId = useId()
  const enabledId = useId()
  const nameError = fieldMessage(form.formState.errors, 'name')

  return (
    <form className="space-y-4" noValidate onSubmit={form.handleSubmit((v) => onSubmit(toWriteBody(v, initial.health != null)))}>
      <Field label="Name" id={nameId} error={nameError}>
        <Input id={nameId} aria-invalid={nameError ? true : undefined} {...form.register('name')} />
      </Field>
      <Field label="Check type" id={typeId}>
        <NativeSelect
          id={typeId}
          value={checkType}
          onChange={(e) => form.setValue('check', defaultCheck(e.target.value as CheckType), { shouldValidate: form.formState.isSubmitted })}
        >
          {CHECK_TYPES.map((t) => (
            <option key={t} value={t}>
              {TYPE_LABELS[t]}
            </option>
          ))}
        </NativeSelect>
      </Field>
      <CheckFields form={form} />
      <div className="grid gap-4 sm:grid-cols-2">
        <Text form={form} name="interval_seconds" label="Interval (seconds)" type="number" hint="10 to 86400" />
        <Text form={form} name="timeout_ms" label="Timeout (ms)" type="number" hint="100 to 60000, at most the interval" />
      </div>
      <div className="flex items-center gap-2">
        <input id={enabledId} type="checkbox" {...form.register('enabled')} />
        <Label htmlFor={enabledId}>Enabled</Label>
      </div>
      <PolicyFields form={form} />
      <HealthFields form={form} hadHealth={initial.health != null && !isDefaultHealth(initial.health)} />
      {showNotice && <ProblemNotice error={error} />}
      {unmatched.length > 0 && (
        <ul className="text-destructive list-disc pl-5 text-sm">
          {unmatched.map((u) => (
            <li key={u.field}>
              <span className="font-mono">{u.field}</span>: {u.message}
            </li>
          ))}
        </ul>
      )}
      <div className="flex gap-2">
        <Button type="submit" disabled={pending}>
          {submitLabel}
        </Button>
        {onCancel && (
          <Button type="button" variant="outline" onClick={onCancel} disabled={pending}>
            Cancel
          </Button>
        )}
      </div>
    </form>
  )
}
