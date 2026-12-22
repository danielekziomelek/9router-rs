# Porting evidence

Every unit in this port was recorded, diffed exact and gated with
[rust-anything](https://github.com/erkamyaman/rust-anything) before
landing (see `docs/PORTING.md` for the per-unit ledger: sources,
case counts, fuzz results, gaps and commits).

The raw evidence trees under `porting/units/` (recorded cases,
throwaway source copies, unit crates) were removed on 2026-12-22
after the migration passed its device gates, to keep the repo
small. They remain in git history before that date if ever needed.

New units still follow the same loop; record fresh evidence locally
and summarize it in the ledger rather than committing case files.
