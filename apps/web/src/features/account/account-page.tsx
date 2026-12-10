import { PasskeysCard } from './passkeys-card'
import { SessionsCard } from './sessions-card'
import { TokensCard } from './tokens-card'

export function AccountPage() {
  return (
    <div className="space-y-6">
      <PasskeysCard />
      <TokensCard />
      <SessionsCard />
    </div>
  )
}
