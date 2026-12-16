# Our patches on hypr-computer

Base: upstream `v1.5.1` (`943d2a3332bb0a5674074736632e872db2f11cb7`) of [malik-na/hypr-computer](https://github.com/malik-na/hypr-computer). This host installs branch `kovaforge/hypr-computer`, built from source (`cd rust && cargo build --release --locked`, then `scripts/dev-install.sh --from=rust/target/release`), not upstream's release binaries.
Check this list against the branch: `git log --no-merges v1.5.1..kovaforge/hypr-computer`.

We follow the [grow-together](https://github.com/BriarForge/skills/tree/main/grow-together) skill: a limitation whose cause is in hypr-computer is fixed here, one commit per fix with tests, recorded below, and offered upstream once tested. When this list is empty and stays empty across an upgrade, install upstream directly.

| # | Where | What was wrong | Our issue | Commits | Upstream |
|---|---|---|---|---|---|
| 1 | `rust/crates/daemon/src/owner.rs` (`Gate`, `Owner::gate`), `serve.rs`; tests in `rust/tests/`; notes in `specs/Notice.md`, `specs/SessionLifecycle.md` | A client that connects, initialises and lists tools but calls none (OpenBot's Grok health probe: 3 per 5 min) got a session, a headless screen, a notice, a live view and a "done" notice, about 36 times an hour. The session now opens with the connection's first tool call, which waits up to 5 s for the screen. `tools/list` needs no session. | OpenBot probe notifications | 7820e51 | Not yet proposed: ready to offer as one PR from upstream `main` (code, `notice_lazy_spec.rs` and the `spec29` helper only). The edits to other existing tests would need a `tests/*` branch upstream (`tests-untouched`). Known gaps: `save_workflow` and `forget_workflow` still open a session (every tool goes through `admit_call`); an idle connection is no longer a session, so an install or update without `--restart` stops the daemon under it. |

## Upgrading

Start a new branch from the new upstream tag, replay the rows above in order, rebuild and reinstall. Never push upstream's `main` or tags to this fork: `binaries.yml` and `tla.yml` run on pushes to `main`.
