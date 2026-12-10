import { createFileRoute } from '@tanstack/react-router'
import { MeshPage } from '@/features/mesh/mesh-page'

export const Route = createFileRoute('/_app/mesh')({ staticData: { consoleHeader: 'custom' }, component: MeshPage })
