#!/usr/bin/env bash
# Release a new version: scripts/release.sh patch|minor|major
#   patch: fixes (0.6.0 -> 0.6.1), minor: features (0.6.1 -> 0.7.0), major: breaking changes.
# Bumps the version in .claude-plugin/plugin.json, rust/Cargo.toml and rust/Cargo.lock together, pushes that
# commit to main and waits for its binaries run, packs that run's binaries with install.sh into one
# hypr-computer-linux-<arch>.tar.gz per arch, then pushes the tag and creates the GitHub Release with both
# attached. Users' `hypr-computer update` installs it.
# Before asking or changing anything it requires a successful latest run of the rust and ci
# workflows on the commit being released (start them with `gh workflow run <wf> --ref main`). The bump
# commit only changes version numbers, so it does not re-run rust or ci.
set -euo pipefail
cd "$(dirname "$0")/.."
die() { printf '\033[31merror:\033[0m %s\n' "$*" >&2; exit 1; }

BINARIES=(hypr-computer hypr-computer-daemon hypr-computer-shim hypr-computer-screen)

kind=${1:-}
case "$kind" in patch|minor|major) ;; *) die "usage: scripts/release.sh patch|minor|major" ;; esac
command -v gh >/dev/null || die "needs the GitHub CLI (gh), logged in"
[ "$(git rev-parse --abbrev-ref HEAD)" = main ] || die "switch to main first"
[ -z "$(git status --porcelain --untracked-files=no)" ] || die "commit or stash your changes first"
git fetch -q origin main --tags
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "main is not the same as origin/main; pull or push first"

current=$(sed -n 's/^ *"version": *"\([^"]*\)".*/\1/p' .claude-plugin/plugin.json | head -1)
[ -n "$current" ] || die "can't read the version in .claude-plugin/plugin.json"
IFS=. read -r major minor patch <<<"$current"
case "$kind" in
  patch) next="$major.$minor.$((patch + 1))" ;;
  minor) next="$major.$((minor + 1)).0" ;;
  major) next="$((major + 1)).0.0" ;;
esac
# rust and ci must already be green on this commit (#184); the latest run of each counts.
head_sha=$(git rev-parse HEAD)
not_green=()
for wf in rust ci; do
  latest=$(gh run list --workflow "$wf" --commit "$head_sha" --limit 1 --json status,conclusion \
    --jq '.[0] | "\(.status)\t\(.conclusion)"' 2>/dev/null | head -n 1 || true)
  [ "$latest" = "$(printf 'completed\tsuccess')" ] || not_green+=("$wf")
done
if [ ${#not_green[@]} -gt 0 ]; then
  for wf in "${not_green[@]}"; do
    printf '%s has no successful run on %s. Start it with: gh workflow run %s --ref main\n' "$wf" "${head_sha:0:10}" "$wf" >&2
  done
  die "rust and ci must both be green on ${head_sha:0:10} before a release; start the ones above, wait for them, then run this again"
fi
git rev-parse -q --verify "refs/tags/v$next" >/dev/null && die "v$next already exists"
since=$(git describe --tags --abbrev=0 2>/dev/null || true)
echo "Releasing v$next (was v$current). Changes since ${since:-the start}:"
git log --oneline --no-merges ${since:+"$since"..HEAD} | sed 's/^/  /'
printf 'Continue? [y/N] '; read -r ans; [ "$ans" = y ] || die "aborted"

# The one version, in every place that says it: plugin.json, the workspace's [workspace.package], and each
# workspace member in Cargo.lock (a package with no `source`). Nothing else in Cargo.lock changes.
sed -i.bak "s/\"version\": \"$current\"/\"version\": \"$next\"/" .claude-plugin/plugin.json
awk -v v="$next" '
  /^\[/ { section = $0 }
  section == "[workspace.package]" && /^version *=/ { $0 = "version = \"" v "\"" }
  { print }' rust/Cargo.toml >rust/Cargo.toml.bak && mv rust/Cargo.toml.bak rust/Cargo.toml
awk -v v="$next" '
  function flush() { for (i = 1; i <= n; i++) { if (member && lines[i] ~ /^version = /) lines[i] = "version = \"" v "\""; print lines[i] } n = 0 }
  /^\[\[package\]\]$/ { flush(); member = 1 }
  /^source = / { member = 0 }
  { lines[++n] = $0 }
  END { flush() }' rust/Cargo.lock >rust/Cargo.lock.bak && mv rust/Cargo.lock.bak rust/Cargo.lock
rm -f .claude-plugin/plugin.json.bak
git commit -qm "Release v$next" .claude-plugin/plugin.json rust/Cargo.toml rust/Cargo.lock
git push -q origin main
sha=$(git rev-parse HEAD)

# The id of the latest run of workflow $1 on the release commit (event $2), once it has started.
run_of() {
  local run=""
  for _ in $(seq 1 60); do
    run=$(gh run list --workflow "$1" --event "$2" --commit "$sha" --json databaseId --jq '.[0].databaseId' 2>/dev/null || true)
    [ -n "$run" ] && break; sleep 5
  done
  echo "$run"
}

# Only binaries runs on the bump push; rust and ci were already green on the commit before it.
echo "Waiting for binaries on ${sha:0:10}..."
run=$(run_of binaries push)
[ -n "$run" ] || die "binaries never started for ${sha:0:10}; v$next was not tagged"
gh run watch "$run" --exit-status >/dev/null || die "binaries failed on ${sha:0:10}; v$next was not tagged. Fix it, then run this again."

# The release's assets: that binaries run's artifacts, checked, packed with this commit's install.sh.
assets=$(mktemp -d)
trap 'rm -rf "$assets"' EXIT
gh run download "$run" -D "$assets/artifacts" >/dev/null 2>&1 \
  || die "can't download the binaries artifacts of run $run for ${sha:0:10}; v$next was not tagged"
tests/release/check_artifacts.sh --dir "$assets/artifacts" \
  || die "the binaries artifacts of run $run for ${sha:0:10} failed the check; v$next was not tagged"
files=()
for arch in x86_64 aarch64; do
  stage="$assets/stage-$arch"
  mkdir -p "$stage"
  for b in "${BINARIES[@]}"; do cp "$assets/artifacts/hypr-computer-linux-$arch/$b" "$stage/$b"; chmod 0755 "$stage/$b"; done
  git show "$sha:install.sh" >"$stage/install.sh"
  # No extended attributes: macOS tar would add its own (com.apple.provenance), which GNU tar warns about
  # on every install.
  COPYFILE_DISABLE=1 tar --no-xattrs -C "$stage" -czf "$assets/hypr-computer-linux-$arch.tar.gz" "${BINARIES[@]}" install.sh
  files+=("$assets/hypr-computer-linux-$arch.tar.gz")
done

git tag -a "v$next" -m "v$next"
git push -q origin "v$next"
gh release create "v$next" --verify-tag --latest --title "v$next" --generate-notes ${since:+--notes-start-tag "$since"} \
  "${files[@]}" >/dev/null || die "v$next is tagged, but creating its GitHub release failed; run this again after deleting the tag, or create the release by hand"
echo "Released v$next: $(gh release view "v$next" --json url --jq .url)"
echo "Users get it with: hypr-computer update"
