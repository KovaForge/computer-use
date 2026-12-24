## What this changes

<!-- One or two sentences. Link the issue: "Closes #123". -->

## How it was tested

<!-- Commands you ran, and on which machine (x86-64 / ARM64, GPU or pixman). -->

## Checklist

- [ ] `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass (from `rust/`)
- [ ] No test files added, changed or deleted (see [Contributing](../CONTRIBUTING.md#tests-and-code-come-from-different-authors)), or this is a `tests/<ticket>` branch
- [ ] Docs updated if behaviour a user can see changed
- [ ] No new network access outside `proxy.rs`, and nothing secret written to the log
