#!/usr/bin/env bash
# End-to-end test of the install, update and rollback paths, against the Rust
# binaries (#40). Interface: tests/install/README.md, "Layer 4".
#
#   bash tests/e2e/update.sh                       # builds the release binaries first
#   HC_BINARIES=rust/target/release bash tests/e2e/update.sh
#
# It needs Linux, git, curl, tar, python3 (v0.8's installer and this script's
# checks use it) and the tag v0.8.0 in this checkout (`git fetch --tags`). It
# needs no root, no Hyprland session, no systemd and no agent client: each
# scenario runs in a throwaway HOME and XDG_RUNTIME_DIR under one temp dir,
# with the fakes in tests/install/fakes first on PATH, and releases served as
# file:// URLs: v0.8.0 (the real tag's tree) and v1.0.0 (this checkout) from a
# throwaway git repo, the binaries from a throwaway releases dir. It touches
# nothing outside its temp dir, and leaves nothing running.
set -euo pipefail

SRC="$(cd "$(dirname "$0")/../.." && pwd)"
FAKES="$SRC/tests/install/fakes"
T="$(mktemp -d /tmp/hc-update-e2e.XXXXXX)"
fails=0
check() { if eval "$2"; then echo "ok   $1"; else echo "FAIL $1"; fails=$((fails + 1)); fi; }
die() { echo "error: $*" >&2; exit 2; }

cleanup() {
  local f p
  for f in "$T"/w*/state/daemon.pids; do
    [ -e "$f" ] || continue
    while read -r p; do kill -9 "$p" 2>/dev/null || true; done <"$f"
  done
  pkill -KILL -f "$T/" 2>/dev/null || true
  rm -rf "$T"
}
trap cleanup EXIT

# Never reach the desktop, the session bus or the user's own settings.
unset WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE DBUS_SESSION_BUS_ADDRESS DISPLAY \
  XDG_CONFIG_HOME XDG_DATA_HOME XDG_STATE_HOME XDG_CACHE_HOME CODEX_HOME
REAL_PATH=$(tr : '\n' <<<"$PATH" | grep -v /mise/shims | paste -sd: -)

