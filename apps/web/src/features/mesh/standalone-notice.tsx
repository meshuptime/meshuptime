import { InfoIcon } from 'lucide-react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'

export function StandaloneNotice() {
  return (
    <Alert>
      <InfoIcon />
      <AlertTitle>This node runs standalone</AlertTitle>
      <AlertDescription>
        It does not manage a mesh, so nodes cannot be added or revoked from here. Start it with an orchestrated mesh to
        manage membership.
      </AlertDescription>
    </Alert>
  )
}
