import { zodResolver } from '@hookform/resolvers/zod'
import { useQuery } from '@tanstack/react-query'
import { ArrowDownIcon, ArrowUpIcon, PlusIcon, Trash2Icon } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Controller, useFieldArray, useForm, useWatch, type UseFormReturn } from 'react-hook-form'
import { z } from 'zod'
import { ApiError, type FieldError } from '@/api/errors'
import { ConflictNotice } from '@/components/conflict-notice'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { monitorLabel, monitorNamesQuery } from '@/features/incidents/queries'
import { hasPath } from '@/lib/forms'
import { hasControl } from '@/lib/validation'
import { ProblemList, PublicSummaryView } from './overall'
import { hasControlBesidesNewline, homeUrlProblem, isHostname, LIMITS, normalizeHost, RESERVED_SLUGS } from './limits'
import {
  isDomainTaken,
  isLimitReached,
  isSlugTaken,
  isStale,
  useCreateStatusPage,
  usePreviewStatusPage,
  useSaveStatusPage,
  type StatusPage,
  type StatusPagePreview,
  type StatusPageWrite,
} from './queries'

const len = (s: string) => [...s].length

const nameField = (empty: string) =>
  z
    .string()
    .trim()
    .min(1, empty)
    .refine((t) => len(t) <= LIMITS.nameMax, `At most ${LIMITS.nameMax} characters`)
    .refine((t) => !hasControl(t), 'No control characters')

const schema = z
  .object({
    slug: z
      .string()
      .trim()
      .min(1, 'A slug is required')
      .refine((s) => !RESERVED_SLUGS.includes(s), 'That slug is reserved')
      .refine(
        (s) => RESERVED_SLUGS.includes(s) || LIMITS.slug.test(s),
        'Lowercase letters, digits and -; 2 to 63 characters, starting with a letter or digit',
      ),
    title: z
      .string()
      .trim()
      .min(1, 'A title is required')
      .refine((t) => len(t) <= LIMITS.titleMax, `At most ${LIMITS.titleMax} characters`)
      .refine((t) => !hasControl(t), 'No control characters'),
    description: z
      .string()
      .refine((t) => len(t) <= LIMITS.descriptionMax, `At most ${LIMITS.descriptionMax} characters`)
      .refine((t) => !hasControlBesidesNewline(t), 'No control characters besides line breaks'),
    home_url: z.string().trim().refine((v) => v === '' || homeUrlProblem(v) === null, {
      error: (i) => homeUrlProblem(String(i.input).trim()) ?? 'Not a valid URL',
    }),
    public: z.boolean(),
    uptime_days: z
      .string()
      .trim()
      .refine((v) => v === '' || (/^\d+$/.test(v) && Number(v) <= LIMITS.uptimeMax), `Between 0 and ${LIMITS.uptimeMax}`),
    domains: z.array(z.object({ value: z.string().trim().refine(isHostname, 'Not a valid hostname') })).max(LIMITS.domainsMax),
    sections: z
      .array(
        z.object({
          name: nameField('Give the section a name'),
          components: z
            .array(z.object({ monitor_id: z.string().min(1, 'Pick a monitor'), name: nameField('Give the component a name') }))
            .min(1, 'Add at least one component'),
        }),
      )
      .min(1, 'Add at least one section')
      .max(LIMITS.sectionsMax),
  })
  .superRefine((v, ctx) => {
    const seen = new Set<string>()
    v.domains.forEach((d, i) => {
      const h = normalizeHost(d.value)
      if (h && seen.has(h)) ctx.addIssue({ code: 'custom', path: ['domains', i, 'value'], message: 'Domains must be distinct' })
      seen.add(h)
    })
    const monitors = new Set<string>()
    let total = 0
    v.sections.forEach((s, i) =>
      s.components.forEach((c, j) => {
        total++
        if (!c.monitor_id) return
        if (monitors.has(c.monitor_id)) {
          ctx.addIssue({
            code: 'custom',
            path: ['sections', i, 'components', j, 'monitor_id'],
            message: 'Each monitor can appear once on a page',
          })
        }
        monitors.add(c.monitor_id)
      }),
    )
    if (total > LIMITS.componentsMax) {
      ctx.addIssue({ code: 'custom', path: ['sections'], message: `At most ${LIMITS.componentsMax} components on a page` })
    }
  })
