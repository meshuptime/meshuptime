import { createFileRoute } from '@tanstack/react-router'
import { ChannelsPage } from '@/features/notifications/channels-page'

export const Route = createFileRoute('/_app/notifications/channels/')({ staticData: { consoleHeader: 'custom' }, component: ChannelsPage })
