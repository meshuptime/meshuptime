import { Badge } from '@/components/ui/badge'

/** Keep a token with every scope from taking up an entire phone screen in either token table. */
export function TokenScopes({ scopes }: { scopes: string[] }) {
  const badges = (
    <div className="flex flex-wrap gap-1">
      {scopes.map((scope) => (
        <Badge key={scope} variant="outline" className="font-mono">{scope}</Badge>
      ))}
    </div>
  )
  if (scopes.length <= 4) return badges
  return (
    <details className="space-y-2">
      <summary className="cursor-pointer py-1 underline-offset-4 hover:underline">{scopes.length} scopes</summary>
      {badges}
    </details>
  )
}