type Values = z.infer<typeof schema>

const emptyComponent = { monitor_id: '', name: '' }

function defaults(p: StatusPage | undefined): Values {
  if (!p) {
    return {
      slug: '',
      title: '',
      description: '',
      home_url: '',
      public: false,
      uptime_days: '90',
      domains: [],
      sections: [{ name: '', components: [{ ...emptyComponent }] }],
    }
  }
  return {
    slug: p.slug,
    title: p.title,
    description: p.description,
    home_url: p.home_url ?? '',
    public: p.public,
    uptime_days: String(p.uptime_days),
    domains: p.domains.map((value) => ({ value })),
    sections: p.sections.map((s) => ({
      name: s.name,
      components: s.components.map((c) => ({ monitor_id: c.monitor_id, name: c.name })),
    })),
  }
}

function toWrite(v: Values): StatusPageWrite {
  const description = v.description.trim() === '' ? undefined : v.description
  return {
    slug: v.slug.trim(),
    title: v.title.trim(),
    ...(description !== undefined && { description }),
    ...(v.home_url.trim() && { home_url: v.home_url.trim() }),
    public: v.public,
    uptime_days: v.uptime_days.trim() === '' ? null : Number(v.uptime_days),
    domains: v.domains.map((d) => d.value.trim()),
    sections: v.sections.map((s) => ({
      name: s.name.trim(),
      components: s.components.map((c) => ({ monitor_id: c.monitor_id, name: c.name.trim() })),
    })),
  }
}

/** Shown when a write answers 412: the page changed on another node. Never overwrite silently. */
export function StaleNotice({ onReload }: { onReload: () => void }) {
  return (
    <Alert variant="destructive">
      <AlertTitle>This status page changed elsewhere</AlertTitle>
      <AlertDescription>
        <p>Your change was not saved. Reload to see the latest version, then make the change again.</p>
        <Button className="mt-2" size="sm" variant="outline" type="button" onClick={onReload}>
          Reload
        </Button>
      </AlertDescription>
    </Alert>
  )
}

/** A claim another page holds: the preview warns, a save is refused. Never blocks the form. */
function FieldWarning({ message }: { message?: string }) {
  return message ? (
    <p role="status" className="text-sm text-amber-600 dark:text-amber-400">
      {message}
    </p>
  ) : null
}

function FieldMessage({ message }: { message?: string }) {
  return message ? <p className="text-destructive text-sm">{message}</p> : null
}

/** The form's own paths for the server's: a domain is `domains.N` there and `domains.N.value` here. */
const LEAF = [
  /^(slug|title|description|home_url|uptime_days|public)$/,
  /^domains\.\d+\.value$/,
  /^sections\.\d+\.name$/,
  /^sections\.\d+\.components\.\d+\.(name|monitor_id)$/,
]
const formPath = (serverPath: string): string => serverPath.replace(/^(domains\.\d+)$/, '$1.value')