git -C "$SRC" rev-parse -q --verify 'v0.8.0^{commit}' >/dev/null || die "needs the tag v0.8.0: git fetch --tags"
BINARIES=(hypr-computer hypr-computer-daemon hypr-computer-shim hypr-computer-screen)
if [ -z "${HC_BINARIES:-}" ]; then
  echo "## building the release binaries"
  (cd "$SRC/rust" && cargo build --release --locked -q "${BINARIES[@]/#/--bin=}")
  target=$(cd "$SRC/rust" && cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
  HC_BINARIES="$target/release"
fi
for b in "${BINARIES[@]}"; do [ -x "$HC_BINARIES/$b" ] || die "no $b in $HC_BINARIES"; done
ASSET="hypr-computer-linux-$(uname -m).tar.gz"

# The fakes.
mkdir -p "$T/fakebin" "$T/nopy"
for f in systemctl claude hyprctl uv mise; do cp "$FAKES/$f" "$T/fakebin/$f"; done
for f in sudo pacman gh codex gemini opencode cursor-agent; do cp "$FAKES/forbidden" "$T/fakebin/$f"; done
# On PATH first while v1.0 runs: it needs no Python.
for f in python3 python; do cp "$FAKES/forbidden" "$T/nopy/$f"; done

# The releases' sources: v0.8.0 as tagged, v1.0.0 as this checkout.
echo "## building the releases"
git init -q --bare "$T/repo.git"
mkdir -p "$T/work" "$T/repo.git/archive/refs/tags"
g() { git -C "$T/work" -c user.name=e2e -c user.email=e2e@test -c advice.detachedHead=false "$@"; }
g init -q -b main
git -C "$SRC" archive v0.8.0 | tar x -C "$T/work"
g add -A && g commit -qm v0.8.0 && g tag v0.8.0
g rm -rq . && git -C "$T/work" clean -qfdx
git -C "$SRC" ls-files -z | (cd "$SRC" && xargs -0 tar c --no-recursion) | tar x -C "$T/work"
sed -i 's/"version": "[^"]*"/"version": "1.0.0"/' "$T/work/.claude-plugin/plugin.json"
g add -A && g commit -qm v1.0.0 && g tag v1.0.0
g push -q "$T/repo.git" HEAD:refs/heads/main v0.8.0 v1.0.0
for tag in v0.8.0 v1.0.0; do
  g archive --format=tar.gz --prefix="hypr-computer-${tag#v}/" -o "$T/repo.git/archive/refs/tags/$tag.tar.gz" "$tag"
done
git -C "$SRC" show v0.8.0:install.sh >"$T/v08-install.sh"
export HYPR_COMPUTER_REPO="file://$T/repo.git"

# A fresh machine: its own HOME, runtime dir, fake state and releases.
n=0
world() {
  n=$((n + 1)); W="$T/w$n"
  mkdir -p "$W/home/.local/bin" "$W/run" "$W/state" "$W/releases"
  chmod 700 "$W/run"
  export HOME="$W/home" XDG_RUNTIME_DIR="$W/run" HC_FAKE_STATE="$W/state"
  export HYPR_COMPUTER_RELEASES="file://$W/releases"
  export PATH="$T/fakebin:$HOME/.local/bin:$REAL_PATH"
  DIR="$HOME/.local/share/hypr-computer" LIB="$HOME/.local/lib/hypr-computer"
  SHIM="$LIB/hypr-computer-shim"
}

# publish TAG [broken] [tweak] [latest]: this machine's binaries asset.
publish() {
  local tag=$1 stage="$W/stage-$1" b; shift
  mkdir -p "$stage"
  for b in "${BINARIES[@]}"; do cp "$HC_BINARIES/$b" "$stage/$b"; done
  cp "$SRC/install.sh" "$stage/install.sh"
  for opt in "$@"; do
    case $opt in
      broken) printf '#!/bin/sh\necho broken >&2\nexit 1\n' >"$stage/hypr-computer-daemon" ;;
      tweak) for b in "${BINARIES[@]}"; do printf '\nrelease %s\n' "$tag" >>"$stage/$b"; done ;;
    esac
  done
  chmod 755 "${BINARIES[@]/#/$stage/}"
  local dirs=("$W/releases/download/$tag")
  [[ " $* " == *" latest "* ]] && dirs+=("$W/releases/latest/download")
  for d in "${dirs[@]}"; do mkdir -p "$d"; tar -C "$stage" -czf "$d/$ASSET" "${BINARIES[@]}" install.sh; done
}

# v0.8.0 installed by its own installer, registered with every client, plus
# saved profiles and user settings.
install_v08() {
  mkdir -p "$HOME/.codex" "$HOME/.gemini" "$HOME/.cursor" "$HOME/.config/opencode" "$HOME/.config/hypr-computer"
  printf 'model = "o3"\n\n[mcp_servers.other]\ncommand = "other-mcp"\n' >"$HOME/.codex/config.toml"
  echo '{"theme": "Dracula", "mcpServers": {"other": {"command": "other-mcp"}}}' >"$HOME/.gemini/settings.json"
  echo '{"mcpServers": {"other": {"command": "other-mcp"}}}' >"$HOME/.cursor/mcp.json"
  echo '{}' >"$HOME/.claude.json"
  bash "$T/v08-install.sh" --yes --no-system --ref=v0.8.0 --clients=claude,codex,opencode,gemini,cursor \
    >"$W/v08.out" 2>&1 || { cat "$W/v08.out"; die "v0.8.0 didn't install"; }
  [ "$(hypr-computer version)" = 0.8.0 ] || die "v0.8.0 isn't working: $(hypr-computer version 2>&1)"
  # A user setting inside the registration.
  python3 - "$HOME/.gemini/settings.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p))
d["mcpServers"]["hypr-computer"]["env"] = {"HYPR_COMPUTER_MAX_EDGE": "1024"}
json.dump(d, open(p, "w"), indent=2)
PY
  printf '[screen]\nwidth = 1440\n' >"$HOME/.config/hypr-computer/config.toml"
  local p
  for p in work bank; do
    mkdir -p "$DIR/profiles/$p/Default"
    head -c 4096 /dev/urandom >"$DIR/profiles/$p/Default/Cookies"
    echo "{\"name\": \"$p\"}" >"$DIR/profiles/$p/Default/Preferences"
    ln -s "myhost-4242" "$DIR/profiles/$p/SingletonLock"
    chmod 600 "$DIR/profiles/$p/Default/"*; chmod 700 "$DIR/profiles/$p/Default" "$DIR/profiles/$p"
  done
  chmod 700 "$DIR/profiles"
}

