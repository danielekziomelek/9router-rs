/// <reference types="vite/client" />

declare const __APP_VERSION__: string

// Plain `tsc` and oxlint's type checker have no Svelte compiler, so a
// `.svelte` import is unresolvable to them (TS2307 in src/main.ts).
// svelte-check type-checks components with their real props; this wildcard
// only gives the non-Svelte checkers a component-shaped default export.
declare module '*.svelte' {
  import type { Component } from 'svelte'
  const component: Component
  export default component
}
