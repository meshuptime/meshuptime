import { createFileRoute } from '@tanstack/react-router'
import { MaintenancePage } from '@/features/maintenance/maintenance-page'

export const Route = createFileRoute('/_app/maintenance')({ staticData: { consoleHeader: 'custom' }, component: MaintenancePage })