# The download fallback's kind of v0.8 install: no .git.
as_tarball_install() { rm -rf "$DIR/.git"; }

# Every entry under $1: path, kind, mode, link target, and each file's hash.
snap_dir() {
  [ -e "$1" ] || { echo "(none)"; return; }
  (cd "$1" && find . \( -path ./.cache -o -path ./.local/state -o -path ./.local/share/hypr-computer/.git \) -prune \
      -o -printf '%p %y %m %l\n' | sort
   cd "$1" && find . \( -path ./.cache -o -path ./.local/state -o -path ./.local/share/hypr-computer/.git \) -prune \
      -o -type f -print0 | sort -z | xargs -0 -r sha256sum)
}
# The whole machine: HOME, the claude registrations, what systemd has enabled.
snap_all() { snap_dir "$HOME"; echo "## claude"; snap_dir "$HC_FAKE_STATE/claude"; echo "## enabled"; ls "$HC_FAKE_STATE/systemd/enabled" 2>/dev/null || true; }

# Runs a command as the user, with no Python on PATH; output in $W/out.
as_user() { PATH="$T/nopy:$PATH" "$@" >"$W/out" 2>&1; }
no_uv() { touch "$HC_FAKE_STATE/uv-forbidden"; }

# Whether $1's hypr-computer entry starts the installed shim, with no arguments.
points_at_shim() {
  python3 - "$1" "$HOME" "$SHIM" "$HC_FAKE_STATE" <<'PY'
import json, os, sys, tomllib
client, home, shim, state = sys.argv[1:5]
def j(p):
    return json.load(open(os.path.join(home, p)))
if client == "claude":
    lines = open(os.path.join(state, "claude", "hypr-computer")).read().splitlines()
    ok = lines[0] == "user" and lines[1:] == [shim]
elif client == "codex":
    e = tomllib.load(open(os.path.join(home, ".codex/config.toml"), "rb"))["mcp_servers"]["hypr-computer"]
    ok = e["command"] == shim and not e.get("args")
elif client == "opencode":
    m = j(".config/opencode/opencode.json")["mcp"]
    es = [e for e in (m.get("servers", {}).get("hypr-computer"), m.get("hypr-computer")) if e]
    ok = len(es) == 1 and es[0].get("type") == "local" and es[0].get("command") == [shim]
else:
    e = j({"gemini": ".gemini/settings.json", "cursor": ".cursor/mcp.json"}[client])["mcpServers"]["hypr-computer"]
    ok = e["command"] == shim and not e.get("args") and (client != "cursor" or e.get("type") == "stdio")
sys.exit(0 if ok else 1)
PY
}
others_kept() {
  python3 - "$HOME" <<'PY'
import json, os, sys, tomllib
h = sys.argv[1]
c = tomllib.load(open(os.path.join(h, ".codex/config.toml"), "rb"))
g = json.load(open(os.path.join(h, ".gemini/settings.json")))
u = json.load(open(os.path.join(h, ".cursor/mcp.json")))
ok = (c.get("model") == "o3" and c["mcp_servers"]["other"]["command"] == "other-mcp"
      and g.get("theme") == "Dracula" and g["mcpServers"]["other"]["command"] == "other-mcp"
      and g["mcpServers"]["hypr-computer"].get("env") == {"HYPR_COMPUTER_MAX_EDGE": "1024"}
      and u["mcpServers"]["other"]["command"] == "other-mcp")
sys.exit(0 if ok else 1)
PY
}
no_python_left_in_clients() {
  ! grep -rqs -e server.py -e '"uv"' "$HOME/.codex/config.toml" "$HOME/.gemini/settings.json" \
    "$HOME/.cursor/mcp.json" "$HOME/.config/opencode/opencode.json" "$HC_FAKE_STATE/claude"
}
# Whether the installed files $2... are byte for byte the staged release $1's.
same_as() { local stage=$1 f; shift; for f in "$@"; do cmp -s "$LIB/$f" "$stage/$f" || return 1; done; }
settings_kept() { [ "$(cat "$HOME/.config/hypr-computer/config.toml")" = "$(printf '[screen]\nwidth = 1440')" ]; }
daemon_running() { pgrep -f "$HOME/.local/lib/hypr-computer/" >/dev/null 2>&1; }

