import { zodResolver } from '@hookform/resolvers/zod'
import { useEffect, useRef, useState } from 'react'
import { Controller, useForm } from 'react-hook-form'
import { z } from 'zod'
import { ApiError } from '@/api/errors'
import { ProblemNotice } from '@/components/problem-notice'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { Textarea } from '@/components/ui/textarea'
import { applyFieldErrors } from '@/lib/forms'
import { MonitorPicker } from './monitor-picker'
import { useIncidentAction, type IncidentDetail, type IncidentUpdateWrite } from './queries'

const schema = z.object({
  progress: z.enum(['investigating', 'identified', 'monitoring']),
  message: z.string().trim().min(1, 'A message is required').max(1500, 'At most 1500 characters'),
  impact: z.enum(['', 'minor', 'major', 'critical']),
  monitors: z.array(z.string()).min(1, 'Pick at least one monitor').max(20, 'At most 20 monitors'),
})
type Values = z.infer<typeof schema>

const sameSet = (a: string[], b: string[]) => a.length === b.length && a.every((x) => b.includes(x))

/** Post a status update: progress and message, optionally a new impact or a changed set of monitors. */
export function UpdateDialog({
  incident,
  open,
  onOpenChange,
  onConflict,
  onCloseAutoFocus,
}: {
  incident: IncidentDetail
  open: boolean
  onOpenChange: (open: boolean) => void
  onConflict: (err: ApiError) => void
  onCloseAutoFocus?: (event: Event) => void
}) {
  const act = useIncidentAction(incident.id)
  const fresh = (i: IncidentDetail): Values => ({
    progress: i.progress ?? 'investigating',
    message: '',
    impact: '',
    monitors: i.monitors,
  })
  const form = useForm<Values>({ resolver: zodResolver(schema), defaultValues: fresh(incident) })
  const [formError, setFormError] = useState<unknown>(null)

  // Start every draft from the incident as it is when the dialog opens. Keyed on `open` only,
  // so a poll while the dialog is open never wipes a draft in progress.
  const latest = useRef(incident)
  useEffect(() => {
    latest.current = incident
  })
  const { reset } = form
  useEffect(() => {
    if (open) reset(fresh(latest.current))
  }, [open, reset])

  function close() {
    setFormError(null)
    onOpenChange(false)
  }

  async function submit(v: Values) {
    setFormError(null)
    const body: IncidentUpdateWrite = { progress: v.progress, message: v.message }
    if (v.impact && v.impact !== incident.impact) body.impact = v.impact
    if (!sameSet(v.monitors, incident.monitors)) body.monitors = v.monitors
    try {
      await act.mutateAsync({ action: 'update', body })
      close()
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        close()
        onConflict(err)
        return
      }
      if (err instanceof ApiError && err.fieldErrors.length > 0 && applyFieldErrors(form, err).length === 0) return
      setFormError(err)
    }
  }

  const errors = form.formState.errors
  return (
    <Dialog open={open} onOpenChange={(o) => (o ? onOpenChange(true) : close())}>
      <DialogContent onCloseAutoFocus={onCloseAutoFocus}>
        <form onSubmit={form.handleSubmit(submit)} className="space-y-4" noValidate>
          <DialogHeader>
            <DialogTitle>Post update</DialogTitle>
            <DialogDescription>Adds a status update to the timeline.</DialogDescription>
          </DialogHeader>
          <div className="space-y-1.5">
            <Label htmlFor="up-progress">Progress</Label>
            <NativeSelect id="up-progress" {...form.register('progress')}>
              <option value="investigating">investigating</option>
              <option value="identified">identified</option>
              <option value="monitoring">monitoring</option>
            </NativeSelect>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="up-message">Message</Label>
            <Textarea id="up-message" rows={4} autoFocus aria-invalid={!!errors.message} {...form.register('message')} />
            {errors.message && <p className="text-destructive text-sm">{errors.message.message}</p>}
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="up-impact">Impact</Label>
            <NativeSelect id="up-impact" {...form.register('impact')}>
              <option value="">Unchanged{incident.impact ? ` (${incident.impact})` : ''}</option>
              <option value="minor">minor</option>
              <option value="major">major</option>
              <option value="critical">critical</option>
            </NativeSelect>
          </div>
          <div className="space-y-1.5">
            <Label>Affected monitors</Label>
            <Controller
              control={form.control}
              name="monitors"
              render={({ field }) => <MonitorPicker idPrefix="up-mon" value={field.value} onChange={field.onChange} />}
            />
            {errors.monitors && <p className="text-destructive text-sm">{errors.monitors.message}</p>}
          </div>
          {formError != null && <ProblemNotice error={formError} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" disabled={act.isPending}>
              Post update
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** Resolve or reopen, each with an optional note. */
export function NoteDialog({
  incidentId,
  action,
  open,
  onOpenChange,
  onConflict,
}: {
  incidentId: string
  action: 'resolve' | 'reopen'
  open: boolean
  onOpenChange: (open: boolean) => void
  onConflict: (err: ApiError) => void
}) {
  const act = useIncidentAction(incidentId)
  const [note, setNote] = useState('')
  const [error, setError] = useState<unknown>(null)
  const label = action === 'resolve' ? 'Resolve' : 'Reopen'
  const tooLong = note.length > 1500

  function close() {
    setNote('')
    setError(null)
    onOpenChange(false)
  }

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    if (tooLong) return
    setError(null)
    try {
      await act.mutateAsync({ action, message: note.trim() || undefined })
      close()
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        close()
        onConflict(err)
        return
      }
      setError(err)
    }
  }

  return (
    <Dialog open={open} onOpenChange={(o) => (o ? onOpenChange(true) : close())}>
      <DialogContent>
        <form onSubmit={submit} className="space-y-4">
          <DialogHeader>
            <DialogTitle>{label} incident</DialogTitle>
            <DialogDescription>
              {action === 'resolve' ? 'Marks the incident resolved.' : 'Opens the resolved incident again.'}
            </DialogDescription>
          </DialogHeader>
          <div className="space-y-1.5">
            <Label htmlFor="note">Note (optional)</Label>
            <Textarea id="note" rows={3} value={note} onChange={(e) => setNote(e.target.value)} aria-invalid={tooLong} />
            {tooLong && <p className="text-destructive text-sm">At most 1500 characters</p>}
          </div>
          {error != null && <ProblemNotice error={error} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" disabled={act.isPending || tooLong}>
              {label}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