function SectionComponents({
  form,
  si,
  monitorNames,
  atComponentCap,
}: {
  form: UseFormReturn<Values>
  si: number
  monitorNames: Map<string, string | null> | undefined
  atComponentCap: boolean
}) {
  const { fields, append, remove, move } = useFieldArray({ control: form.control, name: `sections.${si}.components` })
  const errors = form.formState.errors.sections?.[si]?.components
  const n = si + 1
  return (
    <div className="space-y-2">
      {fields.map((f, ci) => {
        const m = ci + 1
        const e = errors?.[ci]
        return (
          <div key={f.id} className="bg-muted/40 space-y-2 rounded-lg border p-2">
            <div className="grid grid-cols-1 items-start gap-2 sm:grid-cols-[1fr_1fr_auto]">
              <div data-slot="field" className="min-w-0 space-y-1">
                <NativeSelect
                  aria-label={`Section ${n} component ${m} monitor`}
                  aria-invalid={!!e?.monitor_id}
                  {...form.register(`sections.${si}.components.${ci}.monitor_id`, {
                    onChange: (ev: { target: { value: string } }) => {
                      // A blank display name starts as the monitor's own name (which the API gave us).
                      const path = `sections.${si}.components.${ci}.name` as const
                      const id = ev.target.value
                      if (id && !form.getValues(path).trim()) {
                        form.setValue(path, monitorNames?.get(id) ?? '', { shouldDirty: true })
                      }
                    },
                  })}
                >
                  <option value="">Pick a monitor…</option>
                  {[...(monitorNames ?? [])].map(([id, name]) => (
                    <option key={id} value={id}>
                      {name ?? id.slice(0, 8)}
                    </option>
                  ))}
                  {/* A monitor already on the page stays selectable by short id when the list lacks it. */}
                  {f.monitor_id && !monitorNames?.has(f.monitor_id) && (
                    <option value={f.monitor_id}>{monitorLabel(monitorNames, f.monitor_id)}</option>
                  )}
                </NativeSelect>
                <FieldMessage message={e?.monitor_id?.message} />
              </div>
              <div data-slot="field" className="min-w-0 space-y-1">
                <Input
                  aria-label={`Section ${n} component ${m} name`}
                  placeholder="Name shown on the page"
                  aria-invalid={!!e?.name}
                  {...form.register(`sections.${si}.components.${ci}.name`)}
                />
                <FieldMessage message={e?.name?.message} />
              </div>
              <div className="flex gap-1">
                <Button
                  type="button"
                  variant="outline"
                  size="icon-sm"
                  aria-label={`Move component ${m} of section ${n} up`}
                  disabled={ci === 0}
                  onClick={() => move(ci, ci - 1)}
                >
                  <ArrowUpIcon />
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  size="icon-sm"
                  aria-label={`Move component ${m} of section ${n} down`}
                  disabled={ci === fields.length - 1}
                  onClick={() => move(ci, ci + 1)}
                >
                  <ArrowDownIcon />
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  size="icon-sm"
                  aria-label={`Remove component ${m} of section ${n}`}
                  disabled={fields.length === 1}
                  onClick={() => remove(ci)}
                >
                  <Trash2Icon />
                </Button>
              </div>
            </div>
          </div>
        )
      })}
      <Button
        type="button"
        variant="outline"
        size="sm"
        disabled={atComponentCap}
        onClick={() => append({ ...emptyComponent })}
        aria-label={`Add component to section ${n}`}
      >
        <PlusIcon /> Add component
      </Button>
      {atComponentCap && <p className="text-muted-foreground text-xs">A page shows at most {LIMITS.componentsMax} components.</p>}
    </div>
  )
}

