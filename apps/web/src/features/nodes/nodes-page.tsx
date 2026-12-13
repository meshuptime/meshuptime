import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ServerIcon } from 'lucide-react'
import { CollectionFailure, CollectionState, StaleCollectionNotice } from '@/components/collection-state'
import { ConsolePageHeader } from '@/components/console-page-header'
import { LivenessBadge } from '@/components/liveness-badge'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { nodeLabeler } from '@/lib/node-labels'
import { nodesQuery } from './queries'

export function NodesPage() {
  const query = useQuery(nodesQuery())
  const nodes = query.data?.items
  const label = nodeLabeler(nodes ?? [])
  const retry = { reload: () => void query.refetch(), fetching: query.isFetching }
  return (
    <>
      <ConsolePageHeader title="Nodes" description="Inspect the nodes registered in this mesh." />
      {query.isPending ? (
        <div role="status" className="space-y-3 rounded-lg border bg-card p-4">
          <span className="sr-only">Loading nodes</span>
          <Skeleton aria-hidden className="h-4 w-32 motion-reduce:animate-none" />
          <Skeleton aria-hidden className="h-11 w-full motion-reduce:animate-none" />
        </div>
      ) : !nodes ? (
        <CollectionFailure title="Couldn’t load nodes" error={query.error} {...retry} />
      ) : (
        <div className="@container space-y-3">
          {query.isError && <StaleCollectionNotice updatedAt={query.dataUpdatedAt} {...retry} />}
          {nodes.length === 0 ? (
            <CollectionState
              title={query.isError ? 'No nodes in the last successful response' : 'No nodes registered'}
              description={query.isError ? undefined : 'Nodes appear here when they register with this mesh.'}
              icon={ServerIcon}
            />
          ) : (
            <div className="overflow-hidden rounded-lg border bg-card">
              <Table aria-label="Registered nodes" className="table-fixed @xl:table-auto">
                <TableHeader className="bg-muted/45 [&_tr]:hover:bg-transparent">
                  <TableRow>
                    <TableHead scope="col" className="w-full @xl:w-[34%]">Name</TableHead>
                    <TableHead scope="col" className="w-[6.75rem] @xl:w-auto">Liveness</TableHead>
                    <TableHead scope="col" className="hidden @xl:table-cell">Region</TableHead>
                    <TableHead scope="col" className="hidden @xl:table-cell">Roles</TableHead>
                    <TableHead scope="col" className="hidden @xl:table-cell">Version</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {nodes.map((n) => (
                    <TableRow key={n.id} className="focus-within:bg-muted/45">
                      <TableCell className="min-w-0 whitespace-normal">
                        <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                          <Link
                            to="/nodes/$id"
                            params={{ id: n.id }}
                            className="inline-flex min-h-7 max-w-full items-center rounded-sm font-medium wrap-anywhere underline-offset-4 hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring max-md:min-h-11"
                          >
                            {label(n.id)}
                          </Link>
                          {n.local && <Badge variant="outline" className="text-muted-foreground">local</Badge>}
                        </div>
                        {n.region && <p className="text-xs text-muted-foreground wrap-anywhere @xl:hidden">{n.region}</p>}
                      </TableCell>
                      <TableCell><LivenessBadge liveness={n.liveness} /></TableCell>
                      <TableCell className="hidden whitespace-normal text-muted-foreground wrap-anywhere @xl:table-cell">{n.region || '—'}</TableCell>
                      <TableCell className="hidden whitespace-normal text-muted-foreground @xl:table-cell">{n.roles.join(', ') || '—'}</TableCell>
                      <TableCell className="hidden font-mono text-xs text-muted-foreground @xl:table-cell">{n.app_version}</TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
              <p className="border-t px-4 py-2.5 text-xs text-muted-foreground tabular-nums">
                {nodes.length.toLocaleString()} {nodes.length === 1 ? 'node' : 'nodes'} registered
              </p>
            </div>
          )}
        </div>
      )}
    </>
  )
}
