import { execFile } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { promisify } from 'node:util'
import type { Page } from '@playwright/test'

const run = promisify(execFile)
const repoRoot = fileURLToPath(new URL('../../..', import.meta.url))

/** Adds a Chromium virtual authenticator (a platform passkey that approves every prompt). Returns its id. */
export async function addVirtualAuthenticator(page: Page): Promise<string> {
  const cdp = await page.context().newCDPSession(page)
  await cdp.send('WebAuthn.enable')
  const { authenticatorId } = await cdp.send('WebAuthn.addVirtualAuthenticator', {
    options: {
      protocol: 'ctap2',
      transport: 'internal',
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  })
  return authenticatorId
}

/** Creates an admin through the CLI in the compose stack and returns its enrollment token. */
export async function createAdmin(username: string): Promise<string> {
  const { stdout } = await run(
    'docker',
    [
      'compose', 'exec', '-T', 'node', 'meshuptime', 'users', 'create-admin',
      '--username', username, '--config', '/etc/meshuptime/config.toml',
    ],
    { cwd: repoRoot, timeout: 60_000 },
  )
  const match = /enrollment token: (mue_\S+)/.exec(stdout)
  if (!match) throw new Error(`no enrollment token in CLI output: ${stdout}`)
  return match[1]
}
