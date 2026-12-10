import type { InfiniteData, UseInfiniteQueryResult } from '@tanstack/react-query'
import { type ColumnDef, type RowData, tableFeatures, useTable } from '@tanstack/react-table'
import { useMemo } from 'react'
import { CollectionFailure, QueryRetry, StaleCollectionNotice } from '@/components/collection-state'
import { ProblemNotice } from '@/components/problem-notice'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/components/ui/table'
import type { Page } from '@/lib/paging'

/** No sorting/filtering features: order is the server's, pages are appended. */
const cursorFeatures = tableFeatures({})
export type CursorColumn<T extends RowData> = ColumnDef<typeof cursorFeatures, T>

export function CursorTable<T extends RowData>({
  columns,
  query,
  empty = 'Nothing here yet.',
  label,
  columnLayout,
}: {
  columns: CursorColumn<T>[]
  query: UseInfiniteQueryResult<InfiniteData<Page<T>>, unknown>
  empty?: string
  label?: string
  /** Fixed, container-responsive columns. Specify width/visibility by column id. */
  columnLayout?: Record<string, string>
}) {
  const data = useMemo(() => query.data?.pages.flatMap((p) => p.items) ?? [], [query.data])
  const table = useTable({ features: cursorFeatures, columns, data })

  if (query.isError && !query.data) return label ? (
    <CollectionFailure title={`Couldn’t load ${label.toLowerCase()}`} error={query.error} reload={() => void query.refetch()} fetching={query.isFetching} />
  ) : <ProblemNotice error={query.error} />
  if (query.isPending) return (
    <div role="status">
      <span className="sr-only">Loading {label?.toLowerCase() ?? 'results'}</span>
      <Skeleton aria-hidden className="h-40 w-full motion-reduce:animate-none" />
    </div>
  )

  return (
    <div className="@container space-y-3">
      {query.isRefetchError && <StaleCollectionNotice updatedAt={query.dataUpdatedAt} reload={() => void query.refetch()} fetching={query.isFetching} />}
      <div className="overflow-hidden rounded-lg border bg-card">
        <Table
          aria-label={columnLayout ? label : undefined}
          className={columnLayout ? 'table-fixed' : undefined}
          scrollLabel={columnLayout ? undefined : label ? `${label} table` : 'Results table'}
        >
          <TableHeader className="bg-muted/45 [&_tr]:hover:bg-transparent">
            {table.getHeaderGroups().map((hg) => (
              <TableRow key={hg.id}>
                {hg.headers.map((h) => (
                  <TableHead key={h.id} scope="col" className={columnLayout?.[h.column.id]}>{h.isPlaceholder ? null : <table.FlexRender header={h} />}</TableHead>
                ))}
              </TableRow>
            ))}
          </TableHeader>
          <TableBody>
            {table.getRowModel().rows.length === 0 ? (
              <TableRow>
                <TableCell colSpan={columns.length} className="text-muted-foreground h-20 text-center">
                  {empty}
                </TableCell>
              </TableRow>
            ) : (
              table.getRowModel().rows.map((row) => (
                <TableRow key={row.id}>
                  {row.getAllCells().map((cell) => (
                      <TableCell key={cell.id} className={columnLayout?.[cell.column.id]}>
                      <table.FlexRender cell={cell} />
                    </TableCell>
                  ))}
                </TableRow>
              ))
            )}
          </TableBody>
        </Table>
      </div>
      {query.isFetchNextPageError && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 text-sm">
          <p role="status">Couldn’t load more results. The loaded rows are still shown.</p>
          <QueryRetry reload={() => void query.fetchNextPage()} fetching={query.isFetching} />
        </div>
      )}
      {query.hasNextPage && !query.isFetchNextPageError && (
        <div className="flex justify-center">
          <Button variant="outline" onClick={() => void query.fetchNextPage()} disabled={query.isFetchingNextPage}>
            {query.isFetchingNextPage ? 'Loading…' : 'Load more'}
          </Button>
        </div>
      )}
    </div>
  )
}
