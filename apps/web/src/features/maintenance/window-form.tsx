import { zodResolver } from '@hookform/resolvers/zod'
import { useQuery } from '@tanstack/react-query'
import { useState } from 'react'
import { Controller, useForm } from 'react-hook-form'
import { z } from 'zod'
import { ApiError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import { MonitorPicker } from '@/features/incidents/monitor-picker'
import { incidentQuery, type IncidentResponse } from '@/features/incidents/queries'
import { applyFieldErrors } from '@/lib/forms'
import {
  isMaintenanceEnded,
  useRescheduleMaintenance,
  useScheduleMaintenance,
  type MaintenanceWrite,
} from './queries'
import { instantToLocal, instantToSend, localToInstant, windowProblems } from './times'
import { hasControl } from '@/lib/validation'


const schema = z
  .object({
    title: z
      .string()
      .trim()
      .min(1, 'A title is required')
      .max(200, 'At most 200 characters')
      .refine((t) => !hasControl(t), 'No control characters'),
    monitors: z.array(z.string()).min(1, 'Pick at least one monitor').max(20, 'At most 20 monitors'),
    starts: z.string(),
    ends: z.string(),
    message: z.string().max(1500, 'At most 1500 characters'),
  })
  .superRefine((v, ctx) => {
    const startsAt = localToInstant(v.starts)
    const endsAt = localToInstant(v.ends)
    const skipped = 'That local time does not exist (the clocks change then): pick another'
    if (!v.starts) ctx.addIssue({ code: 'custom', path: ['starts'], message: 'A start is required' })
    else if (!startsAt) ctx.addIssue({ code: 'custom', path: ['starts'], message: skipped })
    if (!v.ends) ctx.addIssue({ code: 'custom', path: ['ends'], message: 'An end is required' })
    else if (!endsAt) ctx.addIssue({ code: 'custom', path: ['ends'], message: skipped })
    if (!startsAt || !endsAt) return
    const p = windowProblems({ startsAt, endsAt, now: Date.now() })
    if (p.starts) ctx.addIssue({ code: 'custom', path: ['starts'], message: p.starts })
    if (p.ends) ctx.addIssue({ code: 'custom', path: ['ends'], message: p.ends })
  })
type Values = z.infer<typeof schema>

/** Shown when the API says the window ended or was cancelled (409 `maintenance-ended`). */
export function MaintenanceEndedNotice() {
  return (
    <Alert role="status">
      <AlertTitle>That window can’t be changed any more</AlertTitle>
      <AlertDescription>
        <p>This maintenance window has already ended or was cancelled, so it can’t be changed.</p>
        <p>The list has been refreshed.</p>
      </AlertDescription>
    </Alert>
  )
}

/** The start of the next hour, in the browser's local time. */
function nextHour(now: number): Date {
  const d = new Date(now)
  d.setHours(d.getHours() + 1, 0, 0, 0)
  return d
}

function defaults(win: IncidentResponse | undefined, message: string): Values {
  if (win?.window) {
    return {
      title: win.title ?? '',
      monitors: win.monitors,
      starts: instantToLocal(win.window.starts_at),
      ends: instantToLocal(win.window.ends_at),
      message,
    }
  }
  const start = nextHour(Date.now())
  const end = new Date(start.getTime() + 3_600_000)
  return {
    title: '',
    monitors: [],
    starts: instantToLocal(start.toISOString()),
    ends: instantToLocal(end.toISOString()),
    message: '',
  }
}

function WindowFormBody({
  win,
  message,
  onDone,
}: {
  win: IncidentResponse | undefined
  message: string
  onDone: () => void
}) {
  const schedule = useScheduleMaintenance()
  const reschedule = useRescheduleMaintenance(win?.id ?? '')
  const form = useForm<Values>({ resolver: zodResolver(schema), defaultValues: defaults(win, message) })
  const [formError, setFormError] = useState<unknown>(null)
  const errors = form.formState.errors
  const pending = schedule.isPending || reschedule.isPending

  async function submit(v: Values) {
    setFormError(null)
    // The schema has checked both conversions; they cannot be null here.
    const body: MaintenanceWrite = {
      title: v.title,
      monitors: v.monitors,
      starts_at: instantToSend(v.starts, win?.window?.starts_at)!,
      ends_at: instantToSend(v.ends, win?.window?.ends_at)!,
    }
    if (v.message.trim()) body.message = v.message.trim()
    try {
      await (win ? reschedule.mutateAsync(body) : schedule.mutateAsync(body))
      onDone()
    } catch (err) {
      if (err instanceof ApiError && err.fieldErrors.length > 0) {
        const unmatched = applyFieldErrors(form, err, { starts_at: 'starts', ends_at: 'ends' })
        if (unmatched.length === 0) return
      }
      setFormError(err)
    }
  }

  return (
    <form onSubmit={form.handleSubmit(submit)} className="space-y-4" noValidate>
      <div className="space-y-1.5">
        <Label htmlFor="mw-title">Title</Label>
        <Input id="mw-title" autoFocus aria-invalid={!!errors.title} {...form.register('title')} />
        {errors.title && <p className="text-destructive text-sm">{errors.title.message}</p>}
      </div>
      <div className="space-y-1.5">
        <Label>Monitors under maintenance</Label>
        <Controller
          control={form.control}
          name="monitors"
          render={({ field }) => <MonitorPicker idPrefix="mw-mon" value={field.value} onChange={field.onChange} />}
        />
        {errors.monitors && <p className="text-destructive text-sm">{errors.monitors.message}</p>}
      </div>
      <div className="grid gap-4 sm:grid-cols-2">
        <div className="space-y-1.5">
          <Label htmlFor="mw-starts">Starts</Label>
          <Input id="mw-starts" type="datetime-local" aria-invalid={!!errors.starts} {...form.register('starts')} />
          {errors.starts && <p className="text-destructive text-sm">{errors.starts.message}</p>}
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="mw-ends">Ends</Label>
          <Input id="mw-ends" type="datetime-local" aria-invalid={!!errors.ends} {...form.register('ends')} />
          {errors.ends && <p className="text-destructive text-sm">{errors.ends.message}</p>}
        </div>
      </div>
      <p className="text-muted-foreground text-xs">
        Times are in your local time ({Intl.DateTimeFormat().resolvedOptions().timeZone}) and are stored as UTC. A window
        can span up to 30 days.
      </p>
      <div className="space-y-1.5">
        <Label htmlFor="mw-message">Message (optional)</Label>
        <Textarea id="mw-message" rows={3} aria-invalid={!!errors.message} {...form.register('message')} />
        {errors.message && <p className="text-destructive text-sm">{errors.message.message}</p>}
      </div>
      {isMaintenanceEnded(formError) ? (
        <MaintenanceEndedNotice />
      ) : (
        formError != null && <ProblemNotice error={formError} />
      )}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onDone}>
          Close
        </Button>
        <Button type="submit" disabled={pending}>
          {win ? 'Save' : 'Schedule'}
        </Button>
      </DialogFooter>
    </form>
  )
}

