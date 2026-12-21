## What

<!-- One unit of work. Link the ledger row in docs/PORTING.md if this ports behavior. -->

## Parity evidence (required for ported behavior)

- [ ] rust-anything recording created from the original (synthetic inputs only)
- [ ] `rust-anything diff` clean
- [ ] `rust-anything gate` passed — paste the summary, including what the recording did **not** cover
- [ ] Unit ledger in `docs/PORTING.md` updated in this PR

## Checks

- [ ] `just check` green locally (fmt, clippy pedantic, tests, cargo-deny)
- [ ] Binary exercised (`doctor` / `serve` + the affected route), not only unit tests
- [ ] Dependencies at latest release; any held bump explained
- [ ] Docs/README/CHANGELOG updated in the same change

## Notes

<!-- Trade-offs, held bumps, device validation still owed, follow-ups. -->