# The checks every successful cutover passes.
cut_over_checks() {
  check "the update succeeds" '[ "$rc" = 0 ] || { cat "$W/out"; false; }'
  check "the command is the Rust CLI" '[ "$(readlink -f "$HOME/.local/bin/hypr-computer")" = "$LIB/hypr-computer" ]'
  check "the Rust self-check passes" 'hypr-computer check >"$W/check.out" 2>&1 || { cat "$W/check.out"; false; }'
  check "the binaries are v1.0.0's" 'same_as "$W/stage-v1.0.0" "${BINARIES[@]}" install.sh'
  check "the socket is enabled" '[ -e "$HC_FAKE_STATE/systemd/enabled/hypr-computer.socket" ]'
  for c in claude codex opencode gemini cursor; do
    check "$c starts the shim" "points_at_shim $c"
  done
  check "no client still starts the Python server" no_python_left_in_clients
  check "other servers, settings and the entry's env are kept" others_kept
  check "the profiles are kept, byte for byte" '[ "$(snap_dir "$DIR/profiles")" = "$profiles" ]'
  check "the user settings are kept" settings_kept
  check "the Python install is gone; only the profiles stay" '[ "$(ls -A "$DIR")" = profiles ]'
  check "nothing is left beside it" '! ls -d "$DIR".prev "$DIR".new "$DIR".failed 2>/dev/null'
  check "no uv and no Python ran" '[ ! -s "$HC_FAKE_STATE/forbidden.log" ] || { cat "$HC_FAKE_STATE/forbidden.log"; false; }'
}

# The checks every rollback to v0.8 passes.
rolled_back_checks() {
  rm -f "$HC_FAKE_STATE/uv-forbidden"  # v0.8's command runs uv
  check "the update fails" '[ "$rc" != 0 ]'
  check "it says the previous version was restored" 'grep -qi restored "$W/out" || { cat "$W/out"; false; }'
  check "v0.8.0 works again" '[ "$(hypr-computer version 2>/dev/null)" = 0.8.0 ]'
  check "everything is as it was" 'diff <(echo "$before") <(snap_all) >"$W/diff" || { head -40 "$W/diff"; false; }'
  check "no daemon of the failed version runs" '! daemon_running'
  check "no runtime files are left" '[ ! -e "$XDG_RUNTIME_DIR/hypr-computer" ]'
}

echo "## cutover: v0.8.0 (git) updates to v1.0.0"
world; publish v1.0.0 latest; install_v08
profiles=$(snap_dir "$DIR/profiles"); no_uv
rc=0; as_user hypr-computer update --no-system || rc=$?
cut_over_checks

