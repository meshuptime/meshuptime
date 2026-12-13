import { CheckIcon, CopyIcon } from 'lucide-react'
import { useState, type ReactNode } from 'react'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Label } from '@/components/ui/label'

/**
 * Shows a secret exactly once. It cannot be dismissed (no X, Escape and outside clicks are
 * ignored) until the user confirms they have copied it.
 */
export function ShowOnceDialog({
  title,
  secret,
  description,
  extra,
  onDone,
}: {
  title: string
  secret: string
  description?: string
  /** More one-time content shown under the secret. */
  extra?: ReactNode
  onDone: () => void
}) {
  const [copied, setCopied] = useState(false)
  const [confirmed, setConfirmed] = useState(false)

  async function copy() {
    try {
      await navigator.clipboard.writeText(secret)
      setCopied(true)
    } catch {
      // Clipboard blocked: the secret stays selectable in the box below.
    }
  }

  return (
    <Dialog open>
      <DialogContent
        showCloseButton={false}
        onEscapeKeyDown={(e) => e.preventDefault()}
        onPointerDownOutside={(e) => e.preventDefault()}
        onInteractOutside={(e) => e.preventDefault()}
      >
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description ?? 'This is the only time it will be shown.'}</DialogDescription>
        </DialogHeader>
        <div className="flex items-center gap-2">
          <code className="bg-muted max-h-[35dvh] min-w-0 flex-1 overflow-y-auto rounded-md px-3 py-2 font-mono text-sm break-all select-all">
            {secret}
          </code>
          <Button type="button" variant="outline" size="sm" onClick={copy}>
            {copied ? <CheckIcon /> : <CopyIcon />}
            {copied ? 'Copied' : 'Copy'}
          </Button>
        </div>
        {extra}
        <div className="flex items-center gap-2">
          <Checkbox id="show-once-confirm" checked={confirmed} onCheckedChange={(v) => setConfirmed(v === true)} />
          <Label htmlFor="show-once-confirm">I've copied it</Label>
        </div>
        <DialogFooter>
          <Button type="button" disabled={!confirmed} onClick={onDone}>
            Done
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
