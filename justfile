# 9router-rs task runner. Latest just: cargo install just
# Every recipe mirrors what CI runs; local first, CI confirms.

default:
    @just --list

# Format, lint (pedantic), test, dependency hygiene
check: fmt-check clippy test deny

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all --check

clippy:
    cargo clippy --all-targets --locked -- -D warnings

test:
    cargo nextest run --locked

deny:
    cargo deny check

# Latest everything: bump the lockfile, then re-run the full check
update:
    cargo update
    just check

serve:
    cargo run --release -- serve

doctor:
    cargo run --release -- doctor

build:
    cargo build --release --locked