function PageFormBody({
  page,
  onDone,
  onReload,
}: {
  page: StatusPage | undefined
  onDone: () => void
  onReload: () => void
}) {
  const create = useCreateStatusPage()
  const save = useSaveStatusPage()
  const preview = usePreviewStatusPage()
  const names = useQuery(monitorNamesQuery())
  const form = useForm<Values>({ resolver: zodResolver(schema), defaultValues: defaults(page) })
  const sections = useFieldArray({ control: form.control, name: 'sections' })
  const domains = useFieldArray({ control: form.control, name: 'domains' })
  const watched = useWatch({ control: form.control, name: 'sections' })
  const domainValues = useWatch({ control: form.control, name: 'domains' })
  const [error, setError] = useState<unknown>(null)
  const [unmatched, setUnmatched] = useState<FieldError[]>([])
  const [pageProblem, setPageProblem] = useState<string[]>([])
  const errors = form.formState.errors
  const pending = create.isPending || save.isPending || preview.isPending
  const [previewed, setPreviewed] = useState<StatusPagePreview | null>(null)
  /** Claim clashes the preview found: `slug`, or `domain:<normalized name>` so a row move or removal can't misplace one. */
  const [warnings, setWarnings] = useState<Record<string, string>>({})
  const [otherClaims, setOtherClaims] = useState<string[]>([])
  const [focusReq, setFocusReq] = useState<string | null>(null)
  const requestFocus = setFocusReq
  // Focus the first errored field once the form is enabled again (a disabled field can't take focus).
  useEffect(() => {
    if (focusReq && !pending) form.setFocus(focusReq as never)
  }, [focusReq, pending, form])
  const hasErrors = Object.keys(errors).length > 0 || unmatched.length > 0 || pageProblem.length > 0
  const total = (watched ?? []).reduce((n, s) => n + (s?.components?.length ?? 0), 0)

  /** Server paths index the submitted body, which is the form's current order: map them by index, right now. */
  function applyServerErrors(e: ApiError): FieldError[] {
    const values = form.getValues() as unknown as Record<string, unknown>
    const left: FieldError[] = []
    let firstMapped: string | undefined
    for (const fe of e.fieldErrors) {
      const path = formPath(fe.field)
      if (LEAF.some((r) => r.test(path)) && hasPath(values, path)) {
        form.setError(path as never, { type: 'server', message: fe.message })
        firstMapped ??= path
      } else left.push(fe)
    }
    if (firstMapped) requestFocus(firstMapped)
    // `page` is the whole document being over its size limit: the server's message says by how much.
    setPageProblem(left.filter((f) => f.field === 'page').map((f) => f.message))
    return left.filter((f) => f.field !== 'page')
  }

  /** Puts each `conflicts[]` entry (path `slug` or `domains.N`) on its field. False when none could be placed. */
  function applyConflicts(e: ApiError): boolean {
    const values = form.getValues() as unknown as Record<string, unknown>
    const left: FieldError[] = []
    let first: string | undefined
    for (const c of e.conflicts) {
      const path = formPath(c.path)
      if ((path === 'slug' || /^domains\.\d+\.value$/.test(path)) && hasPath(values, path)) {
        form.setError(path as never, { type: 'server', message: `“${c.value}” is taken by another page` })
        first ??= path
      } else left.push({ field: c.path, message: `“${c.value}” is taken by another page` })
    }
    if (!first) return false
    requestFocus(first)
    if (left.length > 0) setUnmatched(left)
    return true
  }

  async function runPreview(v: Values) {
    setError(null)
    setUnmatched([])
    requestFocus(null)
    setPageProblem([])
    setWarnings({})
    setOtherClaims([])
    setPreviewed(null)
    try {
      const r = await preview.mutateAsync({ id: page?.id, body: toWrite(v) })
      const w: Record<string, string> = {}
      const other: string[] = []
      for (const c of r.conflicts) {
        const msg = `“${c.value}” is owned by another page: saving this would be refused.`
        // By value first (it follows a row through edits); the API's path covers a value stored differently from what was typed.
        const byValue = c.field === 'domain' ? v.domains.findIndex((d) => normalizeHost(d.value) === c.value) : -1
        const n = /^domains\.(\d+)$/.exec(c.path)
        const byPath = byValue < 0 && n ? Number(n[1]) : -1
        const row = byValue >= 0 ? byValue : byPath < v.domains.length ? byPath : -1
        if (c.field === 'slug' || c.path === 'slug') w.slug = msg
        else if (row >= 0) w[`domain:${normalizeHost(v.domains[row].value)}`] = msg
        else other.push(msg)
      }
      setWarnings(w)
      setOtherClaims(other)
      setPreviewed(r)
    } catch (e) {
      // Only spec or monitor errors are 422s: they land on the fields, exactly as a save's do.
      if (e instanceof ApiError && e.fieldErrors.length > 0) {
        const left = applyServerErrors(e)
        if (left.length > 0) setUnmatched(left)
        return
      }
      setError(e)
    }
  }

  async function submit(v: Values) {
    setWarnings({})
    setError(null)
    setUnmatched([])
    requestFocus(null)
    setPageProblem([])
    const body = toWrite(v)
    try {
      // The edit's ETag is the one the form was opened with: a newer one elsewhere must fail with 412.
      if (page) await save.mutateAsync({ id: page.id, etag: page.etag, body })
      else await create.mutateAsync(body)
      onDone()
    } catch (e) {
      if ((isSlugTaken(e) || isDomainTaken(e)) && e.conflicts.length > 0 && applyConflicts(e)) return
      if (isSlugTaken(e)) {
        form.setError('slug', { type: 'server', message: e.detail ?? e.title })
        requestFocus('slug')
        return
      }
      if (isDomainTaken(e)) {
        // `detail` is "the domain {name} is taken by another page", the normalized name: match it as a whole word, so
        // `a.example.com` is never taken for part of `aa.example.com`.
        const words = (e.detail ?? '').split(/\s+/)
        const i = v.domains.findIndex((d) => words.includes(normalizeHost(d.value)))
        if (i >= 0) {
          form.setError(`domains.${i}.value`, { type: 'server', message: e.detail ?? e.title })
          requestFocus(`domains.${i}.value`)
        } else setError(e)
        return
      }
      if (e instanceof ApiError && e.fieldErrors.length > 0) {
        const left = applyServerErrors(e)
        if (left.length > 0) setUnmatched(left)
        return
      }
      setError(e)
    }
  }

  return (
    <form onSubmit={form.handleSubmit(submit)} noValidate>
      <fieldset disabled={pending} className="min-w-0 space-y-4">
      <div data-slot="field" className="space-y-1.5">
        <Label htmlFor="sp-slug">Slug</Label>
        <Input id="sp-slug" autoFocus autoComplete="off" aria-invalid={!!errors.slug} {...form.register('slug')} />
        <FieldMessage message={errors.slug?.message} />
        <FieldWarning message={warnings.slug} />
        <p className="text-muted-foreground text-xs">The page’s path, /slug. Unique among pages, drafts included.</p>
      </div>
      <div data-slot="field" className="space-y-1.5">
        <Label htmlFor="sp-title">Title</Label>
        <Input id="sp-title" aria-invalid={!!errors.title} {...form.register('title')} />
        <FieldMessage message={errors.title?.message} />
      </div>
      <div data-slot="field" className="space-y-1.5">
        <Label htmlFor="sp-description">Description</Label>
        <Textarea id="sp-description" rows={3} aria-invalid={!!errors.description} {...form.register('description')} />
        <FieldMessage message={errors.description?.message} />
      </div>
      <div data-slot="field" className="space-y-1.5">
        <Label htmlFor="sp-home">Home URL</Label>
        <Input id="sp-home" inputMode="url" autoComplete="off" aria-invalid={!!errors.home_url} {...form.register('home_url')} />
        <FieldMessage message={errors.home_url?.message} />
      </div>
      <div className="flex flex-wrap items-start gap-6">
        <Controller
          control={form.control}
          name="public"
          render={({ field }) => (
            <div className="flex items-center gap-2 pt-6 text-sm">
              <Checkbox id="sp-public" checked={field.value} onCheckedChange={(c) => field.onChange(c === true)} />
              <label htmlFor="sp-public">Published</label>
            </div>
          )}
        />
        <div data-slot="field" className="w-32 space-y-1.5">
          <Label htmlFor="sp-uptime">Uptime days</Label>
          <Input id="sp-uptime" type="number" min={0} max={LIMITS.uptimeMax} aria-invalid={!!errors.uptime_days} {...form.register('uptime_days')} />
          <FieldMessage message={errors.uptime_days?.message} />
        </div>
      </div>
      <p className="text-muted-foreground -mt-2 text-xs">
        Unpublished pages are drafts: the public listener never serves them. 0 uptime days hides the uptime bars. Leave blank for the default of 90.
      </p>

      <fieldset className="min-w-0 space-y-2">
        <legend className="text-sm leading-none font-medium">Domains</legend>
        {domains.fields.map((f, i) => (
          <div key={f.id} data-slot="field" className="space-y-1">
            <div className="flex gap-2">
              <Input
                aria-label={`Domain ${i + 1}`}
                autoComplete="off"
                aria-invalid={!!errors.domains?.[i]?.value}
                placeholder="status.example.com"
                {...form.register(`domains.${i}.value`)}
              />
              <Button type="button" variant="outline" size="icon" aria-label={`Remove domain ${i + 1}`} onClick={() => domains.remove(i)}>
                <Trash2Icon />
              </Button>
            </div>
            <FieldMessage message={errors.domains?.[i]?.value?.message} />
            <FieldWarning message={warnings[`domain:${normalizeHost(domainValues?.[i]?.value ?? '')}`]} />
          </div>
        ))}
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={domains.fields.length >= LIMITS.domainsMax}
          onClick={() => domains.append({ value: '' })}
        >
          <PlusIcon /> Add domain
        </Button>
        <p className="text-muted-foreground text-xs">Up to {LIMITS.domainsMax} hostnames that serve this page at /.</p>
      </fieldset>

      <fieldset className="min-w-0 space-y-3">
        <legend className="text-sm leading-none font-medium">Sections</legend>
        {sections.fields.map((f, si) => {
          const n = si + 1
          return (
            <div key={f.id} className="space-y-2 rounded-lg border p-3">
              <div className="grid grid-cols-1 items-start gap-2 sm:grid-cols-[1fr_auto]">
                <div data-slot="field" className="min-w-0 space-y-1">
                  <Input
                    aria-label={`Section ${n} name`}
                    placeholder="Section name"
                    aria-invalid={!!errors.sections?.[si]?.name}
                    {...form.register(`sections.${si}.name`)}
                  />
                  <FieldMessage message={errors.sections?.[si]?.name?.message} />
                </div>
                <div className="flex gap-1">
                  <Button
                    type="button"
                    variant="outline"
                    size="icon"
                    aria-label={`Move section ${n} up`}
                    disabled={si === 0}
                    onClick={() => sections.move(si, si - 1)}
                  >
                    <ArrowUpIcon />
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    size="icon"
                    aria-label={`Move section ${n} down`}
                    disabled={si === sections.fields.length - 1}
                    onClick={() => sections.move(si, si + 1)}
                  >
                    <ArrowDownIcon />
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    size="icon"
                    aria-label={`Remove section ${n}`}
                    disabled={sections.fields.length === 1}
                    onClick={() => sections.remove(si)}
                  >
                    <Trash2Icon />
                  </Button>
                </div>
              </div>
              <SectionComponents form={form} si={si} monitorNames={names.data} atComponentCap={total >= LIMITS.componentsMax} />
            </div>
          )
        })}
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={sections.fields.length >= LIMITS.sectionsMax}
          onClick={() => sections.append({ name: '', components: [{ ...emptyComponent }] })}
        >
          <PlusIcon /> Add section
        </Button>
        <FieldMessage message={errors.sections?.message ?? errors.sections?.root?.message} />
        <p className="text-muted-foreground text-xs">
          1 to {LIMITS.sectionsMax} sections, each with at least one component. Each monitor appears once on a page.
        </p>
      </fieldset>

      {isStale(error) ? (
        <StaleNotice onReload={onReload} />
      ) : isLimitReached(error) ? (
        <ConflictNotice error={error} what="status page summary" />
      ) : (
        error != null && <ProblemNotice error={error} />
      )}
      {pageProblem.length > 0 && (
        <Alert variant="destructive">
          <AlertTitle>The page is too big</AlertTitle>
          <AlertDescription>
            {pageProblem.map((m) => (
              <p key={m}>{m}</p>
            ))}
          </AlertDescription>
        </Alert>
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
      {previewed && (
        <div role="region" aria-label="Preview of your changes (not saved)" className="space-y-3 rounded-lg border p-3">
          <h3 className="font-medium">Preview of your changes (not saved)</h3>
          <p className="text-muted-foreground text-xs">
            What the public page would show with the values as they were when you pressed Preview changes.
          </p>
          <PublicSummaryView summary={previewed.summary} />
          <p className="text-sm">
            Size: {previewed.size.bytes} of {previewed.size.max_bytes} bytes
          </p>
          {previewed.problems.length > 0 && (
            <div className="text-sm">
              <ProblemList problems={previewed.problems} />
            </div>
          )}
          {otherClaims.map((m) => (
            <FieldWarning key={m} message={m} />
          ))}
        </div>
      )}
      {hasErrors && <p className="text-destructive text-sm">Some fields need attention: see above.</p>}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onDone}>
          Cancel
        </Button>
        <Button type="button" variant="outline" disabled={pending} onClick={form.handleSubmit(runPreview)}>
          Preview changes
        </Button>
        <Button type="submit" disabled={pending}>
          {page ? 'Save changes' : 'Create status page'}
        </Button>
      </DialogFooter>
      </fieldset>
    </form>
  )
}

/**
 * Create a status page (no `page`) or replace one. The edit is based on the `page` snapshot it was opened with, so its
 * ETag stays fixed even if a background refetch brings a newer one.
 */
export function StatusPageDialog({
  open,
  onOpenChange,
  page,
  onReload,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  page?: StatusPage
  onReload: () => void
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{page ? 'Edit status page' : 'New status page'}</DialogTitle>
          <DialogDescription>
            What the page shows: its address, and the monitors in sections, under the names visitors see.
          </DialogDescription>
        </DialogHeader>
        <PageFormBody page={page} onDone={() => onOpenChange(false)} onReload={onReload} />
      </DialogContent>
    </Dialog>
  )
}
