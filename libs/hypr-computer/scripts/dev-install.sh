#!/usr/bin/env bash
# Developer install of the Rust version (#35), beside the Python one.
#
#   scripts/dev-install.sh             # the latest binaries built on main, for this machine (needs gh)
#   scripts/dev-install.sh --from=DIR  # the binaries in DIR: rust/target/release or a downloaded artifact
#   scripts/dev-install.sh --uninstall # stop the daemon and remove all of it
#
# It puts hypr-computer, -daemon, -shim and -screen in ~/.local/lib/hypr-computer/
# and the systemd user units hypr-computer.socket and hypr-computer.service in
# ~/.config/systemd/user/, then enables and starts the socket: the daemon starts
# on the first agent connection. Nothing goes in ~/.local/bin, no agent is
# registered, and the Python install is left alone. Run it again to update; a
# running daemon keeps the old binaries until it stops.
#
# For an agent to use it, load ~/.local/lib/hypr-computer/mcp.json by hand, e.g.
# `claude --mcp-config ~/.local/lib/hypr-computer/mcp.json`: its server,
# hypr-computer-rust, is the installed shim.
#
# The daemon takes WAYLAND_DISPLAY and HYPRLAND_INSTANCE_SIGNATURE (for live
# views) from the systemd user manager's environment, which Hyprland fills
# when it starts (unless HYPRLAND_NO_SD_VARS is set), as uwsm does. The
# notice's session bus is DBUS_SESSION_BUS_ADDRESS, or else $XDG_RUNTIME_DIR/bus.
set -euo pipefail

REPO=malik-na/hypr-computer
BINARIES=(hypr-computer hypr-computer-daemon hypr-computer-shim hypr-computer-screen)

say() { printf '==> %s\n' "$*"; }
die() { printf 'dev-install.sh: %s\n' "$*" >&2; exit 1; }
usage() { sed -n '2,/^set /s/^# \{0,1\}//p' "$0" | sed '$d'; }

