import { zodResolver } from '@hookform/resolvers/zod'
import { useQuery } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { Controller, useForm, useWatch } from 'react-hook-form'
import { z } from 'zod'
import { ApiError, type FieldError } from '@/api/errors'
import { ConflictNotice } from '@/components/conflict-notice'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import { hasControlBesidesNewline } from '@/features/status-pages/limits'
import { instantToLocal, instantToSend, localToInstant } from '@/features/maintenance/times'
import { hasControl } from '@/lib/validation'
import { useAnnouncementAccess } from './edit-access'
import { LIMITS } from './limits'
import {
  announcementQuery,
  isLimitReached,
  isStale,
  useCreateAnnouncement,
  useSaveAnnouncement,
  type Announcement,
  type AnnouncementWrite,
} from './queries'

const len = (s: string) => [...s].length
const DAY_MS = 86_400_000

const schema = z
  .object({
    title: z
      .string()
      .trim()
      .min(1, 'A title is required')
      .refine((t) => len(t) <= LIMITS.titleMax, `At most ${LIMITS.titleMax} characters`)
      .refine((t) => !hasControl(t), 'No control characters'),
    body: z
      .string()
      .refine((t) => t.trim().length > 0, 'A body is required')
      .refine((t) => len(t) <= LIMITS.bodyMax, `At most ${LIMITS.bodyMax} characters`)
      .refine((t) => !hasControlBesidesNewline(t), 'No control characters besides line breaks'),
    severity: z.enum(['info', 'warning', 'critical']),
    mode: z.enum(['all', 'selected']),
    pages: z.array(z.string()),
    published: z.boolean(),
    notify: z.boolean(),
    starts: z.string(),
    ends: z.string(),
  })
  .superRefine((v, ctx) => {
    if (v.mode === 'selected') {
      if (v.pages.length === 0) ctx.addIssue({ code: 'custom', path: ['pages'], message: 'Pick at least one page' })
      else if (v.pages.length > LIMITS.pagesMax) {
        ctx.addIssue({ code: 'custom', path: ['pages'], message: `At most ${LIMITS.pagesMax} pages` })
      }
    }
    const skipped = 'That local time does not exist (the clocks change then): pick another'
    const startsAt = v.starts ? localToInstant(v.starts) : null
    const endsAt = v.ends ? localToInstant(v.ends) : null
    if (v.starts && !startsAt) ctx.addIssue({ code: 'custom', path: ['starts'], message: skipped })
    if (v.ends && !endsAt) ctx.addIssue({ code: 'custom', path: ['ends'], message: skipped })
    if (startsAt && endsAt) {
      const span = Date.parse(endsAt) - Date.parse(startsAt)
      if (span <= 0) ctx.addIssue({ code: 'custom', path: ['ends'], message: 'The end must be after the start' })
      else if (span > LIMITS.maxWindowDays * DAY_MS) {
        ctx.addIssue({ code: 'custom', path: ['ends'], message: `A window lasts at most ${LIMITS.maxWindowDays} days` })
      }
    }
  })
type Values = z.infer<typeof schema>

function defaults(a: Announcement | undefined): Values {
  if (!a) {
    return { title: '', body: '', severity: 'info', mode: 'all', pages: [], published: false, notify: false, starts: '', ends: '' }
  }
  return {
    title: a.title,
    body: a.body,
    severity: a.severity,
    mode: a.pages === 'all' ? 'all' : 'selected',
    pages: a.pages === 'all' ? [] : a.pages,
    published: a.published,
    notify: a.notify,
    starts: a.starts_at ? instantToLocal(a.starts_at) : '',
    ends: a.ends_at ? instantToLocal(a.ends_at) : '',
  }
}

/** The whole announcement: a PUT replaces it, so an empty window is an explicit null. */
function toWrite(v: Values, original: Announcement | undefined): AnnouncementWrite {
  return {
    title: v.title.trim(),
    body: v.body,
    severity: v.severity,
    pages: v.mode === 'all' ? 'all' : v.pages,
    published: v.published,
    notify: v.notify,
    // The schema has checked both conversions. A time the user did not touch is sent as the API had it (seconds and all).
    starts_at: v.starts ? instantToSend(v.starts, original?.starts_at) : null,
    ends_at: v.ends ? instantToSend(v.ends, original?.ends_at) : null,
  }
}

