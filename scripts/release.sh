#!/usr/bin/env bash
# Release a new version:
#   scripts/release.sh patch|minor|major|promote
#   scripts/release.sh rc [patch|minor|major]
#
#   patch: fixes (0.6.0 -> 0.6.1), minor: features (0.6.1 -> 0.7.0), major: breaking changes.
#   rc [patch|minor|major]: publish a release candidate (vX.Y.Z-rc.N) as a GitHub pre-release
#     (--prerelease --latest=false). Defaults to minor when on a stable version, or bumps
#     rc.N -> rc.(N+1) when already on an -rc.N version.
#   promote: promote the current X.Y.Z-rc.N to stable X.Y.Z (--latest). Running the matching
#     patch|minor|major on X.Y.Z-rc.N also promotes it to X.Y.Z.
#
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
USAGE="usage: scripts/release.sh patch|minor|major|promote | rc [patch|minor|major]"

kind=${1:-}
rc_bump=${2:-}
case "$kind" in
  patch|minor|major|promote)
    [ $# -eq 1 ] || die "$USAGE"
    ;;
  rc)
    [ $# -le 2 ] || die "$USAGE"
    if [ $# -eq 2 ]; then
      case "$rc_bump" in patch|minor|major) ;; *) die "$USAGE" ;; esac
    fi
    ;;
  *) die "$USAGE" ;;
esac

command -v gh >/dev/null || die "needs the GitHub CLI (gh), logged in"
[ "$(git rev-parse --abbrev-ref HEAD)" = main ] || die "switch to main first"
[ -z "$(git status --porcelain --untracked-files=no)" ] || die "commit or stash your changes first"
git fetch -q origin main --tags --force
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "main is not the same as origin/main; pull or push first"

current=$(sed -n 's/^ *"version": *"\([^"]*\)".*/\1/p' .claude-plugin/plugin.json | head -1)
[ -n "$current" ] || die "can't read the version in .claude-plugin/plugin.json"
if [[ "$current" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?$ ]]; then
  major="${BASH_REMATCH[1]}"
  minor="${BASH_REMATCH[2]}"
  patch="${BASH_REMATCH[3]}"
  rc_num="${BASH_REMATCH[5]:-}"
else
  die "can't parse version '$current' in .claude-plugin/plugin.json"
fi

rc_base_kind=""
if [ -n "$rc_num" ]; then
  if [ "$minor" = 0 ] && [ "$patch" = 0 ]; then
    rc_base_kind="major"
  elif [ "$patch" = 0 ]; then
    rc_base_kind="minor"
  else
    rc_base_kind="patch"
  fi
fi

is_prerelease=0
is_promote=0
case "$kind" in
  promote)
    [ -n "$rc_num" ] || die "current version $current is not a release candidate; nothing to promote"
    next="$major.$minor.$patch"
    is_promote=1
    ;;
  patch|minor|major)
    if [ -n "$rc_num" ]; then
      if [ "$kind" = "$rc_base_kind" ]; then
        next="$major.$minor.$patch"
        is_promote=1
      else
        die "current version is $current; run 'scripts/release.sh promote' (or '$rc_base_kind') to release $major.$minor.$patch, or 'scripts/release.sh rc' for the next candidate"
      fi
    else
      case "$kind" in
        patch) next="$major.$minor.$((10#$patch + 1))" ;;
        minor) next="$major.$((10#$minor + 1)).0" ;;
        major) next="$((10#$major + 1)).0.0" ;;
      esac
    fi
    ;;
  rc)
    is_prerelease=1
    if [ -n "$rc_num" ]; then
      if [ -z "$rc_bump" ] || [ "$rc_bump" = "$rc_base_kind" ]; then
        next="$major.$minor.$patch-rc.$((10#$rc_num + 1))"
      else
        case "$rc_bump" in
          major) next="$((10#$major + 1)).0.0-rc.1" ;;
          minor)
            if [ "$patch" -gt 0 ]; then
              next="$major.$((10#$minor + 1)).0-rc.1"
            else
              die "current version is $current; run 'scripts/release.sh rc' for $major.$minor.$patch-rc.$((10#$rc_num + 1))"
            fi
            ;;
          patch)
            die "current version is $current; run 'scripts/release.sh rc' for $major.$minor.$patch-rc.$((10#$rc_num + 1))"
            ;;
        esac
      fi
    else
      rc_bump=${rc_bump:-minor}
      case "$rc_bump" in
        patch) next="$major.$minor.$((10#$patch + 1))-rc.1" ;;
        minor) next="$major.$((10#$minor + 1)).0-rc.1" ;;
        major) next="$((10#$major + 1)).0.0-rc.1" ;;
      esac
    fi
    ;;
esac

wf_latest_on() {
  local wf=$1 commit=$2
  gh run list --workflow "$wf" --commit "$commit" --limit 1 --json status,conclusion \
    --jq '.[0] // empty | "\(.status)\t\(.conclusion)"' 2>/dev/null | head -n 1 || true
}

