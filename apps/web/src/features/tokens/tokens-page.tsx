import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { useMemo, useState } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { ConfirmDialog } from '@/components/confirm-dialog'
import { ConsolePageHeader } from '@/components/console-page-header'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { ProblemNotice } from '@/components/problem-notice'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { formatRelative } from '@/lib/format'
import { NewTokenDialog } from '@/features/account/new-token-dialog'
import { mintOnce } from '@/features/account/queries'
import { SCOPES } from '@/features/account/scopes'
import { TokenScopes } from '@/features/account/token-scopes'
import { NativeSelect } from '@/components/ui/native-select'
import { Label } from '@/components/ui/label'
import {
  type AdminToken,
  type TokenKind,
  tokensQuery,
  useCreateClusterToken,
  useRevokeToken,
} from './queries'

const KINDS: { value: TokenKind | ''; label: string }[] = [
  { value: '', label: 'All' },
  { value: 'cluster', label: 'Cluster' },
  { value: 'bootstrap', label: 'Bootstrap' },
  { value: 'personal', label: 'Personal' },
]

const BOOTSTRAP_NOTE =
  'Acts as a full admin (every permission, can mint tokens and create users, no recent sign-in needed) until revoked. Meant for /setup: the token used for setup is revoked automatically, and only that one, when the new admin’s passkey enrollment finishes.'

/** The API names the two sources of bootstrap token; the revoke note differs by source. */
function bootstrapSourceNote(name: string | undefined) {
  if (name === 'bootstrap (file)')
    return (
      <>
        This is the token from the node’s <code>auth.bootstrap_token_file</code>. Once revoked it stays revoked, even if
        the file stays configured.
      </>
    )
  if (name === 'bootstrap (generated)')
    return 'This is a token a founding node generated and logged once. If you didn’t expect it, revoke it.'
  return null
}

/** The owner as the API names it (`user_label`, the current username; present only with users:read), with the id. */
function Owner({ id, label }: { id: string; label?: string | null }) {
  return (
    <div className="min-w-40 max-w-xs whitespace-normal wrap-anywhere">
      <span className="font-mono text-xs">{id}</span>
      {label && label !== id && <div className="text-muted-foreground text-xs">{label}</div>}
    </div>
  )
}

export function TokensPage() {
  const { data: session } = useQuery(sessionQuery)
  const [kind, setKind] = useState<TokenKind | undefined>(undefined)
  const query = useInfiniteQuery(tokensQuery(kind))
  const revoke = useRevokeToken()
  const create = useCreateClusterToken()
  const [creating, setCreating] = useState(false)
  const [target, setTarget] = useState<AdminToken | null>(null)
  const [error, setError] = useState<unknown>(null)
  const canWrite = !!session && can(session, 'tokens:write')
  // A cluster token can hold exactly the scopes the signed-in admin holds.
  const scopes = SCOPES.filter((x) => session?.permissions.includes(x))

  const columns = useMemo<CursorColumn<AdminToken>[]>(
    () => [
      {
        id: 'kind',
        header: 'Kind',
        cell: ({ row }) =>
          row.original.kind === 'cluster' ? (
            <Badge>Cluster</Badge>
          ) : row.original.kind === 'bootstrap' ? (
            <Badge variant="outline">Bootstrap</Badge>
          ) : (
            <Badge variant="secondary">Personal</Badge>
          ),
      },
      {
        id: 'owner',
        header: 'Owner',
        cell: ({ row }) =>
          row.original.user_id ? (
            <Owner id={row.original.user_id} label={row.original.user_label} />
          ) : (
            <span className="text-muted-foreground">—</span>
          ),
      },
      {
        id: 'name',
        header: 'Name',
        cell: ({ row }) => <span className="block min-w-32 max-w-xs font-medium whitespace-normal wrap-anywhere">{row.original.name}</span>,
      },
      {
        id: 'scopes',
        header: 'Scopes',
        cell: ({ row }) =>
          row.original.kind === 'bootstrap' ? (
            <div className="space-y-1">
              <Badge variant="outline">Full admin (bootstrap)</Badge>
              <p className="max-w-xs text-xs whitespace-normal text-muted-foreground">{BOOTSTRAP_NOTE}</p>
            </div>
          ) : (
            <TokenScopes scopes={row.original.scopes} />
          ),
      },
      {
        id: 'created',
        header: 'Created',
        cell: ({ row }) => {
          const t = row.original
          // A bootstrap token from the config file has no creation time; the API reports the epoch.
          if (t.kind === 'bootstrap' && Date.parse(t.created_at) === 0) return 'From config file'
          return formatRelative(t.created_at)
        },
      },
      {
        id: 'expires',
        header: 'Expires',
        cell: ({ row }) => {
          const t = row.original
          if (t.expired) return <Badge variant="destructive">Expired</Badge>
          return t.expires_at ? (
            <span title={t.expires_at}>{formatRelative(t.expires_at)}</span>
          ) : (
            <span className="text-muted-foreground">Never</span>
          )
        },
      },
      ...(canWrite
        ? [
            {
              id: 'actions',
              header: '',
              cell: ({ row }) => (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => {
                    setError(null)
                    setTarget(row.original)
                  }}
                >
                  Revoke
                </Button>
              ),
            } satisfies CursorColumn<AdminToken>,
          ]
        : []),
    ],
    [canWrite],
  )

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
    <div className="space-y-4">
      <ConsolePageHeader
        title="API tokens"
        description="Cluster tokens belong to no one and carry exactly the scopes they were given. Personal tokens act as their owner."
        actions={canWrite && <Button className="max-md:min-h-11" onClick={() => setCreating(true)}>New cluster token</Button>}
      />
      <div className="flex items-center gap-2">
        <Label htmlFor="token-kind">Kind</Label>
        <NativeSelect
          id="token-kind"
          className="w-40"
          value={kind ?? ''}
          onChange={(e) => setKind((e.target.value || undefined) as TokenKind | undefined)}
        >
          {KINDS.map((k) => (
            <option key={k.value} value={k.value}>
              {k.label}
            </option>
          ))}
        </NativeSelect>
      </div>
      {error != null && <ProblemNotice error={error} />}
      <CursorTable columns={columns} query={query} empty="No API tokens" />
      <NewTokenDialog
        open={creating}
        onOpenChange={setCreating}
        title="New cluster token"
        description="For scripts and services. It has exactly the scopes you tick, and no owner."
        secretTitle="Cluster token"
        scopes={scopes}
        mutation={(req) => mintOnce(create, req)}
      />
      <ConfirmDialog
        open={target !== null}
        onOpenChange={(o) => !o && setTarget(null)}
        title="Revoke token"
        body={
          <div className="space-y-2">
            <p>{`Revoke "${target?.name ?? ''}"? Anything using it stops working as soon as the revocation reaches each node.`}</p>
            {target?.kind === 'bootstrap' && (
              <p className="text-destructive">
                Automation or a headless setup using it loses access. {bootstrapSourceNote(target.name)}
              </p>
            )}
          </div>
        }
        confirmLabel="Revoke token"
        destructive
        onConfirm={doRevoke}
      />
    </div>
  )
}
