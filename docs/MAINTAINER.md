# Maintainer checklist

One-time GitHub settings that cannot live in the repo tree:

- [ ] Description: `9Router rewritten in Rust — Zen free + Kilo free first, ported under rust-anything parity gates`
- [ ] Topics: `rust`, `llm-gateway`, `ai-gateway`, `openai-proxy`,
      `anthropic`, `9router`, `opencode`, `kilo-code`, `actix-web`, `tokio`
- [ ] Social preview image: `assets/logo.png`
- [ ] Private vulnerability reporting: on (SECURITY.md depends on it)
- [ ] Dependabot alerts + security updates: on
- [ ] Branch protection on `main` **without** a PR requirement — the
      workflow is direct-to-main (Muse snapshot pushes + maintainer
      workflow commits), so requiring PRs would break it. Protect
      against force-pushes and branch deletion only; CI is
      manual-dispatch, so no required status checks until a lane ships
- [ ] Actions: workflow permissions read-only by default (workflows
      declare their own), no cache storage

Per release:

1. `just update` (latest everything) and fix forward.
2. Roll `CHANGELOG.md`: `## Unreleased` → `## X.Y.Z — YYYY-MM-DD` with
   Added / Fixed / Changed / Documentation / Maintenance sections.
3. Bump `workspace.package.version`, run `scripts/check.sh`.
4. Tag `vX.Y.Z` and push the tag; the release workflow builds, checksums
   and publishes notes from the changelog section.
5. Device-validate the Termux build before announcing Android support.
