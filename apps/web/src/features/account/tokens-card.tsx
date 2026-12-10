import { useQuery } from '@tanstack/react-query'
import { useState } from 'react'
import { sessionQuery } from '@/auth/session'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { ProblemNotice } from '@/components/problem-notice'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { formatRelative } from '@/lib/format'
import { AccountProblem } from './account-problem'
import { NewTokenDialog } from './new-token-dialog'
import { accountTokensQuery, mintOnce, useCreateToken, useRevokeToken } from './queries'
import { SCOPES } from './scopes'

export function TokensCard() {
  const query = useQuery(accountTokensQuery)
  const revoke = useRevokeToken()
  const create = useCreateToken()
  const { data: session } = useQuery(sessionQuery)
  const scopes = SCOPES.filter((x) => session?.permissions.includes(x))
  const [creating, setCreating] = useState(false)
  const [target, setTarget] = useState<{ id: string; name: string } | null>(null)
  const [error, setError] = useState<unknown>(null)

  async function doRevoke() {
    if (!target) return
    setError(null)
    try {
      await revoke.mutateAsync(target.id)
    } catch (e) {
      setError(e)
    }
  }

  return (
    <Card role="region" aria-label="Personal access tokens">
      <CardHeader className="flex-row items-center justify-between">
        <CardTitle>Personal access tokens</CardTitle>
        <Button onClick={() => setCreating(true)}>New token</Button>
      </CardHeader>
      <CardContent className="space-y-3">
        {query.isPending ? (
          <Skeleton className="h-16 w-full" />
        ) : query.isError ? (
          <ProblemNotice error={query.error} />
        ) : query.data.items.length === 0 ? (
          <p className="text-muted-foreground text-sm">No API tokens.</p>
        ) : (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Name</TableHead>
                <TableHead>Scopes</TableHead>
                <TableHead>Created</TableHead>
                <TableHead>Expires</TableHead>
                <TableHead className="w-24" />
              </TableRow>
            </TableHeader>
            <TableBody>
              {query.data.items.map((t) => (
                <TableRow key={t.id}>
                  <TableCell className="font-medium">{t.name}</TableCell>
                  <TableCell>
                    <div className="flex flex-wrap gap-1">
                      {t.scopes.map((s) => (
                        <Badge key={s} variant="outline" className="font-mono">
                          {s}
                        </Badge>
                      ))}
                    </div>
                  </TableCell>
                  <TableCell>{formatRelative(t.created_at)}</TableCell>
                  <TableCell>
                    {t.expired ? (
                      <Badge variant="destructive">Expired</Badge>
                    ) : t.expires_at ? (
                      <span title={t.expires_at}>{formatRelative(t.expires_at)}</span>
                    ) : (
                      <span className="text-muted-foreground">Never</span>
                    )}
                  </TableCell>
                  <TableCell>
                    <Button
                      variant="outline"
                      size="sm"
                      aria-label={`Revoke ${t.name}`}
                      onClick={() => {
                        setError(null)
                        setTarget({ id: t.id, name: t.name })
                      }}
                    >
                      Revoke
                    </Button>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
        {error != null && <AccountProblem error={error} />}
      </CardContent>
      <NewTokenDialog
        open={creating}
        onOpenChange={setCreating}
        title="New personal access token"
        description="A token can never do more than your current role allows."
        scopes={scopes}
        mutation={(req) => mintOnce(create, req)}
      />
      <ConfirmDialog
        open={target !== null}
        onOpenChange={(o) => !o && setTarget(null)}
        title="Revoke token"
        body={`Revoke "${target?.name ?? ''}"? Anything using it stops working immediately.`}
        confirmLabel="Revoke token"
        destructive
        onConfirm={doRevoke}
      />
    </Card>
  )
}
