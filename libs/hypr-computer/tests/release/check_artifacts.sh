#!/usr/bin/env bash
# #35: CI builds the Rust binaries for both architectures and attaches them to
# a workflow run. Written from the spec by the test agent; the implementation
# may not change it.
#
#   bash tests/release/check_artifacts.sh --dir DIR   # artifacts already downloaded
#   bash tests/release/check_artifacts.sh --sha SHA   # the run of the binaries workflow for SHA (needs gh)
#
# The interface it checks:
# - A workflow `.github/workflows/binaries.yml`, named `binaries`, runs on every
#   pull request and on every push to main.
# - It builds the four binaries, `cargo build --release --locked`, natively on
#   an x86-64 runner (ubuntu-latest) and an ARM64 one (ubuntu-24.04-arm).
# - Each build uploads one artifact, `hypr-computer-linux-<arch>`, <arch> as
#   `uname -m` prints it (x86_64, aarch64), holding exactly these files at its
#   top level: hypr-computer, hypr-computer-daemon, hypr-computer-shim,
#   hypr-computer-screen. (Artifacts drop the execute bit; the installer sets it.)
# - A last job downloads both artifacts (one dir per artifact, as
#   actions/download-artifact and `gh run download` lay them out) and runs
#   this script with --dir on them, so the run fails if one is missing or wrong.
#
# --dir DIR: DIR/hypr-computer-linux-x86_64/ and DIR/hypr-computer-linux-aarch64/
# must each hold the four binaries, each a 64-bit little-endian ELF executable
# for that architecture.
# --sha SHA: finds the latest successful run of `binaries` for commit SHA,
# downloads its artifacts into a temp dir and checks them as --dir does.
set -euo pipefail

BINARIES=(hypr-computer hypr-computer-daemon hypr-computer-shim hypr-computer-screen)
# ELF e_machine of each architecture, as `uname -m` names it.
machine_of() { case $1 in x86_64) echo 62 ;; aarch64) echo 183 ;; esac; }

die() { echo "FAIL $*" >&2; exit 1; }

# The unsigned little-endian integer of `len` bytes at `offset` in `file`.
le() {
  local n=0 shift=1 b
  for b in $(od -An -v -t u1 -j "$2" -N "$3" "$1"); do n=$((n + b * shift)) shift=$((shift * 256)); done
  echo "$n"
}

check_dir() {
  local dir=$1 fails=0
  [ -d "$dir" ] || die "$dir is not a directory"
  for arch in x86_64 aarch64; do
    local art="$dir/hypr-computer-linux-$arch"
    if [ ! -d "$art" ]; then
      echo "FAIL no artifact hypr-computer-linux-$arch (found: $(ls "$dir" | tr '\n' ' '))"
      fails=$((fails + 1)); continue
    fi
    local extra
    extra=$(ls -A "$art" | grep -vxF -f <(printf '%s\n' "${BINARIES[@]}") || true)
    if [ -n "$extra" ]; then
      echo "FAIL hypr-computer-linux-$arch holds more than the four binaries: $(echo $extra)"
      fails=$((fails + 1))
    fi
    for bin in "${BINARIES[@]}"; do
      local f="$art/$bin" what="hypr-computer-linux-$arch/$bin"
      if [ ! -s "$f" ]; then echo "FAIL $what is missing or empty"; fails=$((fails + 1)); continue; fi
      if [ "$(head -c 4 "$f" | od -An -t x1 | tr -d ' ')" != 7f454c46 ]; then
        echo "FAIL $what is not an ELF file"; fails=$((fails + 1)); continue
      fi
      local class endian type machine
      class=$(le "$f" 4 1) endian=$(le "$f" 5 1) type=$(le "$f" 16 2) machine=$(le "$f" 18 2)
      if [ "$class" != 2 ] || [ "$endian" != 1 ]; then
        echo "FAIL $what is not a 64-bit little-endian ELF"; fails=$((fails + 1)); continue
      fi
      if [ "$type" != 2 ] && [ "$type" != 3 ]; then
        echo "FAIL $what is not an executable (ELF type $type)"; fails=$((fails + 1)); continue
      fi
      if [ "$machine" != "$(machine_of "$arch")" ]; then
        echo "FAIL $what is built for ELF machine $machine, not $arch ($(machine_of "$arch"))"
        fails=$((fails + 1)); continue
      fi
      echo "ok   $what"
    done
  done
  [ "$fails" = 0 ] || die "$fails problem(s) with the release artifacts in $dir"
  echo "ok: both architectures' binaries are there"
}

case "${1:-}" in
  --dir) [ -n "${2:-}" ] || die "usage: $0 --dir DIR"; check_dir "$2" ;;
  --sha)
    sha=${2:-}; [ -n "$sha" ] || die "usage: $0 --sha SHA"
    command -v gh >/dev/null || die "--sha needs the GitHub CLI (gh), logged in"
    sha=$(git rev-parse "$sha^{commit}" 2>/dev/null || echo "$sha")
    run=$(gh run list --workflow binaries.yml --commit "$sha" --status success --limit 1 \
      --json databaseId --jq '.[0].databaseId // empty' 2>/dev/null || true)
    [ -n "$run" ] || die "no successful run of the binaries workflow (.github/workflows/binaries.yml) for $sha"
    tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
    gh run download "$run" -D "$tmp" || die "can't download the artifacts of run $run"
    echo "run $run of binaries for $sha"
    check_dir "$tmp" ;;
  *) sed -n '2,/^set /s/^# \{0,1\}//p' "$0" | sed '$d'; exit 2 ;;
esac
