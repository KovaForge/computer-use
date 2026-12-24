#!/usr/bin/env bash
# The live suite (#36): every scenario in rust/tests/tests/live_suite_*.rs, against a release build of this
# checkout, driven by a real Claude Code. Prints a pass/fail line per scenario and a summary, and
# writes them to the results dir. Exits 0 only if every scenario ran and passed.
#
#   tests/live/run.sh [--out DIR] [--user NAME] [FILTER...]
#
#   --out DIR    where the results go (default: a new dir under /tmp, printed at the end)
#   --user NAME  when run as root (maclab's `lab exec`), the login user to run as; or HC_LIVE_USER
#   FILTER       run only the scenarios whose names contain one of these (the run then never
#                counts for the release gate)
#
# Env: CARGO_TARGET_DIR (default rust/target), HC_LIVE_CLAUDE (default: `claude` on PATH, mise
# shims resolved), HC_LIVE_MODEL (default haiku), HC_LIVE_MACHINE (a label of yours for the
# results). See tests/live/README.md.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
die() { echo "live suite: $*" >&2; exit 2; }

args=("$@")
out="" user=${HC_LIVE_USER:-} filters=()
while [ $# -gt 0 ]; do
  case $1 in
    --out) out=${2:?--out needs a dir}; shift 2 ;;
    --user) user=${2:?--user needs a name}; shift 2 ;;
    -h|--help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) die "unknown option $1" ;;
    *) filters+=("$1"); shift ;;
  esac
done

# As root (lab exec runs commands as root): run again as the login user, with a clean environment.
if [ "$(id -u)" = 0 ]; then
  [ -n "$user" ] || die "running as root: say which login user to run as, with --user NAME or HC_LIVE_USER"
  home=$(getent passwd "$user" | cut -d: -f6)
  [ -n "$home" ] || die "no user $user"
  exec runuser -u "$user" -- env -i HOME="$home" USER="$user" LOGNAME="$user" LANG=C.UTF-8 \
    PATH="$home/.cargo/bin:$home/.local/bin:$home/.local/share/mise/shims:/usr/local/bin:/usr/bin:/bin" \
    ${CARGO_TARGET_DIR:+CARGO_TARGET_DIR="$CARGO_TARGET_DIR"} \
    ${HC_LIVE_CLAUDE:+HC_LIVE_CLAUDE="$HC_LIVE_CLAUDE"} ${HC_LIVE_MODEL:+HC_LIVE_MODEL="$HC_LIVE_MODEL"} \
    ${HC_LIVE_MACHINE:+HC_LIVE_MACHINE="$HC_LIVE_MACHINE"} \
    bash "$0" "${args[@]}"
fi

[ "$(uname -s)" = Linux ] || die "it needs Linux: the agent's screen is a Wayland compositor"
for tool in cargo dbus-daemon git; do command -v "$tool" >/dev/null || die "it needs $tool"; done
browser=""
for b in chromium chromium-browser google-chrome-stable google-chrome; do
  command -v "$b" >/dev/null && { browser=$b; break; }
done
[ -n "$browser" ] || die "it needs a Chromium-family browser on PATH, for open_url"
claude=${HC_LIVE_CLAUDE:-$(command -v claude || true)}
[ -n "$claude" ] || die "it needs Claude Code: put claude on PATH or set HC_LIVE_CLAUDE"
case "$claude" in */mise/shims/*) claude=$(cd /tmp && mise which claude) || die "can't resolve the mise shim $claude" ;; esac
claude_version=$("$claude" --version 2>/dev/null | head -n1 | awk '{print $1}')
[ -n "$claude_version" ] || die "$claude --version failed: is Claude Code installed and logged in?"

[ -n "$out" ] || out=$(mktemp -d /tmp/hc-live.XXXXXX)
mkdir -p "$out" && out=$(cd "$out" && pwd)
: > "$out/results"

commit=$(git -C "$repo" rev-parse HEAD)
clean=yes; [ -z "$(git -C "$repo" status --porcelain)" ] || clean=no
hyprland=$(Hyprland --version 2>/dev/null | head -n1 | awk '{print $2}')
started=$(date -u +%Y-%m-%dT%H:%M:%SZ)
echo "live suite at ${commit:0:12} (clean: $clean), Claude Code $claude_version, Hyprland ${hyprland:-none}, results in $out"

cd "$repo/rust" || die "no rust/ dir"
target=${CARGO_TARGET_DIR:-$repo/rust/target}
echo "building the release binaries..."
cargo build --release --locked --workspace --bins > "$out/build.log" 2>&1 || { tail -n 30 "$out/build.log"; die "the build failed (see $out/build.log)"; }

export HC_LIVE=1 HC_LIVE_BIN="$target/release" HC_LIVE_CLAUDE="$claude"
listed=0 passed=0 failed=0 missing=0
for file in "$repo"/rust/tests/tests/live_suite_*.rs; do
  t=$(basename "$file" .rs)
  # Which scenarios this binary has (with the filters), to tell any that didn't report.
  names=$(cargo test --release --locked -q -p workspace-tests --test "$t" -- --ignored --list "${filters[@]}" 2>>"$out/build.log" \
    | sed -n 's/^\(.*\): test$/\1/p')
  [ -n "$names" ] || continue
  echo "== $t"
  cargo test --release --locked -p workspace-tests --test "$t" -- --ignored --test-threads=1 "${filters[@]}" > "$out/$t.log" 2>&1
  while IFS= read -r name; do
    listed=$((listed + 1))
    if grep -qxF "test $name ... ok" "$out/$t.log"; then r=pass; passed=$((passed + 1))
    elif grep -qxF "test $name ... FAILED" "$out/$t.log"; then r=fail; failed=$((failed + 1))
    else r=missing; missing=$((missing + 1)); fi
    printf '%-7s %s::%s\n' "$r" "$t" "$name" | tee -a "$out/results"
  done <<<"$names"
done

result=fail
[ "$listed" -gt 0 ] && [ "$failed" = 0 ] && [ "$missing" = 0 ] && result=pass
filtered=no; [ ${#filters[@]} -eq 0 ] || filtered=yes
cat > "$out/summary" <<EOF
suite=hypr-computer-live
commit=$commit
clean=$clean
filtered=$filtered
result=$result
scenarios=$listed
passed=$passed
failed=$failed
missing=$missing
hyprland=$hyprland
claude=$claude_version
model=${HC_LIVE_MODEL:-haiku}
arch=$(uname -m)
kernel=$(uname -r)
machine=${HC_LIVE_MACHINE:-}
started=$started
finished=$(date -u +%Y-%m-%dT%H:%M:%SZ)
EOF
echo "== $result: $passed passed, $failed failed, $missing didn't report, of $listed scenarios"
[ "$failed" = 0 ] && [ "$missing" = 0 ] || echo "   each failure's output is in $out/live_suite_<file>.log"
echo "   results: $out/results, summary: $out/summary"
[ "$result" = pass ]
