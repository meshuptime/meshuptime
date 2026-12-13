import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { ApiError } from '@/api/errors'
import { passkeyErrorMessage, registerPasskey } from '@/auth/webauthn'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { ProblemNotice } from '@/components/problem-notice'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { formatRelative } from '@/lib/format'
import { AccountProblem } from './account-problem'
import { accountPasskeysQuery, useRemovePasskey } from './queries'

const LAST = "You can't remove your last passkey"

function AddPasskey() {
  const qc = useQueryClient()
  const [name, setName] = useState('Passkey')
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState<string | null>(null)

  async function add() {
    const trimmed = name.trim()
    if (!trimmed) {
      setMessage('Give the passkey a name.')
      return
    }
    setMessage(null)
    setBusy(true)
    try {
      await registerPasskey(trimmed)
      await qc.invalidateQueries({ queryKey: accountPasskeysQuery.queryKey })
    } catch (e) {
      if (e instanceof ApiError && e.code === 'reauthentication-cancelled') setMessage('Cancelled. Nothing was changed.')
      else setMessage(passkeyErrorMessage(e, 'register'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="space-y-1.5">
      <Label htmlFor="passkey-name">Passkey name</Label>
      <div className="flex flex-wrap gap-2">
        <Input
          id="passkey-name"
          className="max-w-64 flex-[1_1_10rem]"
          maxLength={64}
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <Button type="button" disabled={busy} onClick={() => void add()}>
          Add passkey
        </Button>
      </div>
      {message && (
        <p role="status" className="text-muted-foreground text-sm">
          {message}
        </p>
      )}
    </div>
  )
}

export function PasskeysCard() {
  const query = useQuery(accountPasskeysQuery)
  const remove = useRemovePasskey()
  const [target, setTarget] = useState<{ id: string; name: string } | null>(null)
  const [error, setError] = useState<unknown>(null)

  async function doRemove() {
    if (!target) return
    setError(null)
    try {
      await remove.mutateAsync(target.id)
    } catch (e) {
      setError(e)
    }
  }

  const items = query.data?.items ?? []
  const onlyOne = items.length <= 1

  return (
    <Card role="region" aria-label="Passkeys">
      <CardHeader>
        <CardTitle>My passkeys</CardTitle>
      </CardHeader>
      <CardContent className="space-y-4">
        {query.isPending ? (
          <Skeleton className="h-16 w-full" />
        ) : query.isError ? (
          <ProblemNotice error={query.error} />
        ) : (
          <Table scrollLabel="Registered passkeys">
            <TableHeader>
              <TableRow>
                <TableHead>Name</TableHead>
                <TableHead>Added</TableHead>
                <TableHead className="w-24" />
              </TableRow>
            </TableHeader>
            <TableBody>
              {items.map((p) => (
                <TableRow key={p.id}>
                  <TableCell className="min-w-24 whitespace-normal wrap-anywhere">{p.name}</TableCell>
                  <TableCell>{formatRelative(p.created_at)}</TableCell>
                  <TableCell>
                    <Tooltip>
                      <TooltipTrigger asChild>
                        {/* A disabled button swallows pointer events, so the tooltip hangs off the wrapper. */}
                        <span className="inline-block" tabIndex={onlyOne ? 0 : undefined}>
                          <Button
                            variant="outline"
                            size="sm"
                            aria-label={`Remove ${p.name}`}
                            disabled={onlyOne}
                            onClick={() => {
                              setError(null)
                              setTarget({ id: p.id, name: p.name })
                            }}
                          >
                            Remove
                          </Button>
                        </span>
                      </TooltipTrigger>
                      {onlyOne && <TooltipContent>{LAST}</TooltipContent>}
                    </Tooltip>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
        {error != null && <AccountProblem error={error} />}
        <AddPasskey />
      </CardContent>
      <ConfirmDialog
        open={target !== null}
        onOpenChange={(o) => !o && setTarget(null)}
        title="Remove passkey"
        body={`Remove "${target?.name ?? ''}"? You will no longer be able to sign in with it.`}
        confirmLabel="Remove passkey"
        destructive
        onConfirm={doRemove}
      />
    </Card>
  )
}
