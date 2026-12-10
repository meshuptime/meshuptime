import { createFileRoute } from '@tanstack/react-router'
import { NewMonitorPage } from '@/features/monitors/new-monitor'

export const Route = createFileRoute('/_app/monitors/new')({ staticData: { consoleHeader: 'custom' }, component: NewMonitorPage })
