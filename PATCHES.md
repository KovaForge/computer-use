# Our patches on hypr-computer

Base: upstream `v1.5.1` (`943d2a3332bb0a5674074736632e872db2f11cb7`) of [malik-na/hypr-computer](https://github.com/malik-na/hypr-computer). This host installs branch `kovaforge/hypr-computer`, built from source (`cd rust && cargo build --release --locked`, then `scripts/dev-install.sh --from=rust/target/release`), not upstream's release binaries.
Check this list against the branch: `git log --no-merges v1.5.1..kovaforge/hypr-computer`.

We follow the [grow-together](https://github.com/BriarForge/skills/tree/main/grow-together) skill: a limitation whose cause is in hypr-computer is fixed here, one commit per fix with tests, recorded below, and offered upstream once tested. When this list is empty and stays empty across an upgrade, install upstream directly.

| # | Where | What was wrong | Our issue | Commits | Upstream |
|---|---|---|---|---|---|

No patches yet.

## Upgrading

Start a new branch from the new upstream tag, replay the rows above in order, rebuild and reinstall. Never push upstream's `main` or tags to this fork: `binaries.yml` and `tla.yml` run on pushes to `main`.