normalize_version_file() {
  case "$1" in
    .claude-plugin/plugin.json)
      LC_ALL=C awk '
        !done && /^[[:space:]]*"version":[[:space:]]*"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?",?$/ {
          sub(/"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?"/, "\"<VERSION>\"")
          done = 1
        }
        { print }'
      ;;
    rust/Cargo.toml)
      LC_ALL=C awk '
        /^\[/ { section = $0 }
        section == "[workspace.package]" && /^version *= *"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?"$/ {
          $0 = "version = \"<VERSION>\""
        }
        { print }'
      ;;
    rust/Cargo.lock)
      LC_ALL=C awk '
        function flush() {
          for (i = 1; i <= n; i++) {
            if (member && lines[i] ~ /^version = "(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.(0|[1-9][0-9]*))?"$/) {
              lines[i] = "version = \"<VERSION>\""
            }
            print lines[i]
          }
          n = 0
        }
        /^\[\[package\]\]$/ { flush(); member = 1 }
        /^source = / { member = 0 }
        { lines[++n] = $0 }
        END { flush() }'
      ;;
    *) return 1 ;;
  esac
}

is_version_bump_only() {
  local commit=$1 raw meta path old_mode new_mode status
  git rev-parse -q --verify "$commit^" >/dev/null 2>&1 || return 1
  git rev-parse -q --verify "$commit^2" >/dev/null 2>&1 && return 1
  raw=$(git diff-tree --no-commit-id --raw -r --no-renames "$commit")
  [ -n "$raw" ] || return 1
  while IFS=$'\t' read -r meta path; do
    read -r old_mode new_mode _ _ status <<<"$meta"
    [ "$status" = M ] || return 1
    [ "${old_mode#:}" = "$new_mode" ] || return 1
    case "$path" in
      .claude-plugin/plugin.json|rust/Cargo.toml|rust/Cargo.lock) ;;
      *) return 1 ;;
    esac
    if git diff --no-color -U0 "$commit^" "$commit" -- "$path" | grep -q '^\\ No newline'; then
      return 1
    fi
    cmp -s <(git show "$commit^:$path" | normalize_version_file "$path") \
      <(git show "$commit:$path" | normalize_version_file "$path") || return 1
  done <<<"$raw"
  return 0
}

# rust and ci must already be green on this commit (#184); the latest run of each counts.
# On promote, a workflow with no run on HEAD may inherit the green run from the commit
# beneath version-bump-only commits, but an explicit non-green run on HEAD is never overridden.
head_sha=$(git rev-parse HEAD)
green_status=$(printf 'completed\tsuccess')
not_green=()
for wf in rust ci; do
  st=$(wf_latest_on "$wf" "$head_sha")
  if [ "$st" = "$green_status" ]; then
    continue
  fi
  if [ -z "$st" ] && [ "$is_promote" = 1 ]; then
    cur="$head_sha"
    while [ -z "$st" ] && is_version_bump_only "$cur"; do
      cur=$(git rev-parse "$cur^")
      st=$(wf_latest_on "$wf" "$cur")
    done
  fi
  [ "$st" = "$green_status" ] || not_green+=("$wf")
done
if [ ${#not_green[@]} -gt 0 ]; then
  for wf in "${not_green[@]}"; do
    printf '%s has no successful run on %s. Start it with: gh workflow run %s --ref main\n' "$wf" "${head_sha:0:10}" "$wf" >&2
  done
  die "rust and ci must both be green on ${head_sha:0:10} before a release; start the ones above, wait for them, then run this again"
fi
git rev-parse -q --verify "refs/tags/v$next" >/dev/null && die "v$next already exists"
if [ "$is_prerelease" = 1 ]; then
  since=$(git describe --tags --abbrev=0 --match 'v[0-9]*' 2>/dev/null || true)
else
  since=$(git describe --tags --abbrev=0 --match 'v[0-9]*' --exclude '*-*' 2>/dev/null || true)
fi
echo "Releasing v$next (was v$current). Changes since ${since:-the start}:"
git log --oneline --no-merges ${since:+"$since"..HEAD} | sed 's/^/  /'
printf 'Continue? [y/N] '; read -r ans; [ "$ans" = y ] || die "aborted"

# The one version, in every place that says it: plugin.json, the workspace's [workspace.package], and each
# workspace member in Cargo.lock (a package with no `source`). Nothing else in Cargo.lock changes.
current_re=${current//./\\.}
sed -i.bak "s/\"version\": \"$current_re\"/\"version\": \"$next\"/" .claude-plugin/plugin.json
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
release_flags=(--latest)
if [ "$is_prerelease" = 1 ]; then
  release_flags=(--prerelease --latest=false)
fi
gh release create "v$next" --verify-tag "${release_flags[@]}" --title "v$next" --generate-notes ${since:+--notes-start-tag "$since"} \
  "${files[@]}" >/dev/null || die "v$next is tagged, but creating its GitHub release failed; run this again after deleting the tag, or create the release by hand"
if [ "$is_prerelease" = 1 ]; then
  echo "Released v$next (pre-release): $(gh release view "v$next" --json url --jq .url)"
  echo "Users get it with: hypr-computer update --channel=rc"
else
  echo "Released v$next: $(gh release view "v$next" --json url --jq .url)"
  echo "Users get it with: hypr-computer update"
fi
