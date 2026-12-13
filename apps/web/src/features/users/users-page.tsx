import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { useState } from 'react'
import { can, sessionQuery } from '@/auth/session'
import { ConsolePageHeader } from '@/components/console-page-header'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Label } from '@/components/ui/label'
import { formatRelative } from '@/lib/format'
import { NewUserDialog } from './new-user-dialog'
import { userLabel, usersQuery, type UserDto } from './queries'

export function StatusBadge({ status }: { status: UserDto['status'] }) {
  return <Badge variant={status === 'active' ? 'secondary' : 'outline'}>{status}</Badge>
}

const columns: CursorColumn<UserDto>[] = [
  {
    id: 'username',
    header: 'User',
    cell: ({ row }) => (
      <Link to="/users/$id" params={{ id: row.original.id }} className="block min-w-36 max-w-xs font-medium whitespace-normal wrap-anywhere hover:underline">
        {userLabel(row.original)}
      </Link>
    ),
  },
  {
    id: 'display_name',
    header: 'Display name',
    cell: ({ row }) => <span className="block min-w-32 max-w-xs whitespace-normal wrap-anywhere">{row.original.display_name ?? '—'}</span>,
  },
  { id: 'role', header: 'Role', cell: ({ row }) => row.original.role ?? '—' },
  { id: 'status', header: 'Status', cell: ({ row }) => <StatusBadge status={row.original.status} /> },
  { id: 'created', header: 'Created', cell: ({ row }) => formatRelative(row.original.created_at) },
]

export function UsersPage() {
  const { data: session } = useQuery(sessionQuery)
  const [includeDeleted, setIncludeDeleted] = useState(false)
  const [creating, setCreating] = useState(false)
  const query = useInfiniteQuery(usersQuery(includeDeleted))
  const canWrite = !!session && can(session, 'users:write')

  return (
    <div className="space-y-4">
      <ConsolePageHeader
        title="Users"
        description="Manage console access and roles."
        actions={canWrite && <Button className="max-md:min-h-11" onClick={() => setCreating(true)}>New user</Button>}
      />
      <div className="flex items-center gap-2">
        <Checkbox
          id="show-deleted"
          checked={includeDeleted}
          onCheckedChange={(v) => setIncludeDeleted(v === true)}
        />
        <Label htmlFor="show-deleted">Show deleted</Label>
      </div>
      <CursorTable label="Users" columns={columns} query={query} empty="No users" />
      {canWrite && <NewUserDialog open={creating} onOpenChange={setCreating} />}
    </div>
  )
}
