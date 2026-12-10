import { useState } from 'react'
import { ApiError } from '@/api/errors'
import { ShowOnceDialog } from '@/components/show-once-dialog'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { NativeSelect } from '@/components/ui/native-select'
import { ProblemNotice } from '@/components/problem-notice'
import { StandaloneNotice } from './standalone-notice'
import { useCreateEnrollment, type MeshRole } from './queries'

interface Issued {
  package: string
  expires_at: string
}

export function EnrollmentDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  const create = useCreateEnrollment()
  const [name, setName] = useState('')
  const [role, setRole] = useState<MeshRole>('full')
  const [ttl, setTtl] = useState('60')
  const [error, setError] = useState<unknown>(null)
  const [issued, setIssued] = useState<Issued | null>(null)

  function reset() {
    setName('')
    setRole('full')
    setTtl('60')
    setError(null)
    setIssued(null)
  }

  if (issued) {
    return (
      <ShowOnceDialog
        title="Enrollment package"
        secret={issued.package}
        description={`Shown once. Expires ${new Date(issued.expires_at).toLocaleString()} (${issued.expires_at}). Save it as a file on the new node and run: meshuptime serve --join <file>`}
        onDone={() => {
          reset()
          onOpenChange(false)
        }}
      />
    )
  }

  const trimmed = name.trim()
  const ttlNum = Number(ttl)
  const ttlValid = Number.isInteger(ttlNum) && ttlNum >= 1 && ttlNum <= 10080
  const valid = trimmed.length >= 1 && trimmed.length <= 64 && ttlValid

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    setError(null)
    try {
      const res = await create.mutateAsync({ name: trimmed, role, ttl_minutes: ttlNum })
      setIssued({ package: res.package, expires_at: res.expires_at })
      create.reset() // drop the secret from mutation state; only the dialog keeps it
    } catch (err) {
      setError(err)
    }
  }

  const notManaged = error instanceof ApiError && error.code === 'mesh-not-managed'

  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (!o) reset()
        onOpenChange(o)
      }}
    >
      <DialogContent>
        <form onSubmit={submit} className="space-y-4">
          <DialogHeader>
            <DialogTitle>Add a node</DialogTitle>
            <DialogDescription>Creates a one-time enrollment package for a new node to join this mesh.</DialogDescription>
          </DialogHeader>
          <div className="space-y-1.5">
            <Label htmlFor="enroll-name">Name</Label>
            <Input id="enroll-name" value={name} maxLength={64} onChange={(e) => setName(e.target.value)} autoFocus />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="enroll-role">Role</Label>
            <NativeSelect id="enroll-role" value={role} onChange={(e) => setRole(e.target.value as MeshRole)}>
              <option value="full">full</option>
              <option value="api">api</option>
              <option value="worker">worker</option>
            </NativeSelect>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="enroll-ttl">Valid for (minutes)</Label>
            <Input
              id="enroll-ttl"
              type="number"
              min={1}
              max={10080}
              value={ttl}
              onChange={(e) => setTtl(e.target.value)}
              aria-invalid={!ttlValid}
            />
            {!ttlValid && <p className="text-destructive text-sm">Enter 1 to 10080 minutes.</p>}
          </div>
          {notManaged ? (
            <StandaloneNotice />
          ) : (
            error != null && (
              <div className="space-y-1">
                <ProblemNotice error={error} />
                {error instanceof ApiError &&
                  error.fieldErrors.map((f) => (
                    <p key={f.field} className="text-destructive text-sm">
                      {f.field}: {f.message}
                    </p>
                  ))}
              </div>
            )
          )}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={!valid || create.isPending}>
              Create enrollment
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
