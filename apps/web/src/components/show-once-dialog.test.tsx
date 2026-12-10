import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState } from 'react'
import { describe, expect, it, vi } from 'vitest'
import { ShowOnceDialog } from './show-once-dialog'

// Rendered the way callers do: mounted while a secret is pending, unmounted by onDone.
function Caller({ onDone }: { onDone: () => void }) {
  const [secret, setSecret] = useState<string | null>('mu_secret_123')
  return secret ? (
    <ShowOnceDialog
      title="New token"
      secret={secret}
      description="Shown once."
      onDone={() => {
        onDone()
        setSecret(null)
      }}
    />
  ) : (
    <p>closed</p>
  )
}

function setup() {
  const onDone = vi.fn()
  render(<Caller onDone={onDone} />)
  return { onDone, user: userEvent.setup() }
}

describe('ShowOnceDialog', () => {
  it('Done disabled until the checkbox is ticked', async () => {
    const { user, onDone } = setup()
    const done = screen.getByRole('button', { name: 'Done' })
    expect(done).toBeDisabled()
    await user.click(screen.getByRole('checkbox', { name: /I've copied it/ }))
    expect(done).toBeEnabled()
    await user.click(done)
    expect(onDone).toHaveBeenCalledTimes(1)
    expect(screen.getByText('closed')).toBeInTheDocument()
  })

  it('Escape does not close', async () => {
    const { user, onDone } = setup()
    await user.keyboard('{Escape}')
    await user.click(document.querySelector('[data-slot="dialog-overlay"]') ?? document.body)
    await user.keyboard('{Escape}')
    expect(screen.queryByText('closed')).toBeNull()
    expect(screen.getByText('mu_secret_123')).toBeInTheDocument()
    expect(onDone).not.toHaveBeenCalled()
    expect(screen.queryByRole('button', { name: 'Close' })).toBeNull()
  })

  it('copy writes the secret to the clipboard', async () => {
    const { user } = setup()
    await user.click(screen.getByRole('button', { name: /copy/i }))
    expect(await navigator.clipboard.readText()).toBe('mu_secret_123')
  })
})
