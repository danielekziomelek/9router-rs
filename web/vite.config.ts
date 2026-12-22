import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { svelte } from '@sveltejs/vite-plugin-svelte'
import tailwindcss from '@tailwindcss/vite'
import { defineConfig } from 'vite-plus'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const appVersion = (() => {
  // 9router-rs has no VERSION file; the workspace Cargo.toml is the
  // version source of truth (web/package.json version mirrors it).
  try {
    const cargo = fs.readFileSync(path.resolve(__dirname, '../Cargo.toml'), 'utf-8')
    return cargo.match(/^version = "([^"]+)"/m)?.[1] ?? ''
  } catch {
    return ''
  }
})()

export default defineConfig({
  define: {
    __APP_VERSION__: JSON.stringify(appVersion),
  },
  plugins: [svelte(), tailwindcss()],
  server: {
    proxy: {
      '/api': 'http://127.0.0.1:20128',
      '/v1': 'http://127.0.0.1:20128',
      '/bansos-go': 'http://127.0.0.1:20128',
      '/health': 'http://127.0.0.1:20128',
    },
  },
})
