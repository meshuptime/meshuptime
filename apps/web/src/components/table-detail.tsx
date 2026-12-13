const PREVIEW = 40

/** Keep diagnostic text available with a tap or keyboard, even when the message has no spaces. */
export function TableDetail({ text }: { text: string }) {
  if (text.length <= PREVIEW) return <span>{text}</span>
  return (
    <details className="group/detail min-w-56 max-w-xs whitespace-normal wrap-anywhere">
      <summary className="cursor-pointer">
        <span className="group-open/detail:hidden">{text.slice(0, PREVIEW)}… </span>
        <span className="text-muted-foreground underline group-open/detail:hidden">Show full detail</span>
        <span className="hidden text-muted-foreground underline group-open/detail:inline">Hide detail</span>
      </summary>
      <p className="mt-1 whitespace-pre-wrap">{text}</p>
    </details>
  )
}
