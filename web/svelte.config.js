/** @type {import('@sveltejs/vite-plugin-svelte').SvelteConfig} */
export default {
  compilerOptions: {
    // Every component under src/ is runes-mode ($props/$state/$derived);
    // pinning it there makes a legacy-mode component a compile error
    // instead of a silent second reactivity model. Dependencies are left
    // to auto-detect: lucide-svelte still ships legacy $$props/<slot>
    // components, which a blanket `runes: true` rejects.
    runes: ({ filename }) => (filename.includes('/src/') ? true : undefined),
  },
}