[ "$(id -u)" != 0 ] || die "run it as yourself, not as root: it installs for your user only"
case "${HOME:-}" in /*) ;; *) die "HOME isn't set to an absolute path" ;; esac

LIB="$HOME/.local/lib/hypr-computer"
UNITS="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"

from= uninstall=0
while [ $# -gt 0 ]; do
  case $1 in
    --from=*) from=${1#--from=} ;;
    --from) [ $# -ge 2 ] || die "--from needs a directory"; from=$2; shift ;;
    --uninstall) uninstall=1 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "unknown argument: $1" ;;
  esac
  shift
done

# Temp files to remove if we stop half way.
cleanup=()
trap 'if [ ${#cleanup[@]} -gt 0 ]; then rm -rf "${cleanup[@]}"; fi' EXIT

# Downloads the artifact for this machine from the latest successful binaries
# run on main into a temp dir, and sets `from` to it.
download() {
  command -v gh >/dev/null || die "without --from it downloads the binaries with the GitHub CLI (gh), which isn't installed"
  local arch run
  arch=$(uname -m)
  run=$(gh run list -R "$REPO" --workflow binaries.yml --branch main --event push --status success \
    --limit 1 --json databaseId --jq '.[0].databaseId // empty') || die "can't list the binaries runs with gh"
  [ -n "$run" ] || die "no successful binaries run on main to download"
  from=$(mktemp -d)
  cleanup+=("$from")
  say "Downloading hypr-computer-linux-$arch from run $run"
  gh run download "$run" -R "$REPO" -n "hypr-computer-linux-$arch" -D "$from" \
    || die "can't download hypr-computer-linux-$arch from run $run"
}

# Writes `content` to `path` with `mode`, through a temp file in the same dir
# and a rename: a running program keeps its old file, and nothing is ever
# half written. Does nothing when the file is already so.
put() {
  local path=$1 mode=$2 content=$3 tmp
  if [ -f "$path" ] && printf '%s' "$content" | cmp -s - "$path"; then
    chmod "$mode" "$path"
    return 1
  fi
  tmp=$(mktemp "$(dirname "$path")/.$(basename "$path").XXXXXX")
  cleanup+=("$tmp")
  printf '%s' "$content" > "$tmp"
  chmod "$mode" "$tmp"
  mv -f "$tmp" "$path"
}

# Copies binary `src` to `dst` the same way.
put_binary() {
  local src=$1 dst=$2 tmp
  if [ -f "$dst" ] && cmp -s "$src" "$dst"; then
    chmod 0755 "$dst"
    return 1
  fi
  tmp=$(mktemp "$(dirname "$dst")/.$(basename "$dst").XXXXXX")
  cleanup+=("$tmp")
  cp "$src" "$tmp"
  chmod 0755 "$tmp"
  mv -f "$tmp" "$dst"
}

SOCKET_UNIT='[Unit]
Description=hypr-computer daemon socket (Rust developer install)
Documentation=https://github.com/malik-na/hypr-computer/issues/35

[Socket]
ListenStream=%t/hypr-computer/daemon.sock
SocketMode=0600
DirectoryMode=0700
# Without it, a stale daemon.sock stays after the socket stops.
RemoveOnStop=yes

[Install]
WantedBy=sockets.target
'

# Started only by the socket, on the first agent connection. It ends with the
# graphical session, so the next one starts with that session's environment.
SERVICE_UNIT='[Unit]
Description=hypr-computer daemon (Rust developer install)
Documentation=https://github.com/malik-na/hypr-computer/issues/35
PartOf=graphical-session.target

[Service]
ExecStart=%h/.local/lib/hypr-computer/hypr-computer-daemon
Restart=on-failure
'

# Its argument as a JSON string.
json_string() {
  local s=$1
  s=${s//\\/\\\\}
  s=${s//\"/\\\"}
  printf '"%s"' "$s"
}

install() {
  [ -n "$from" ] || download
  [ -d "$from" ] || die "$from is not a directory"
  local missing=() bin updated=0
  for bin in "${BINARIES[@]}"; do
    [ -f "$from/$bin" ] || missing+=("$bin")
  done
  [ ${#missing[@]} -eq 0 ] || die "$from has no ${missing[*]}: nothing was installed"

  mkdir -p "$LIB" "$UNITS"
  for bin in "${BINARIES[@]}"; do
    local had=0
    [ ! -e "$LIB/$bin" ] || had=1
    if put_binary "$from/$bin" "$LIB/$bin"; then updated=$((updated | had)); fi
  done
  say "Installed the binaries in $LIB"
  put "$LIB/mcp.json" 0644 "{
  \"mcpServers\": {
    \"hypr-computer-rust\": {
      \"type\": \"stdio\",
      \"command\": $(json_string "$LIB/hypr-computer-shim"),
      \"args\": []
    }
  }
}
" || true
  put "$UNITS/hypr-computer.socket" 0644 "$SOCKET_UNIT" || true
  put "$UNITS/hypr-computer.service" 0644 "$SERVICE_UNIT" || true

  systemctl --user daemon-reload || die "can't reach your systemd user manager (systemctl --user)"
  systemctl --user enable --now hypr-computer.socket || die "can't enable and start hypr-computer.socket"
  say "hypr-computer.socket listens; the daemon starts on the first agent connection"

  local env
  env=$(systemctl --user show-environment 2>/dev/null || true)
  if ! grep -q '^WAYLAND_DISPLAY=' <<<"$env" || ! grep -q '^HYPRLAND_INSTANCE_SIGNATURE=' <<<"$env"; then
    say "Note: your systemd user manager has no WAYLAND_DISPLAY or HYPRLAND_INSTANCE_SIGNATURE yet," \
      "so a daemon started now has no live view. Hyprland sets them when it starts (unless" \
      "HYPRLAND_NO_SD_VARS is set); otherwise run: systemctl --user import-environment WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE"
  fi
  say "For an agent: claude --mcp-config $LIB/mcp.json (server hypr-computer-rust)"
  if [ "$updated" = 1 ]; then
    say "A daemon already running keeps the old binaries until it stops:" \
      "systemctl --user stop hypr-computer.service, and the next agent connection starts the new ones"
  fi
}

# Stops the socket and the daemon, then removes the units and what install()
# put in $LIB. Safe to run with nothing installed.
uninstall() {
  if [ -e "$UNITS/hypr-computer.socket" ] || [ -e "$UNITS/hypr-computer.service" ]; then
    systemctl --user disable --now hypr-computer.socket \
      || say "Warning: can't disable and stop hypr-computer.socket" >&2
    systemctl --user stop hypr-computer.service \
      || say "Warning: can't stop hypr-computer.service" >&2
    rm -f "$UNITS/hypr-computer.socket" "$UNITS/hypr-computer.service"
    systemctl --user daemon-reload || say "Warning: can't reload your systemd user manager" >&2
    # The daemon's runtime files: its sockets, its screens', the limits.
    if [ -n "${XDG_RUNTIME_DIR:-}" ]; then rm -rf "$XDG_RUNTIME_DIR/hypr-computer"; fi
    say "Stopped and removed hypr-computer.socket and hypr-computer.service"
  fi
  if [ -d "$LIB" ]; then
    local bin
    for bin in "${BINARIES[@]}" mcp.json; do
      rm -f "$LIB/$bin"
    done
    # Temp files left by an install that was interrupted.
    find "$LIB" -maxdepth 1 -type f -name '.*.??????' -delete
    rmdir "$LIB" 2>/dev/null || die "removed the install, but $LIB holds other files; remove them yourself"
    say "Removed $LIB"
  fi
}

if [ "$uninstall" = 1 ]; then
  [ -z "$from" ] || die "--uninstall takes no --from"
  uninstall
else
  install
fi
