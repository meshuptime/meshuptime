import react from '@vitejs/plugin-react'
import { fileURLToPath, URL } from 'node:url'
import { defineConfig } from 'vitest/config'

export default defineConfig({
  plugins: [react()],
  resolve: { alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) } },
  // Tests only: the contract tests read the API's schema (`openapi/openapi.json?raw`) from outside the app root, which
  // Vite's file-access rules refuse by default. Allow just that folder, alongside the app itself; the dev server
  // (vite.config.ts) keeps its defaults.
  server: {
    fs: {
      allow: [fileURLToPath(new URL('.', import.meta.url)), fileURLToPath(new URL('../../openapi', import.meta.url))],
    },
  },
  test: {
    // These jsdom suites exercise a router, forms and network mocks. On large shared
    // runners, a worker per core can starve the user-event and request timers.
    maxWorkers: 4,
    reporters: ['default', 'junit'],
    // Keep the case names even when a local command filters stdout and reruns the suite.
    outputFile: { junit: process.env.CI ? 'test-results/unit.xml' : `test-results/unit-${Date.now()}.xml` },
    environment: 'jsdom',
    setupFiles: ['test/setup.ts'],
    globals: false,
    include: ['src/**/*.test.{ts,tsx}'],
    exclude: ['e2e/**', 'node_modules/**'],
  },
})
