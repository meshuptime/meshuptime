import { useNavigate } from '@tanstack/react-router'
import { ConsoleBackLink, ConsolePageHeader } from '@/components/console-page-header'
import { MonitorForm } from './monitor-form'
import { useCreateMonitor } from './queries'
import { emptyMonitor } from './schema'

export function NewMonitorPage() {
  const navigate = useNavigate()
  const create = useCreateMonitor()
  return (
    <div className="max-w-2xl space-y-5">
      <ConsolePageHeader title="New monitor" back={<ConsoleBackLink to="/monitors">Back to monitors</ConsoleBackLink>} />
      <MonitorForm
        initial={emptyMonitor()}
        submitLabel="Create monitor"
        pending={create.isPending}
        error={create.error}
        onSubmit={(body) =>
          create.mutate(body, { onSuccess: (m) => void navigate({ to: '/monitors/$id', params: { id: m.id } }) })
        }
        onCancel={() => void navigate({ to: '/monitors' })}
      />
    </div>
  )
}
