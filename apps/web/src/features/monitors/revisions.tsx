import { useInfiniteQuery } from '@tanstack/react-query'
import { CursorTable, type CursorColumn } from '@/components/cursor-table'
import { Badge } from '@/components/ui/badge'
import { formatRelative } from '@/lib/format'
import { revisionsQuery } from './queries'
import type { RevisionResponse } from './schema'

const columns: CursorColumn<RevisionResponse>[] = [
  { id: 'kind', header: 'Kind', cell: ({ row }) => <Badge variant="outline">{row.original.kind}</Badge> },
  {
    id: 'author',
    header: 'Author',
    cell: ({ row }) => <span className="font-mono text-xs">{row.original.author_principal}</span>,
  },
  {
    id: 'node',
    header: 'Node',
    cell: ({ row }) => (
      <span className="font-mono text-xs" title={row.original.author_node_id}>
        {row.original.author_node_id.slice(0, 8)}
      </span>
    ),
  },
  {
    id: 'when',
    header: 'When',
    cell: ({ row }) => <time dateTime={row.original.created_at}>{formatRelative(row.original.created_at)}</time>,
  },
  {
    id: 'config',
    header: 'Configuration',
    cell: ({ row }) => {
      const r = row.original
      if (r.spec) return <span className="text-sm">{r.spec.name}</span>
      if (r.spec_version != null) return <span className="text-muted-foreground text-sm">unreadable (spec v{r.spec_version})</span>
      return <span className="text-muted-foreground text-sm">none</span>
    },
  },
  {
    id: 'id',
    header: 'Revision',
    cell: ({ row }) => (
      <span className="font-mono text-xs" title={row.original.id}>
        {row.original.id.slice(0, 8)}
      </span>
    ),
  },
]

export function Revisions({ id }: { id: string }) {
  const query = useInfiniteQuery(revisionsQuery(id))
  return <CursorTable columns={columns} query={query} empty="No revisions." />
}
