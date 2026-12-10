import { createFileRoute } from '@tanstack/react-router'
import { AuditPage } from '@/features/audit/audit-page'

export const Route = createFileRoute('/_app/audit')({ staticData: { consoleHeader: 'custom' }, component: AuditPage })