/** Rescheduling replaces every field: wait for the window's fresh detail before showing the form. */
function EditBody({ win, onDone }: { win: IncidentResponse; onDone: () => void }) {
  // Always read the window fresh: a cached copy could carry a message that has since changed.
  const detail = useQuery({ ...incidentQuery(win.id), refetchOnMount: 'always' })
  if (detail.isError && detail.isFetchedAfterMount) return <ProblemNotice error={detail.error} />
  if (!detail.data || !detail.isFetchedAfterMount) return <Skeleton className="h-60 w-full" />
  // PUT replaces every field with no If-Match: build the whole form from the fresh detail (the API's own `message`,
  // `window` and monitors), never the list row.
  return <WindowFormBody win={detail.data} message={detail.data.message ?? ''} onDone={onDone} />
}

/** Schedule a window (no `win`) or reschedule one: the API replaces every field. */
export function WindowDialog({
  open,
  onOpenChange,
  win,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  win?: IncidentResponse
}) {
  const done = () => onOpenChange(false)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{win ? 'Reschedule maintenance' : 'Schedule maintenance'}</DialogTitle>
          <DialogDescription>
            While a window is in progress its monitors read as maintenance and open no automatic incidents.
          </DialogDescription>
        </DialogHeader>
        {win ? <EditBody win={win} onDone={done} /> : <WindowFormBody win={undefined} message="" onDone={done} />}
      </DialogContent>
    </Dialog>
  )
}