/** Shown when a write answers 412: the announcement changed on another node. Never overwrite silently. */
export function StaleNotice({ onReload }: { onReload: () => void }) {
  return (
    <Alert variant="destructive">
      <AlertTitle>This announcement changed elsewhere</AlertTitle>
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

/** The form's own names for the server's fields. */
const RENAMED: Record<string, 'starts' | 'ends'> = { starts_at: 'starts', ends_at: 'ends' }
// Only fields with an inline error display: a server error on any other path lands in the visible unmatched list.
const DIRECT = /^(title|body|severity|pages)$/

function FormBody({ announcement, onDone, onReload }: { announcement: Announcement | undefined; onDone: () => void; onReload: () => void }) {
  const access = useAnnouncementAccess()
  const create = useCreateAnnouncement()
  const save = useSaveAnnouncement()
  const form = useForm<Values>({ resolver: zodResolver(schema), defaultValues: defaults(announcement) })
  const [error, setError] = useState<unknown>(null)
  const [unmatched, setUnmatched] = useState<FieldError[]>([])
  const [sizeProblem, setSizeProblem] = useState<string[]>([])
  /** Server errors on `pages.N`, by the page id they were sent for (the form's order may change after). */
  const [pageErrors, setPageErrors] = useState<Record<string, string>>({})
  const [focusReq, setFocusReq] = useState<string | null>(null)
  const errors = form.formState.errors
  const pending = create.isPending || save.isPending
  const mode = useWatch({ control: form.control, name: 'mode' })
  const picked = useWatch({ control: form.control, name: 'pages' })
  // Focus the first errored field once the form is enabled again (a disabled field can't take focus).
  useEffect(() => {
    if (focusReq && !pending) form.setFocus(focusReq as never)
  }, [focusReq, pending, form])
  const hasErrors =
    Object.keys(errors).length > 0 || unmatched.length > 0 || sizeProblem.length > 0 || Object.keys(pageErrors).length > 0

  const known = new Map((access.pages ?? []).map((p) => [p.id, p]))
  const labelOf = (id: string): string => {
    const p = known.get(id)
    if (p) return `${p.title} (${p.slug})`
    const fromApi = announcement && announcement.pages !== 'all' ? announcement.page_labels?.find((l) => l.id === id) : undefined
    if (fromApi) return `${fromApi.title} (${fromApi.slug})`
    return access.canPages ? `Missing page ${id.slice(0, 8)}` : `Page ${id.slice(0, 8)} (not visible)`
  }
  // Every page we can pick, then any already picked that the list lacks (deleted since) so it can be dropped.
  const rows = [...(access.pages ?? []).map((p) => p.id), ...picked.filter((id) => !known.has(id))]
  const onlyPicked = !access.canPages

  /** Server paths index the submitted body, which is what `sent` holds: map them by it, right now. */
  function applyServerErrors(e: ApiError, sent: string[]): FieldError[] {
    const left: FieldError[] = []
    const byPage: Record<string, string> = {}
    let firstMapped: string | undefined
    for (const fe of e.fieldErrors) {
      const m = /^pages\.(\d+)$/.exec(fe.field)
      const renamed = RENAMED[fe.field]
      if (m && sent[Number(m[1])]) {
        byPage[sent[Number(m[1])]] = fe.message
        firstMapped ??= 'pages'
      } else if (renamed) {
        form.setError(renamed, { type: 'server', message: fe.message })
        firstMapped ??= renamed
      } else if (DIRECT.test(fe.field)) {
        form.setError(fe.field as 'title', { type: 'server', message: fe.message })
        firstMapped ??= fe.field
      } else left.push(fe)
    }
    setPageErrors(byPage)
    if (firstMapped && firstMapped !== 'pages') setFocusReq(firstMapped)
    // `announcement` is the whole document being over its size limit: the server's message says by how much.
    setSizeProblem(left.filter((f) => f.field === 'announcement').map((f) => f.message))
    return left.filter((f) => f.field !== 'announcement')
  }

  async function submit(v: Values) {
    setError(null)
    setUnmatched([])
    setFocusReq(null)
    setSizeProblem([])
    setPageErrors({})
    const body = toWrite(v, announcement)
    const sent = Array.isArray(body.pages) ? body.pages : []
    try {
      // The edit's ETag is the one the form was opened with: a newer one elsewhere must fail with 412.
      if (announcement) await save.mutateAsync({ id: announcement.id, etag: announcement.etag, body })
      else await create.mutateAsync(body)
      onDone()
    } catch (e) {
      if (e instanceof ApiError && e.fieldErrors.length > 0) {
        const left = applyServerErrors(e, sent)
        if (left.length > 0) setUnmatched(left)
        return
      }
      setError(e)
    }
  }

  function togglePage(id: string, on: boolean) {
    const cur = form.getValues('pages')
    form.setValue('pages', on ? [...cur, id] : cur.filter((x) => x !== id), { shouldDirty: true, shouldValidate: form.formState.isSubmitted })
    setPageErrors(({ [id]: _drop, ...rest }) => rest)
  }

  return (
    <form onSubmit={form.handleSubmit(submit)} noValidate>
      <fieldset disabled={pending} className="min-w-0 space-y-4">
        <div data-slot="field" className="space-y-1.5">
          <Label htmlFor="an-title">Title</Label>
          <Input id="an-title" autoFocus aria-invalid={!!errors.title} {...form.register('title')} />
          <FieldMessage message={errors.title?.message} />
        </div>
        <div data-slot="field" className="space-y-1.5">
          <Label htmlFor="an-body">Body</Label>
          <Textarea id="an-body" rows={5} aria-invalid={!!errors.body} {...form.register('body')} />
          <FieldMessage message={errors.body?.message} />
          <p className="text-muted-foreground text-xs">
            Plain text: line breaks make paragraphs, and web addresses become links on the status pages. No Markdown or HTML.
          </p>
        </div>
        <div data-slot="field" className="w-40 space-y-1.5">
          <Label htmlFor="an-severity">Severity</Label>
          <NativeSelect id="an-severity" aria-invalid={!!errors.severity} {...form.register('severity')}>
            <option value="info">info</option>
            <option value="warning">warning</option>
            <option value="critical">critical</option>
          </NativeSelect>
          <FieldMessage message={errors.severity?.message} />
        </div>

        <fieldset className="space-y-2">
          <legend className="text-sm leading-none font-medium">Shown on</legend>
          <div className="flex flex-wrap gap-6 text-sm">
            <label className="flex items-center gap-2" htmlFor="an-mode-all">
              <input id="an-mode-all" type="radio" value="all" {...form.register('mode')} />
              All pages
            </label>
            <label className="flex items-center gap-2" htmlFor="an-mode-selected">
              <input
                id="an-mode-selected"
                type="radio"
                value="selected"
                disabled={!access.canPages && picked.length === 0}
                {...form.register('mode')}
              />
              Selected pages
            </label>
          </div>
          <p className="text-muted-foreground text-xs">
            All pages means every published page, including ones created later. Or pick 1 to {LIMITS.pagesMax}.
          </p>
          {!access.canPages && <p className="text-muted-foreground text-xs">Picking specific pages needs status_pages:read.</p>}
          {mode === 'selected' && (
            <ul className="space-y-1 rounded-lg border p-2">
              {(onlyPicked ? picked : rows).map((id) => {
                const on = picked.includes(id)
                return (
                  <li key={id} data-slot="field" className="space-y-0.5">
                    <div className="flex items-center gap-2 text-sm">
                      <Checkbox
                        id={`an-page-${id}`}
                        checked={on}
                        disabled={!on && picked.length >= LIMITS.pagesMax}
                        onCheckedChange={(c) => togglePage(id, c === true)}
                      />
                      <label htmlFor={`an-page-${id}`}>{labelOf(id)}</label>
                    </div>
                    <FieldMessage message={pageErrors[id]} />
                  </li>
                )
              })}
              {rows.length === 0 && !onlyPicked && <li className="text-muted-foreground text-sm">There are no status pages yet.</li>}
            </ul>
          )}
          <FieldMessage message={errors.pages?.message ?? errors.pages?.root?.message} />
        </fieldset>

        <div className="flex flex-wrap gap-6">
          <Controller
            control={form.control}
            name="published"
            render={({ field }) => (
              <div className="flex items-center gap-2 text-sm">
                <Checkbox id="an-published" checked={field.value} onCheckedChange={(c) => field.onChange(c === true)} />
                <label htmlFor="an-published">Published</label>
              </div>
            )}
          />
          <Controller
            control={form.control}
            name="notify"
            render={({ field }) => (
              <div className="flex items-center gap-2 text-sm">
                <Checkbox id="an-notify" checked={field.value} onCheckedChange={(c) => field.onChange(c === true)} />
                <label htmlFor="an-notify">Notify when first published</label>
              </div>
            )}
          />
        </div>
        <p className="text-muted-foreground -mt-2 text-xs">
          Unpublished announcements are drafts, shown nowhere. Notifications go out once, when it is first published, and not
          again for later edits.
        </p>

        <div className="grid gap-4 sm:grid-cols-2">
          <div data-slot="field" className="space-y-1.5">
            <Label htmlFor="an-starts">Starts (optional)</Label>
            <Input id="an-starts" type="datetime-local" aria-invalid={!!errors.starts} {...form.register('starts')} />
            <FieldMessage message={errors.starts?.message} />
          </div>
          <div data-slot="field" className="space-y-1.5">
            <Label htmlFor="an-ends">Ends (optional)</Label>
            <Input id="an-ends" type="datetime-local" aria-invalid={!!errors.ends} {...form.register('ends')} />
            <FieldMessage message={errors.ends?.message} />
          </div>
        </div>
        <p className="text-muted-foreground -mt-2 text-xs">
          Times are in your local time ({Intl.DateTimeFormat().resolvedOptions().timeZone}) and are stored as UTC. Without a
          start it shows at once; without an end it stays until expired. A window lasts at most {LIMITS.maxWindowDays} days.
        </p>

        {announcement && announcement.problems.length > 0 && (
          <Alert role="status">
            <AlertTitle>Problems</AlertTitle>
            <AlertDescription>
              <ul className="list-disc pl-5">
                {announcement.problems.map((p) => (
                  <li key={`${p.code}:${p.path}`}>
                    <Badge variant="outline">{p.code}</Badge> <span className="font-mono text-xs">{p.path}</span>
                    <div>{p.message}</div>
                  </li>
                ))}
              </ul>
            </AlertDescription>
          </Alert>
        )}
        {isStale(error) ? (
          <StaleNotice onReload={onReload} />
        ) : isLimitReached(error) ? (
          <ConflictNotice error={error} what="announcement summary" />
        ) : (
          error != null && <ProblemNotice error={error} />
        )}
        {sizeProblem.length > 0 && (
          <Alert variant="destructive">
            <AlertTitle>The announcement is too big</AlertTitle>
            <AlertDescription>
              {sizeProblem.map((m) => (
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
        {hasErrors && <p className="text-destructive text-sm">Some fields need attention: see above.</p>}
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onDone}>
            Cancel
          </Button>
          <Button type="submit" disabled={pending}>
            {announcement ? 'Save changes' : 'Create announcement'}
          </Button>
        </DialogFooter>
      </fieldset>
    </form>
  )
}

/** Editing replaces every field: read the announcement fresh and keep that version (its ETag) for as long as the form is open. */
function EditBody({ id, onDone, onReload }: { id: string; onDone: () => void; onReload: () => void }) {
  const detail = useQuery({ ...announcementQuery(id), refetchOnMount: 'always' })
  if (detail.isError && detail.isFetchedAfterMount) return <ProblemNotice error={detail.error} />
  if (!detail.data || !detail.isFetchedAfterMount) return <Skeleton className="h-60 w-full" />
  return <Snapshot announcement={detail.data} onDone={onDone} onReload={onReload} />
}

/** The version the form was opened with: a background refetch must not change its fields or ETag. */
function Snapshot({ announcement, onDone, onReload }: { announcement: Announcement; onDone: () => void; onReload: () => void }) {
  const [opened] = useState(announcement)
  return <FormBody announcement={opened} onDone={onDone} onReload={onReload} />
}

/** Create an announcement (no `id`) or replace one. */
export function AnnouncementDialog({
  open,
  onOpenChange,
  id,
  onReload,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  id?: string
  onReload: () => void
}) {
  const done = () => onOpenChange(false)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90vh] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{id ? 'Edit announcement' : 'New announcement'}</DialogTitle>
          <DialogDescription>A notice that status pages show while it is active.</DialogDescription>
        </DialogHeader>
        {id ? <EditBody id={id} onDone={done} onReload={onReload} /> : <FormBody announcement={undefined} onDone={done} onReload={onReload} />}
      </DialogContent>
    </Dialog>
  )
}
