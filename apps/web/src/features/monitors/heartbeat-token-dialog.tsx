import { ShowOnceDialog } from '@/components/show-once-dialog'

/** The ping URL works on any node, so it is built from the origin the console is open on. */
const pingUrl = (pingPath: string) => `${window.location.origin}${pingPath}`

export function HeartbeatTokenDialog({
  token,
  pingPath,
  onDone,
}: {
  token: string
  pingPath: string
  onDone: () => void
}) {
  const url = pingUrl(pingPath)
  return (
    <ShowOnceDialog
      title="Heartbeat ping token"
      secret={url}
      description="Shown once. Copy the ping URL now; it can't be shown again. The previous token no longer works once this one replicates."
      onDone={onDone}
      extra={
        <div className="space-y-2 text-sm">
          <div>
            <p className="text-muted-foreground">Token</p>
            <code className="bg-muted block rounded-md px-3 py-2 font-mono break-all select-all">{token}</code>
          </div>
          <div>
            <p className="text-muted-foreground">Ping from the job being monitored</p>
            <p className="text-muted-foreground text-xs">Any node's API serves this path; use an address the job can reach.</p>
            <code className="bg-muted block rounded-md px-3 py-2 font-mono break-all select-all">{`curl -fsS -X POST ${url}`}</code>
          </div>
        </div>
      }
    />
  )
}
