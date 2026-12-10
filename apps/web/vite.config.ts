import tailwindcss from '@tailwindcss/vite'
import { tanstackRouter } from '@tanstack/router-plugin/vite'
import react from '@vitejs/plugin-react'
import { fileURLToPath, URL } from 'node:url'
import { defineConfig } from 'vite'

const api = process.env.MU_API ?? 'http://localhost:8080'
const proxied = ['/api', '/docs', '/openapi.json', '/livez', '/readyz']

// https://vite.dev/config/
export default defineConfig({
  plugins: [
    // Test files may sit next to routes; keep them out of the route tree.
    tanstackRouter({ target: 'react', autoCodeSplitting: true, routeFileIgnorePattern: '\\.test\\.' }),
    react(),
    tailwindcss(),
  ],
  resolve: { alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) } },
  server: {
    // changeOrigin stays false so the passkey origin remains http://localhost:5173.
    proxy: Object.fromEntries(proxied.map((p) => [p, { target: api, changeOrigin: false }])),
  },
})