echo "## v1.0.0 updates to v1.0.1"
publish v1.0.1 tweak latest
clients=$(snap_dir "$HOME/.codex"; snap_dir "$HOME/.gemini"; snap_dir "$HOME/.cursor"; snap_dir "$HOME/.config/opencode"; snap_dir "$HC_FAKE_STATE/claude")
rc=0; as_user hypr-computer update --no-system || rc=$?
check "the update succeeds" '[ "$rc" = 0 ] || { cat "$W/out"; false; }'
check "the binaries are v1.0.1's" 'same_as "$W/stage-v1.0.1" "${BINARIES[@]}" install.sh'
check "no client changed" '[ "$(snap_dir "$HOME/.codex"; snap_dir "$HOME/.gemini"; snap_dir "$HOME/.cursor"; snap_dir "$HOME/.config/opencode"; snap_dir "$HC_FAKE_STATE/claude")" = "$clients" ]'
check "the profiles are kept" '[ "$(snap_dir "$DIR/profiles")" = "$profiles" ]'
check "the self-check passes" 'hypr-computer check >/dev/null 2>&1'

echo "## update again"
ino=$(stat -c %i "$LIB/hypr-computer-daemon" 2>/dev/null || echo none)
rc=0; as_user hypr-computer update --no-system || rc=$?
check "says already up to date" '[ "$rc" = 0 ] && grep -q "already up to date" "$W/out"'
check "replaces nothing" '[ "$(stat -c %i "$LIB/hypr-computer-daemon" 2>/dev/null)" = "$ino" ]'

echo "## a broken v1.0.2 rolls back to v1.0.1"
publish v1.0.2 broken latest
before=$(snap_all)
rc=0; as_user hypr-computer update --no-system || rc=$?
check "the update fails" '[ "$rc" != 0 ]'
check "it says the previous version was restored" 'grep -qi restored "$W/out" || { cat "$W/out"; false; }'
check "everything is as it was" 'diff <(echo "$before") <(snap_all) >"$W/diff" || { head -40 "$W/diff"; false; }'
check "the socket is still enabled" '[ -e "$HC_FAKE_STATE/systemd/enabled/hypr-computer.socket" ]'
check "the self-check passes" 'hypr-computer check >/dev/null 2>&1'

echo "## cutover: a broken v1.0.0 rolls back to v0.8.0 (git)"
world; publish v1.0.0 broken latest; install_v08
head_before=$(git -C "$DIR" rev-parse HEAD); before=$(snap_all); no_uv
rc=0; as_user hypr-computer update --no-system || rc=$?
rolled_back_checks
# Tracked files only: profiles/ is untracked in v0.8.0, and snap_all above already checks every file.
check "the checkout is at v0.8.0, unchanged" '[ "$(git -C "$DIR" rev-parse HEAD)" = "$head_before" ] && [ -z "$(git -C "$DIR" status --porcelain --untracked-files=no)" ]'

echo "## cutover: v0.8.0 (download fallback, no git checkout) updates to v1.0.0"
world; publish v1.0.0 latest; install_v08; as_tarball_install
profiles=$(snap_dir "$DIR/profiles"); no_uv
rc=0; as_user hypr-computer update --no-system --ref=v1.0.0 || rc=$?
cut_over_checks

echo "## cutover: a broken v1.0.0 rolls back to v0.8.0 (download fallback)"
world; publish v1.0.0 broken latest; install_v08; as_tarball_install
before=$(snap_all); no_uv
rc=0; as_user hypr-computer update --no-system --ref=v1.0.0 || rc=$?
rolled_back_checks

echo "## cutover: running the v1.0 installer on a v0.8.0 machine"
world; publish v1.0.0 latest; install_v08
profiles=$(snap_dir "$DIR/profiles"); no_uv
mkdir -p "$W/v10" && cp "$SRC/install.sh" "$W/v10/install.sh"
rc=0; as_user bash "$W/v10/install.sh" --yes --no-system --clients=none || rc=$?
cut_over_checks

[ "$fails" = 0 ] && echo "all passed" || { echo "$fails failed"; exit 1; }
