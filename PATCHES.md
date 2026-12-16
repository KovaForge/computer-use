# Our patches on hypr-computer

Base: upstream `v1.5.1` (`943d2a3332bb0a5674074736632e872db2f11cb7`) of [malik-na/hypr-computer](https://github.com/malik-na/hypr-computer). This host installs branch `kovaforge/hypr-computer`, built from source (`cd rust && cargo build --release --locked`, then `scripts/dev-install.sh --from=rust/target/release`), not upstream's release binaries.
Check this list against the branch: `git log --no-merges v1.5.1..kovaforge/hypr-computer`.

We follow the [grow-together](https://github.com/BriarForge/skills/tree/main/grow-together) skill: a limitation whose cause is in hypr-computer is fixed here, one commit per fix with tests, recorded below, and offered upstream once tested. When this list is empty and stays empty across an upgrade, install upstream directly.

| # | Where | What was wrong | Our issue | Commits | Upstream |
|---|---|---|---|---|---|
| 1 | `rust/crates/daemon/src/owner.rs` (`Gate`, `Owner::gate`), `serve.rs`; tests in `rust/tests/`; notes in `specs/Notice.md`, `specs/SessionLifecycle.md` | A client that connects, initialises and lists tools but calls none (OpenBot's Grok health probe: 3 per 5 min) got a session, a headless screen, a notice, a live view and a "done" notice, about 36 times an hour. The session now opens with the connection's first tool call, which waits up to 5 s for the screen. `tools/list` needs no session. | OpenBot probe notifications | 7820e51 | Not yet proposed: ready to offer as one PR from upstream `main` (code, `notice_lazy_spec.rs` and the `spec29` helper only). The edits to other existing tests would need a `tests/*` branch upstream (`tests-untouched`). Known gaps: `save_workflow` and `forget_workflow` still open a session (every tool goes through `admit_call`); an idle connection is no longer a session, so an install or update without `--restart` stops the daemon under it. |
| 2 | `rust/crates/tools/src/desktop_{screenshot,windows,input}.rs` and `registry.rs`; `domain/src/desktop.rs`, `adapters/src/user_desktop.rs`, `ports`, `daemon`; `docs/reference.md`; tests in `rust/tests/` (`desktop_tools_spec.rs`) | Agents could only use their own screen, not windows on the user's real Hyprland desktop. Three added tools: `desktop_screenshot` and `desktop_windows` (read only, always on) and `desktop_input` (real mouse and keyboard, off until `desktop_input = true` in `config.toml`). | OpenBot desktop hybrid | 66871ef | Not proposed: upstream keeps the user's desktop untouched by design. Known gaps: password pages inside a browser are not detected; layer surfaces (panels, notifications) over a point are not seen; Omarchy (Hyprland Lua dispatchers) only. |

## Upgrading

Start a new branch from the new upstream tag, replay the rows above in order, rebuild and reinstall. Never push upstream's `main` or tags to this fork: `binaries.yml` and `tla.yml` run on pushes to `main`.
