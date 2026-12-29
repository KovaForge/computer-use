#!/usr/bin/env bash
# hypr-computer one-command installer.
#
#   curl -fsSL malik-na.github.io/hypr-computer | bash
#
# It downloads the release's binaries for this machine (no Rust toolchain, no
# Python), puts them in ~/.local/lib/hypr-computer, enables the systemd user
# socket that starts the daemon on an agent's first connection, runs the
# self-check, links ~/.local/bin/hypr-computer, and registers the shim with
# your agents. It uses no sudo. If an update fails its self-check, or any
# install stops partway (a failed copy, Ctrl-C, the terminal closed), what was
# there before is put back as it was.
#
# Options (pass after `bash -s --`):
#   --yes            don't ask for confirmation (for agents / unattended use)
#   --dry-run        print what would happen, change nothing
#   --no-system      accepted for older installers; this one changes no system package
#   --clients=LIST   comma list of clients to register: claude,codex,opencode,gemini,antigravity,cursor
#                    default: each of those whose config folder exists; "none" to skip.
#                    A client already registered is always pointed at this install.
#   --channel=CH     release channel to install and track: stable (default), rc, or edge
#   --pre            alias for --channel=rc (newest of release candidates or stable)
#   --ref=TAG        install this release instead of a channel (cannot combine with --channel/--pre)
#   --update         update an existing install (what `hypr-computer update` runs):
#                    implies --yes and --clients=none
#   --restart        stop a running daemon after an update even if agent sessions are connected
#   --uninstall      remove the install and every agent's hypr-computer server
#                    (what `hypr-computer uninstall` runs; takes only --yes and
#                    --dry-run). Saved browser profiles, settings and logs stay.
set -euo pipefail

# Everything runs inside main(): bash reads a script lazily, and an update
# rewrites this very file, so it must be fully parsed before anything runs.
main() {
RELEASES="${HYPR_COMPUTER_RELEASES:-https://github.com/malik-na/hypr-computer/releases}"
RELEASES_API="${HYPR_COMPUTER_RELEASES_API:-https://api.github.com/repos/malik-na/hypr-computer/releases?per_page=30}"
DOCS="https://github.com/malik-na/hypr-computer/blob/main/docs/clients.md"
LIB="$HOME/.local/lib/hypr-computer"
case "${XDG_CONFIG_HOME:-}" in
  /*) CONFIG_DIR="$XDG_CONFIG_HOME/hypr-computer" ;;
  *) CONFIG_DIR="$HOME/.config/hypr-computer" ;;
esac
CHANNEL_FILE="$CONFIG_DIR/channel"
UNITS="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
BIN="$HOME/.local/bin"
# Where v0.8 (Python) lived; the saved browser profiles live in it too.
OLD="$HOME/.local/share/hypr-computer"
BINARIES=(hypr-computer hypr-computer-daemon hypr-computer-shim hypr-computer-screen)
ALL_CLIENTS=(claude codex opencode gemini antigravity cursor)
YES=0 DRY=0 CLIENTS="auto" UPDATE=0 RESTART=0 REF="" CHANNEL="" CHANNEL_EXPLICIT=0 FROM="" UNINSTALL=0 INSTALLING=()
while [ $# -gt 0 ]; do
  arg=$1
  shift
  # Options that only make sense for an install.
  case "$arg" in --clients=*|--update|--restart|--ref=*|--channel=*|--channel|--pre|--dir=*|--from=*) INSTALLING+=("$arg") ;; esac
  case "$arg" in
    --uninstall) UNINSTALL=1 ;;
    --yes|-y) YES=1 ;;
    --dry-run) DRY=1 ;;
    --no-system) ;;
    --clients=*) CLIENTS="${arg#*=}" ;;
    --update) UPDATE=1 YES=1 ;;
    --restart) RESTART=1 ;;
    --ref=*) REF="${arg#*=}" ;;
    --channel=*) set_channel "${arg#*=}" ;;
    --channel)
      if [ $# -eq 0 ]; then
        echo "--channel requires a value: stable, rc, or edge" >&2; exit 2
      fi
      set_channel "$1"
      shift
      ;;
    --pre) set_channel "rc" ;;
    # From v0.8's installer handing over: its folder, and what it replaced
    # there (the commit it had checked out, or prev-dir: it is in <dir>.prev).
    --dir=*) OLD="${arg#*=}" ;;
    --from=*) FROM="${arg#*=}" ;;
    -h|--help) sed -n '2,/^[^#]/s/^# \{0,1\}//p' "$0" 2>/dev/null || echo "see $RELEASES"; exit 0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done
if [ "$UNINSTALL" = 1 ] && [ "${#INSTALLING[@]}" -gt 0 ]; then
  echo "--uninstall takes only --yes and --dry-run, not ${INSTALLING[*]}" >&2; exit 2
fi
if [ "$CHANNEL_EXPLICIT" = 1 ] && [ -n "$REF" ]; then
  echo "cannot combine --channel/--pre with --ref" >&2; exit 2
fi
[ "$UPDATE" = 1 ] && [ "$CLIENTS" = auto ] && CLIENTS=none

case "${HOME:-}" in /*) ;; *) die "HOME isn't set to an absolute path" ;; esac
[ "$(id -u)" != 0 ] || die "run it as yourself, not as root: it installs for your user only"
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
[ "$UNINSTALL" = 0 ] || { uninstall; exit; }

# v0.8 is here: handing over to us, or still installed.
PYTHON=0
{ [ -n "$FROM" ] || [ -f "$OLD/server.py" ]; } && PYTHON=1
# v0.8 fetched the release whose installer this is: install its binaries.
if [ -n "$FROM" ] && [ -z "$REF" ]; then
  REF=$(sed -n 's/.*"version": *"\([^"]*\)".*/v\1/p' "$OLD/.claude-plugin/plugin.json" 2>/dev/null | head -1 || true)
fi

# Resolve effective channel when no explicit --ref or --channel/--pre was passed.
if [ -z "$REF" ] && [ "$CHANNEL_EXPLICIT" = 0 ]; then
  if [ "$UPDATE" = 1 ] && [ -f "$CHANNEL_FILE" ]; then
    saved_ch=$(tr -d '[:space:]' <"$CHANNEL_FILE" 2>/dev/null || true)
    case "$saved_ch" in
      stable|rc|edge) CHANNEL="$saved_ch" ;;
      "") CHANNEL="stable" ;;
      *) warn "ignoring unrecognized channel '$saved_ch' in $CHANNEL_FILE; using stable"; CHANNEL="stable" ;;
    esac
  else
    CHANNEL="stable"
  fi
fi

# From here to the end, any way out but success puts back what was there:
# finish() runs on every exit, and a signal is an exit with its status.
TXN=""
TMP=$(mktemp -d)
trap 'finish $?' EXIT
trap 'interrupted 130' INT
trap 'interrupted 143' TERM
trap 'interrupted 129' HUP

step "Checking this machine"
ARCH=$(uname -m)
case "$ARCH" in x86_64|aarch64) ;; *) handback "there are no hypr-computer binaries for $ARCH (only x86_64 and aarch64)" ;; esac
info "Linux on $ARCH"
if ver=$(hyprctl version 2>/dev/null | sed -n 's/^Hyprland \([0-9.]*\).*/\1/p' | head -1) && [ -n "$ver" ]; then
  info "Hyprland $ver"
else
  warn "Hyprland isn't reachable from here: agents still get their own screens, but you can watch them live only in Hyprland"
fi
command -v curl >/dev/null || handback "curl is needed to download the release"
command -v systemctl >/dev/null || handback "hypr-computer's daemon starts through your systemd user manager, and systemctl isn't here"

[ "$CLIENTS" = "auto" ] && CLIENTS=$(detect)
[ "$CLIENTS" = "none" ] && CLIENTS=""

ASSET="hypr-computer-linux-$ARCH.tar.gz"
if [ -n "$REF" ]; then
  TARGET_DESC="$REF"
else
  case "$CHANNEL" in
    stable) TARGET_DESC="the latest release" ;;
    rc) TARGET_DESC="the latest rc release (rc channel)" ;;
    edge) TARGET_DESC="the latest edge build (edge channel)" ;;
  esac
fi

if [ -z "$FROM" ]; then
  printf '\n\033[1m%s\033[0m\n' "hypr-computer will:"
  info "1. download $TARGET_DESC for $ARCH into $LIB"
  info "2. enable the systemd user socket hypr-computer.socket (no sudo)"
  info "3. run a self-check (it clicks nothing and types no text); if it fails, put back what was there"
  info "4. register the MCP server with: ${CLIENTS:-no clients}, and point any registered one at it"
  info "5. install the built-in agent skill into ~/.agents/skills and your agents' skill folders"
  [ "$PYTHON" = 1 ] && info "6. replace the Python version in $OLD, keeping your saved browser profiles"
  if [ "$DRY" = 1 ]; then info "[dry-run] nothing was changed"; exit 0; fi
  if [ "$YES" = 0 ]; then
    ( : </dev/tty ) 2>/dev/null || die "no terminal to confirm on; re-run with --yes"
    printf '\nContinue? [Y/n] '; read -r ans </dev/tty || ans=n
    case "${ans:-y}" in y|Y|yes) ;; *) echo "aborted"; exit 1 ;; esac
  fi
fi

if [ -n "$REF" ]; then
  URL="$RELEASES/download/$REF/$ASSET"
  DOWNLOAD_LABEL="$REF"
else
  case "$CHANNEL" in
    stable)
      URL="$RELEASES/latest/download/$ASSET"
      DOWNLOAD_LABEL="the latest release"
      ;;
    rc|edge)
      step "Checking releases for $CHANNEL channel"
      curl -fsSL -H "Accept: application/vnd.github+json" "$RELEASES_API" -o "$TMP/releases.json" \
        || handback "can't query releases from $RELEASES_API"
      CHANNEL_TAG=$(pick_channel_tag "$CHANNEL" "$TMP/releases.json")
      [ -n "$CHANNEL_TAG" ] || handback "no release found for channel $CHANNEL from $RELEASES_API"
      URL="$RELEASES/download/$CHANNEL_TAG/$ASSET"
      DOWNLOAD_LABEL="$CHANNEL_TAG ($CHANNEL channel)"
      ;;
  esac
fi

step "Downloading $DOWNLOAD_LABEL"
curl -fsSL "$URL" -o "$TMP/$ASSET" || handback "can't download $URL"
mkdir "$TMP/new"
tar xzf "$TMP/$ASSET" -C "$TMP/new" || handback "$ASSET isn't a release archive"
for f in "${BINARIES[@]}" install.sh; do
  [ -f "$TMP/new/$f" ] || handback "$ASSET has no $f; please report it at https://github.com/malik-na/hypr-computer/issues"
done
info "$(XDG_CONFIG_HOME="$TMP/no-cfg" "$TMP/new/hypr-computer" version 2>/dev/null || echo "an unknown version") for $ARCH"

if [ "$UPDATE" = 1 ] && [ "$PYTHON" = 0 ] && same_files "$TMP/new"; then
  save_channel
  info "already up to date ($("$LIB/hypr-computer" version 2>/dev/null))"
  if [ "$RESTART" = 1 ] && systemctl --user is-active --quiet hypr-computer.service >/dev/null 2>&1; then
    DAEMON_RUNNING=1
    refresh_daemon
  fi
  exit 0
fi

step "Installing in $LIB"
remember
install_files "$TMP/new"
save_channel
install_units

step "Self-check"
# In this process group, so a Ctrl-C reaches it and the install alike.
checked=0; "$LIB/hypr-computer" check | sed 's/^/    /' || checked=$?
if [ "$checked" -gt 128 ]; then exit "$checked"; fi
if [ "$checked" != 0 ]; then
  if [ "$REMEMBERED" = new ]; then
    TXN=kept
    die "self-check failed. Fix the FAIL lines above, then re-run the install."
  fi
  die "the new version failed its self-check; see the FAIL lines above."
fi

step "The hypr-computer command"
mkdir -p "$BIN"
ln -sfn "$LIB/hypr-computer" "$BIN/hypr-computer"
info "$BIN/hypr-computer (update, uninstall, check, watch, stop, resume, take, give, allow, profile, skill, log, version)"
case ":$PATH:" in *":$BIN:"*) ;; *) warn "$BIN is not on your PATH; add it to use the command" ;; esac

FAILED=() STRANDED=()
IFS=, read -r -a named <<<"$CLIENTS"
for c in "${ALL_CLIENTS[@]}"; do
  if [[ ",$CLIENTS," == *",$c,"* ]]; then
    step "Registering with $c"
    register "$c" && continue
    warn "could not register with $c; it keeps the registration it had. Add the snippet from $DOCS by hand"
  else
    repoint "$c" && continue
    warn "could not point $c at this install; it keeps the registration it had. Add the snippet from $DOCS by hand"
  fi
  FAILED+=("$c")
  had_server "$c" && STRANDED+=("$c")
done
for c in "${named[@]}"; do
  case " ${ALL_CLIENTS[*]} " in *" $c "*) ;; *) warn "unknown client '$c'; see $DOCS"; FAILED+=("$c") ;; esac
done
# The cutover deletes the Python server: a client still registered to it
# would be left pointing at nothing, so the whole cutover goes back.
if [ "$PYTHON" = 1 ] && [ "${#STRANDED[@]}" -gt 0 ]; then
  die "could not point ${STRANDED[*]} at the new version, and the Python version it uses can't be removed under it. Needs manual setup: ${STRANDED[*]} (see $DOCS)"
fi

# Claude Code plugin installs keep their own copy; bring it up to date too.
if agent claude plugin list 2>/dev/null | grep -q "hypr-computer@hypr-computer"; then
  step "Claude Code plugin"
  agent claude plugin marketplace update hypr-computer >/dev/null || warn "can't update the hypr-computer marketplace"
  agent claude plugin update hypr-computer@hypr-computer | sed 's/^/    /' || warn "can't update the Claude Code plugin"
fi

step "Agent skill"
install_skill

# The new version passed its self-check and every client points at it: from
# here on it stays, even if removing the Python version is cut short.
TXN=committed
[ "$PYTHON" = 1 ] && remove_python
refresh_daemon

step "Done"
info "hypr-computer $("$LIB/hypr-computer" version) in $LIB. Update any time with: hypr-computer update"
[ -n "$CLIENTS" ] && info "Restart ${CLIENTS//,/, } to load the hypr-computer tools."
[ "$PYTHON" = 1 ] && info "Agents open now still run the Python version: restart them to use this one."
[ "${#FAILED[@]}" -gt 0 ] && warn "Needs manual setup: ${FAILED[*]}"
info "Other clients (VS Code, Zed, Goose, Cline, Windsurf): $DOCS"
}

step() { printf '\n\033[1;34m==>\033[0m \033[1m%s\033[0m\n' "$*"; }
info() { printf '    %s\n' "$*"; }
warn() { printf '    \033[33m%s\033[0m\n' "$*"; }
die()  { printf '\033[31merror:\033[0m %s\n' "$*" >&2; exit 1; }

# Validates and records an explicit --channel/--pre selection.
set_channel() {
  local ch=$1
  case "$ch" in
    stable|rc|edge) ;;
    *) echo "unknown channel '$ch': expected stable, rc, or edge" >&2; exit 2 ;;
  esac
  if [ "$CHANNEL_EXPLICIT" = 1 ] && [ "$CHANNEL" != "$ch" ]; then
    echo "conflicting channel options: '$CHANNEL' and '$ch'" >&2; exit 2
  fi
  CHANNEL="$ch"
  CHANNEL_EXPLICIT=1
}

# Persists an explicitly selected release channel atomically.
save_channel() {
  [ "$CHANNEL_EXPLICIT" = 1 ] || return 0
  local tmp="$CONFIG_DIR/.channel.hypr-computer-new"
  mkdir -p "$CONFIG_DIR" || die "can't create $CONFIG_DIR"
  printf '%s\n' "$CHANNEL" >"$tmp" || { rm -f "$tmp"; die "can't write $CHANNEL_FILE"; }
  chmod 0644 "$tmp" && mv -f "$tmp" "$CHANNEL_FILE" || { rm -f "$tmp"; die "can't write $CHANNEL_FILE"; }
}

# Parses GitHub Releases JSON in `$2` for channel `$1` (`rc` or `edge`) using
# pure POSIX awk and prints the best non-draft tag:
# - `rc`: highest SemVer stable or `vX.Y.Z-rc.N` tag (ignoring `edge` / `edge-*`)
# - `edge`: highest numeric run in `edge-<run>-<sha>`, falling back to legacy `edge`
pick_channel_tag() {
  LC_ALL=C awk -v channel="$1" '
    function valid_num(x) {
      return (x ~ /^(0|[1-9][0-9]*)$/)
    }
    function cmp_num(a, b) {
      if (length(a) != length(b)) return (length(a) > length(b)) ? 1 : -1
      if (a == b) return 0
      return (a > b) ? 1 : -1
    }
    function parse_ver(raw, out,   t, p, bld, pre, core, c, n, pr, k, bn, bp) {
      if (raw == "") return 0
      t = raw
      if (substr(t, 1, 1) == "v") t = substr(t, 2)
      p = index(t, "+")
      if (p > 0) {
        bld = substr(t, p + 1)
        if (bld == "") return 0
        bn = split(bld, bp, ".")
        for (k = 1; k <= bn; k++) {
          if (bp[k] == "" || bp[k] !~ /^[0-9A-Za-z-]+$/) return 0
        }
        t = substr(t, 1, p - 1)
      }
      p = index(t, "-")
      if (p > 0) {
        pre = substr(t, p + 1)
        core = substr(t, 1, p - 1)
        if (pre == "") return 0
      } else {
        pre = ""
        core = t
      }
      if (split(core, c, ".") != 3) return 0
      if (!valid_num(c[1]) || !valid_num(c[2]) || !valid_num(c[3])) return 0
      if (pre != "") {
        n = split(pre, pr, ".")
        if (n != 2 || pr[1] != "rc" || !valid_num(pr[2])) return 0
      }
      out["maj"] = c[1]; out["min"] = c[2]; out["pat"] = c[3]; out["pre"] = pre
      return 1
    }
    function cmp_ver(a, b,   r, ap, bp, na, nb, lim, k, anum, bnum) {
      r = cmp_num(a["maj"], b["maj"]); if (r != 0) return r
      r = cmp_num(a["min"], b["min"]); if (r != 0) return r
      r = cmp_num(a["pat"], b["pat"]); if (r != 0) return r
      if (a["pre"] == "" && b["pre"] == "") return 0
      if (a["pre"] == "") return 1
      if (b["pre"] == "") return -1
      na = split(a["pre"], ap, ".")
      nb = split(b["pre"], bp, ".")
      lim = (na < nb) ? na : nb
      for (k = 1; k <= lim; k++) {
        anum = (ap[k] ~ /^[0-9]+$/)
        bnum = (bp[k] ~ /^[0-9]+$/)
        if (anum && bnum) {
          r = cmp_num(ap[k], bp[k]); if (r != 0) return r
        } else if (anum) {
          return -1
        } else if (bnum) {
          return 1
        } else if (ap[k] != bp[k]) {
          return (ap[k] > bp[k]) ? 1 : -1
        }
      }
      if (na != nb) return (na > nb) ? 1 : -1
      return 0
    }
    function parse_edge(raw, out,   p) {
      if (raw == "edge") {
        out["kind"] = 0
        out["run"] = "0"
        return 1
      }
      if (raw !~ /^edge-[0-9]+-[0-9a-fA-F]+$/) return 0
      if (split(raw, p, "-") != 3) return 0
      sub(/^0+/, "", p[2])
      if (p[2] == "") p[2] = "0"
      out["kind"] = 1
      out["run"] = p[2]
      return 1
    }
    function cmp_edge(a, b) {
      if (a["kind"] != b["kind"]) return (a["kind"] > b["kind"]) ? 1 : -1
      return cmp_num(a["run"], b["run"])
    }
    function consider(tag,   v) {
      if (channel == "edge") {
        if (!parse_edge(tag, v)) return
        if (!have_best || cmp_edge(v, best) > 0) {
          best["kind"] = v["kind"]; best["run"] = v["run"]
          best_tag = tag
          have_best = 1
        }
      } else if (channel == "rc") {
        if (!parse_ver(tag, v)) return
        if (!have_best || cmp_ver(v, best) > 0) {
          best["maj"] = v["maj"]; best["min"] = v["min"]; best["pat"] = v["pat"]; best["pre"] = v["pre"]
          best_tag = tag
          have_best = 1
        }
      }
    }
    function read_str(   res, ch, esc) {
      pos++
      res = ""
      esc = 0
      while (pos <= len) {
        ch = substr(buf, pos, 1)
        pos++
        if (esc) {
          if (ch == "n") res = res "\n"
          else if (ch == "r") res = res "\r"
          else if (ch == "t") res = res "\t"
          else res = res ch
          esc = 0
        } else if (ch == "\\") {
          esc = 1
        } else if (ch == "\"") {
          return res
        } else {
          res = res ch
        }
      }
      return res
    }
    { buf = buf $0 "\n" }
    END {
      len = length(buf)
      pos = 1
      depth = 0; bdepth = 0
      expect = ""; cur_key = ""; tag = ""; draft = 0
      have_best = 0; best_tag = ""
      while (pos <= len) {
        ch = substr(buf, pos, 1)
        if (ch ~ /[ \t\r\n]/) { pos++; continue }
        if (depth == 1 && bdepth == 1) {
          if (ch == "}") {
            depth = 0
            if (!draft && tag != "") consider(tag)
            pos++
          } else if (expect == "key" && ch == "\"") {
            cur_key = read_str()
            expect = "colon"
          } else if (expect == "colon" && ch == ":") {
            expect = "val"
            pos++
          } else if (expect == "val") {
            if (ch == "\"") {
              val = read_str()
              if (cur_key == "tag_name") tag = val
              expect = "comma"
            } else if (ch == "{") {
              depth++; pos++
            } else if (ch == "[") {
              bdepth++; pos++
            } else {
              tok = ""
              while (pos <= len) {
                ch = substr(buf, pos, 1)
                if (ch ~ /[],} \t\r\n]/) break
                tok = tok ch
                pos++
              }
              if (cur_key == "draft" && tok == "true") draft = 1
              expect = "comma"
            }
          } else if (expect == "comma" && ch == ",") {
            expect = "key"
            pos++
          } else {
            pos++
          }
        } else {
          if (ch == "\"") {
            read_str()
          } else if (ch == "[") {
            bdepth++; pos++
          } else if (ch == "]") {
            bdepth--; pos++
            if (depth == 1 && bdepth == 1) expect = "comma"
          } else if (ch == "{") {
            depth++; pos++
            if (depth == 1 && bdepth == 1) {
              tag = ""; draft = 0; cur_key = ""; expect = "key"
            }
          } else if (ch == "}") {
            depth--; pos++
            if (depth == 1 && bdepth == 1) expect = "comma"
          } else {
            pos++
          }
        }
      }
      if (have_best) print best_tag
    }
  ' "$2"
}

# Removes the install: the socket and service, their units, the runtime dir,
# $LIB, the command's link and every client's hypr-computer server. Keeps the
# user's data: saved browser profiles, the action log, settings.
uninstall() {
  local runtime="$XDG_RUNTIME_DIR/hypr-computer" link="$BIN/hypr-computer"
  local profiles="${XDG_DATA_HOME:-$HOME/.local/share}/hypr-computer/profiles"
  local units=() files=() plan=() left=() skill_links=() f out ours=0 enabled=0 ans lib_real p
  local skill_candidates=(
    "$HOME/.agents/skills/hypr-computer"
    "$HOME/.claude/skills/hypr-computer"
    "${CODEX_HOME:-$HOME/.codex}/skills/hypr-computer"
    "${XDG_CONFIG_HOME:-$HOME/.config}/opencode/skills/hypr-computer"
    "$HOME/.gemini/skills/hypr-computer"
    "$HOME/.gemini/config/skills/hypr-computer"
    "$HOME/.cursor/skills/hypr-computer"
  )
  lib_real=$(readlink -m "$LIB")
  for f in "$UNITS/hypr-computer.socket" "$UNITS/hypr-computer.service"; do [ -e "$f" ] && units+=("$f"); done
  systemctl --user is-enabled --quiet hypr-computer.socket 2>/dev/null && enabled=1
  # The link is ours only if it leads into $LIB; anything else there is the user's.
  if [ -L "$link" ]; then
    case "$(readlink -m "$link")" in "$lib_real"/*) ours=1 ;; esac
  fi
  for f in "${skill_candidates[@]}"; do
    if [ -L "$f" ]; then
      case "$(readlink -m "$f")" in "$lib_real"/*) skill_links+=("$f") ;; esac
    fi
  done
  for f in "$(client_file codex)" "$(client_file opencode)" "$(client_file gemini)" "$(client_file antigravity)" "$(client_file cursor)"; do
    has_entry "$f" && files+=("$f")
  done

  { [ "$enabled" = 1 ] || [ "${#units[@]}" -gt 0 ]; } && plan+=("stop and disable hypr-computer.socket and hypr-computer.service, and remove their units")
  [ -e "$runtime" ] && plan+=("$runtime")
  [ -e "$LIB" ] && plan+=("$LIB")
  [ -e "$CHANNEL_FILE" ] && plan+=("$CHANNEL_FILE")
  [ "$ours" = 1 ] && plan+=("$link")
  if [ "${#skill_links[@]}" -gt 0 ]; then
    for f in "${skill_links[@]}"; do plan+=("$f"); done
  fi
  has_agent claude && plan+=("claude's hypr-computer server, if it has one")
  for f in "${files[@]}"; do plan+=("the hypr-computer server in $f"); done

  step "Uninstalling hypr-computer"
  if [ "${#plan[@]}" = 0 ]; then
    info "hypr-computer isn't installed: nothing to remove"
    keep_note "$profiles"
    exit 0
  fi
  info "This removes:"
  for f in "${plan[@]}"; do info "  $f"; done
  info "It keeps your saved browser profiles, settings and action logs."
  if [ "$DRY" = 1 ]; then info "[dry-run] nothing was changed"; exit 0; fi
  if [ "$YES" = 0 ]; then
    ( : </dev/tty ) 2>/dev/null || die "no terminal to confirm on; re-run with --yes"
    printf '\nRemove hypr-computer? [y/N] '; read -r ans </dev/tty || ans=n
    case "$ans" in y|Y|yes) ;; *) echo "nothing was changed"; exit 1 ;; esac
  fi

  # The clients first: the file clients are edited by the CLI in $LIB.
  if has_agent claude; then
    agent claude mcp remove --scope user hypr-computer >/dev/null 2>&1 && info "claude: removed hypr-computer"
  fi
  project_note
  if [ "${#files[@]}" -gt 0 ]; then
    if [ -x "$LIB/hypr-computer" ] && out=$("$LIB/hypr-computer" register --remove codex opencode gemini antigravity cursor 2>&1); then
      [ -z "$out" ] || printf '%s\n' "$out" | sed 's/^/    /'
    else
      [ -z "${out:-}" ] || printf '%s\n' "$out" | sed 's/^/    /'
      for f in "${files[@]}"; do has_entry "$f" && left+=("the hypr-computer server in $f"); done
    fi
  fi

  if [ "$enabled" = 1 ] || [ "${#units[@]}" -gt 0 ]; then
    systemctl --user disable --now hypr-computer.socket >/dev/null 2>&1 || true
    systemctl --user stop hypr-computer.service >/dev/null 2>&1 || true
    rm -f "${units[@]}"
    systemctl --user daemon-reload >/dev/null 2>&1 || true
    systemctl --user is-enabled --quiet hypr-computer.socket 2>/dev/null && left+=("hypr-computer.socket is still enabled")
    info "stopped and removed hypr-computer.socket and hypr-computer.service"
  fi
  for f in "$runtime" "$LIB"; do
    [ -e "$f" ] || continue
    rm -rf "$f" 2>/dev/null || true
    if [ -e "$f" ]; then left+=("$f"); else info "removed $f"; fi
  done
  if [ -e "$CHANNEL_FILE" ]; then
    if rm -f "$CHANNEL_FILE" 2>/dev/null; then
      info "removed $CHANNEL_FILE"
      rmdir "$CONFIG_DIR" 2>/dev/null || true
    else
      left+=("$CHANNEL_FILE")
    fi
  fi
  if [ "$ours" = 1 ]; then rm -f "$link" && info "removed $link"; fi
  if [ "${#skill_links[@]}" -gt 0 ]; then
    for f in "${skill_links[@]}"; do
      if rm -f "$f"; then
        info "removed $f"
        p=$(dirname "$f")
        rmdir "$p" 2>/dev/null || true
        if [ "$p" = "$HOME/.agents/skills" ]; then
          rmdir "$HOME/.agents" 2>/dev/null || true
        fi
      else
        left+=("$f")
      fi
    done
  fi

  keep_note "$profiles"
  if [ "${#left[@]}" -gt 0 ]; then
    for f in "${left[@]}"; do warn "couldn't remove: $f"; done
    die "hypr-computer is partly uninstalled; remove what is named above by hand"
  fi
  step "hypr-computer is uninstalled"
}

# Says where the saved browser profiles stay: deleting logins is the user's act.
keep_note() {
  [ -d "$1" ] && info "Your saved browser profiles stay in $1; delete that folder yourself to remove them."
  return 0
}

# The config file of a client `hypr-computer register` edits.
client_file() {
  case "$1" in
    codex) echo "${CODEX_HOME:-$HOME/.codex}/config.toml" ;;
    opencode) echo "${XDG_CONFIG_HOME:-$HOME/.config}/opencode/opencode.json" ;;
    gemini) echo "$HOME/.gemini/settings.json" ;;
    antigravity) echo "$HOME/.gemini/config/mcp_config.json" ;;
    cursor) echo "$HOME/.cursor/mcp.json" ;;
  esac
}

# Whether config file `$1` seems to name a hypr-computer server.
has_entry() {
  [ -f "$1" ] && grep -qE '"hypr-computer"[[:space:]]*:|mcp_servers\.("?)hypr-computer' "$1"
}

# Fails before anything was installed: v0.8, if it handed over, gets its
# folder back as it was (finish() does it).
handback() { die "$*"; }

# A signal: ends the install with its conventional status; finish() puts
# back what was there.
interrupted() {
  trap '' INT TERM HUP
  printf '\n\033[31merror:\033[0m interrupted\n' >&2
  exit "$1"
}

# Runs on every exit after the download starts. Unless the install got to
# its end (or a fresh one is kept for the user to fix), it puts back what
# was there: what remember() kept, and v0.8's folder if it handed over.
finish() {
  local rc=$1
  trap '' INT TERM HUP
  # Every step of putting back is tried, whatever an earlier one did.
  set +e
  if [ "$rc" != 0 ] && [ "$TXN" = committed ]; then
    # Past the point of no return: the new version stays, so the Python one
    # goes all the way, keeping only the saved profiles.
    [ "$PYTHON" = 1 ] && remove_python >/dev/null
    printf '    %s\n' "hypr-computer $("$LIB/hypr-computer" version 2>/dev/null) is installed; it was stopped only after that." >&2
  elif [ "$rc" != 0 ] && [ "$TXN" = open ]; then
    roll_back
    if [ "$REMEMBERED" = new ]; then
      printf '    %s\n' "Nothing of hypr-computer was left installed." >&2
    else
      printf '    %s\n' "The previous version was restored, as it was before." >&2
    fi
  elif [ "$rc" != 0 ] && [ -n "$FROM" ] && [ "$TXN" != committed ] && [ "$TXN" != kept ]; then
    restore_python
    printf '    %s\n' "Nothing was changed: the previous version was restored." >&2
  fi
  rm -rf "$TMP"
  exit "$rc"
}

detect() {
  local found=()
  { [ -f "$HOME/.claude.json" ] || [ -d "$HOME/.claude" ]; } && found+=(claude)
  [ -d "${CODEX_HOME:-$HOME/.codex}" ] && found+=(codex)
  [ -d "${XDG_CONFIG_HOME:-$HOME/.config}/opencode" ] && found+=(opencode)
  [ -d "$HOME/.gemini" ] && found+=(gemini)
  { [ -d "$HOME/.gemini/antigravity-cli" ] || [ -f "$HOME/.gemini/config/mcp_config.json" ]; } && found+=(antigravity)
  [ -d "$HOME/.cursor" ] && found+=(cursor)
  (IFS=,; echo "${found[*]:-}")
}

# Whether the release in `$1` is, byte for byte, what is installed.
same_files() {
  local f
  for f in "${BINARIES[@]}" install.sh; do cmp -s "$1/$f" "$LIB/$f" || return 1; done
  if [ -f "$1/build-version" ]; then
    [ -f "$LIB/build-version" ] && cmp -s "$1/build-version" "$LIB/build-version" || return 1
  else
    [ ! -e "$LIB/build-version" ] || return 1
  fi
  [ -f "$LIB/skills/hypr-computer/SKILL.md" ] || return 1
}

# What install_files and install_units change, kept in $TMP/before so a
# failed self-check can put it back: the files, the dirs they made, and
# whether the socket was enabled. REMEMBERED is `new` when nothing of
# hypr-computer's was there (a fresh install stays, for the user to fix).
remember() {
  local f d c
  mkdir -p "$TMP/before"
  KEPT=() MADE=() REMEMBERED=new
  SKILL_HAD=0 SKILL_MADE_LINKS=() SKILL_MADE_DIRS=()
  BUILD_VERSION_HAD=0
  CHANNEL_HAD=0 CHANNEL_MADE_DIRS=()
  if [ -f "$LIB/skills/hypr-computer/SKILL.md" ]; then
    cp -p "$LIB/skills/hypr-computer/SKILL.md" "$TMP/before/SKILL.md"
    SKILL_HAD=1
  fi
  if [ -f "$LIB/build-version" ]; then
    cp -p "$LIB/build-version" "$TMP/before/build-version"
    BUILD_VERSION_HAD=1
  fi
  if [ "$CHANNEL_EXPLICIT" = 1 ]; then
    if [ -f "$CHANNEL_FILE" ]; then
      cp -p "$CHANNEL_FILE" "$TMP/before/channel"
      CHANNEL_HAD=1
    fi
    d="$CONFIG_DIR"
    while [ ! -e "$d" ] && [ "$d" != "$HOME" ] && [ "$d" != / ]; do
      CHANNEL_MADE_DIRS+=("$d")
      d=$(dirname "$d")
    done
  fi
  for f in "${BINARIES[@]/#/$LIB/}" "$LIB/install.sh" "$UNITS/hypr-computer.socket" "$UNITS/hypr-computer.service"; do
    KEPT+=("$f")
    if [ -e "$f" ]; then cp -p "$f" "$TMP/before/$(basename "$f")"; REMEMBERED=update; fi
  done
  for d in "$LIB" "$UNITS" "$BIN"; do
    while [ ! -e "$d" ] && [ "$d" != "$HOME" ] && [ "$d" != / ]; do
      [ -e "$(dirname "$d")" ] && MADE+=("$d")
      d=$(dirname "$d")
    done
  done
  # The command's link: a link (where to), the user's own file, or nothing.
  LINK=none
  if [ -L "$BIN/hypr-computer" ]; then LINK="link:$(readlink "$BIN/hypr-computer")"
  elif [ -e "$BIN/hypr-computer" ]; then LINK=file; cp -p "$BIN/hypr-computer" "$TMP/before/command"; fi
  # The clients, as registering them changes them.
  for c in codex opencode gemini antigravity cursor; do
    f=$(client_file "$c")
    [ -f "$f" ] && cp -p "$f" "$TMP/before/client-$c"
  done
  read_claude
  ENABLED=0; systemctl --user is-enabled --quiet hypr-computer.socket 2>/dev/null && ENABLED=1
  DAEMON_RUNNING=0; systemctl --user is-active --quiet hypr-computer.service >/dev/null 2>&1 && DAEMON_RUNNING=1
  RUNTIME=0; [ -e "$XDG_RUNTIME_DIR/hypr-computer" ] && RUNTIME=1
  [ "$PYTHON" = 1 ] && REMEMBERED=update
  TXN=open
  return 0
}

# Puts back what remember() kept, then v0.8's folder if it handed over.
roll_back() {
  local f d c
  step "Restoring the previous version"
  if [ "$ENABLED" = 0 ]; then
    systemctl --user disable --now hypr-computer.socket >/dev/null 2>&1 || true
    systemctl --user stop hypr-computer.service >/dev/null 2>&1 || true
  fi
  for f in "${KEPT[@]}"; do
    if [ -e "$TMP/before/$(basename "$f")" ]; then
      put_back "$TMP/before/$(basename "$f")" "$f"
    else rm -f "$f" || warn "can't remove $f"; fi
  done
  # A copy cut short.
  rm -f "$LIB"/.*.hypr-computer-new
  rm -f "$LIB/skills/hypr-computer/.SKILL.md.hypr-computer-new"
  if [ "${BUILD_VERSION_HAD:-0}" = 1 ]; then
    mkdir -p "$LIB"
    put_back "$TMP/before/build-version" "$LIB/build-version"
  else
    rm -f "$LIB/build-version"
  fi
  if [ "${CHANNEL_EXPLICIT:-0}" = 1 ]; then
    rm -f "$CONFIG_DIR/.channel.hypr-computer-new"
    if [ "${CHANNEL_HAD:-0}" = 1 ]; then
      mkdir -p "$CONFIG_DIR"
      put_back "$TMP/before/channel" "$CHANNEL_FILE"
    else
      rm -f "$CHANNEL_FILE" || warn "can't remove $CHANNEL_FILE"
      if [ "${#CHANNEL_MADE_DIRS[@]}" -gt 0 ]; then
        for d in "${CHANNEL_MADE_DIRS[@]}"; do
          rmdir "$d" 2>/dev/null || true
        done
      fi
    fi
  fi
  if [ "${SKILL_HAD:-0}" = 1 ]; then
    mkdir -p "$LIB/skills/hypr-computer"
    put_back "$TMP/before/SKILL.md" "$LIB/skills/hypr-computer/SKILL.md"
  else
    rm -rf "$LIB/skills"
  fi
  if [ "${#SKILL_MADE_LINKS[@]}" -gt 0 ]; then
    for f in "${SKILL_MADE_LINKS[@]}"; do
      rm -f "$f" 2>/dev/null || warn "can't remove $f"
    done
  fi
  if [ "${#SKILL_MADE_DIRS[@]}" -gt 0 ]; then
    local i
    for ((i=${#SKILL_MADE_DIRS[@]}-1; i>=0; i--)); do
      rmdir "${SKILL_MADE_DIRS[i]}" 2>/dev/null || true
    done
  fi
  # The command. The link this install made goes before the user's own file
  # comes back, so nothing is written through it.
  case "$LINK" in
    link:*) ln -sfn "${LINK#link:}" "$BIN/hypr-computer" || warn "can't put back the link $BIN/hypr-computer" ;;
    *) if [ -L "$BIN/hypr-computer" ]; then rm -f "$BIN/hypr-computer" || warn "can't remove $BIN/hypr-computer"; fi
       [ "$LINK" = file ] && put_back "$TMP/before/command" "$BIN/hypr-computer" ;;
  esac
  for d in "${MADE[@]}"; do rm -rf "$d" || warn "can't remove $d"; done
  restore_claude
  # A client file that is a link is put back where it leads, as register wrote it.
  for c in codex opencode gemini antigravity cursor; do
    f=$(client_file "$c")
    if [ -f "$TMP/before/client-$c" ]; then
      put_back "$TMP/before/client-$c" "$(readlink -f "$f" 2>/dev/null || echo "$f")"
    elif [ -f "$f" ]; then rm -f "$f" || warn "can't remove $f"; fi
  done
  systemctl --user daemon-reload >/dev/null 2>&1
  if [ "$RUNTIME" = 0 ]; then rm -rf "$XDG_RUNTIME_DIR/hypr-computer" || warn "can't remove $XDG_RUNTIME_DIR/hypr-computer"; fi
  [ -n "$FROM" ] && restore_python
  return 0
}

# Puts the kept copy `$1` back at `$2`, unless it is already the same: a
# copy beside it, then a rename, so a file being run isn't written over and
# nothing is left half written. Says so if it can't.
put_back() {
  [ -f "$2" ] && [ ! -L "$2" ] && cmp -s "$1" "$2" && return 0
  if cp -p "$1" "$2.hypr-computer-restore" && mv -f "$2.hypr-computer-restore" "$2"; then return 0; fi
  rm -f "$2.hypr-computer-restore"
  warn "can't put back $2"
  return 0
}

# v0.8's folder as it was before its installer handed over.
restore_python() {
  if [ "$FROM" = prev-dir ]; then
    [ -d "$OLD.prev" ] || return 0
    keep_profiles "$OLD" "$OLD.prev"
    rm -rf "$OLD" && mv "$OLD.prev" "$OLD" || warn "can't put $OLD.prev back at $OLD"
  else
    git -C "$OLD" -c advice.detachedHead=false checkout --quiet --force "$FROM" || warn "can't check out $FROM in $OLD again"
  fi
}

# Saved browser profiles (#124) move with v0.8's folder, never copied.
keep_profiles() { if [ -e "$1/profiles" ] && [ ! -e "$2/profiles" ]; then mv "$1/profiles" "$2/profiles"; fi; }

# The cutover's last step: of v0.8's folder only the saved profiles stay.
remove_python() {
  local entry
  step "Removing the Python version"
  [ "$FROM" = prev-dir ] && keep_profiles "$OLD.prev" "$OLD"
  rm -rf "$OLD.prev" "$OLD.new" "$OLD.failed"
  if [ -d "$OLD" ]; then
    for entry in "$OLD"/* "$OLD"/.[!.]* "$OLD"/..?*; do
      [ -e "$entry" ] || [ -L "$entry" ] || continue
      [ "$entry" = "$OLD/profiles" ] || rm -rf "$entry"
    done
    rmdir "$OLD" 2>/dev/null || true
  fi
  if [ -d "$OLD/profiles" ]; then
    info "removed $OLD; your saved browser profiles stay in $OLD/profiles"
  else
    info "removed $OLD"
  fi
}

# Puts the release in `$1` in $LIB: each file through a temp file and a
# rename, so a running daemon keeps its old binary and nothing is half written.
install_files() {
  local from=$1 f mode tmp
  mkdir -p "$LIB"
  for f in "${BINARIES[@]}" install.sh; do
    mode=0755; [ "$f" = install.sh ] && mode=0644
    if [ -f "$LIB/$f" ] && cmp -s "$from/$f" "$LIB/$f"; then chmod "$mode" "$LIB/$f"; continue; fi
    tmp="$LIB/.$f.hypr-computer-new"
    cp "$from/$f" "$tmp" || die "can't put $f in $LIB"
    chmod "$mode" "$tmp" && mv -f "$tmp" "$LIB/$f" || die "can't put $f in $LIB"
  done
  if [ -f "$from/build-version" ]; then
    tmp="$LIB/.build-version.hypr-computer-new"
    cp "$from/build-version" "$tmp" || die "can't put build-version in $LIB"
    chmod 0644 "$tmp" && mv -f "$tmp" "$LIB/build-version" || die "can't put build-version in $LIB"
  elif [ -e "$LIB/build-version" ]; then
    rm -f "$LIB/build-version" || die "can't remove stale build-version in $LIB"
  fi
  info "${BINARIES[*]} and install.sh"
}

# Writes the built-in agent skill into $LIB/skills/hypr-computer/SKILL.md and
# links it into ~/.agents/skills and each present or registered client's skills
# folder without overwriting user-owned skills.
install_skill() {
  local src="$LIB/skills/hypr-computer"
  local tmp="$src/.SKILL.md.hypr-computer-new"
  local codex_dir="${CODEX_HOME:-$HOME/.codex}"
  local opencode_dir="${XDG_CONFIG_HOME:-$HOME/.config}/opencode"
  mkdir -p "$src"
  if ! "$LIB/hypr-computer" skill print >"$tmp" 2>/dev/null; then
    rm -f "$tmp"
    warn "could not write agent skill in $src"
    return 0
  fi
  if ! chmod 0644 "$tmp" || ! mv -f "$tmp" "$src/SKILL.md"; then
    rm -f "$tmp"
    warn "could not write agent skill in $src"
    return 0
  fi
  info "$src/SKILL.md"
  link_skill "$HOME/.agents/skills/hypr-computer"
  if [ -d "$HOME/.claude" ] || [[ ",$CLIENTS," == *",claude,"* ]]; then
    link_skill "$HOME/.claude/skills/hypr-computer"
  fi
  if [ -d "$codex_dir" ] || [[ ",$CLIENTS," == *",codex,"* ]]; then
    link_skill "$codex_dir/skills/hypr-computer"
  fi
  if [ -d "$opencode_dir" ] || [[ ",$CLIENTS," == *",opencode,"* ]]; then
    link_skill "$opencode_dir/skills/hypr-computer"
  fi
  if [ -d "$HOME/.gemini" ] || [[ ",$CLIENTS," == *",gemini,"* ]]; then
    link_skill "$HOME/.gemini/skills/hypr-computer"
  fi
  if [ -d "$HOME/.gemini/antigravity-cli" ] || [ -d "$HOME/.gemini/config" ] || [ -f "$HOME/.gemini/config/mcp_config.json" ] || [[ ",$CLIENTS," == *",antigravity,"* ]]; then
    link_skill "$HOME/.gemini/config/skills/hypr-computer"
  fi
  if [ -d "$HOME/.cursor" ] || [[ ",$CLIENTS," == *",cursor,"* ]]; then
    link_skill "$HOME/.cursor/skills/hypr-computer"
  fi
  return 0
}

# Links $LIB/skills/hypr-computer at `$1`, recording new dirs/links for rollback
# and skipping any non-hypr-computer entry or read-only directory.
link_skill() {
  local dst=$1 src="$LIB/skills/hypr-computer"
  if [ -L "$dst" ] && [ "$(readlink "$dst")" = "$src" ]; then
    return 0
  fi
  if [ -e "$dst" ] || [ -L "$dst" ]; then
    case "$(readlink -m "$dst")" in
      "$(readlink -m "$LIB")"/*) ;;
      *) warn "$dst already exists (not hypr-computer's); left as it is"; return 0 ;;
    esac
  fi
  local missing=() cur parent i
  parent=$(dirname "$dst")
  cur=$parent
  while [ ! -e "$cur" ] && [ "$cur" != "$HOME" ] && [ "$cur" != / ]; do
    missing+=("$cur")
    cur=$(dirname "$cur")
  done
  if [ "${#missing[@]}" -gt 0 ]; then
    for ((i=${#missing[@]}-1; i>=0; i--)); do
      SKILL_MADE_DIRS+=("${missing[i]}")
    done
    if ! mkdir -p "$parent" 2>/dev/null; then
      warn "could not create $parent for agent skill"
      return 0
    fi
  fi
  if [ ! -L "$dst" ]; then
    SKILL_MADE_LINKS+=("$dst")
  fi
  if ! ln -sfn "$src" "$dst" 2>/dev/null; then
    warn "could not link agent skill at $dst"
    return 0
  fi
  info "linked $dst"
  return 0
}

SOCKET_UNIT='[Unit]
Description=hypr-computer daemon socket
Documentation=https://github.com/malik-na/hypr-computer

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
Description=hypr-computer daemon
Documentation=https://github.com/malik-na/hypr-computer
PartOf=graphical-session.target

[Service]
ExecStart=%h/.local/lib/hypr-computer/hypr-computer-daemon
Restart=on-failure
'

# Writes the units and enables the socket. The service is the socket's to start.
install_units() {
  mkdir -p "$UNITS"
  printf '%s' "$SOCKET_UNIT" > "$UNITS/hypr-computer.socket"
  printf '%s' "$SERVICE_UNIT" > "$UNITS/hypr-computer.service"
  if ! systemctl --user daemon-reload || ! systemctl --user enable --now hypr-computer.socket; then
    [ "$REMEMBERED" = new ] && TXN=kept
    die "can't enable hypr-computer.socket through your systemd user manager (systemctl --user)"
  fi
  info "hypr-computer.socket listens; the daemon starts on the first agent connection"
}

# Stops a daemon left running from the previous version so the next agent
# connection socket-activates the new one. If agent sessions are currently
# connected and --restart wasn't given, leaves them alone and says so (the
# daemon also exits on its own once those sessions end).
refresh_daemon() {
  [ "${DAEMON_RUNNING:-0}" = 1 ] || return 0
  local st="" rc=0 stop_it=0
  if [ "$RESTART" = 1 ]; then
    stop_it=1
  else
    st=$("$LIB/hypr-computer" status 2>/dev/null) || rc=$?
    if [ "$rc" = 0 ] && printf '%s\n' "$st" | grep -Fqx "No agent is working."; then
      stop_it=1
    elif [ "$rc" = 0 ] && [ -n "$st" ]; then
      warn "The previous daemon is still running with active agent sessions:"
      printf '%s\n' "$st" | sed 's/^/      /'
      warn "New agents will use the new version once those sessions end, or run: systemctl --user stop hypr-computer.service"
    else
      warn "The previous daemon is still running (could not check active sessions); run: systemctl --user stop hypr-computer.service"
    fi
  fi
  if [ "$stop_it" = 1 ]; then
    if systemctl --user stop hypr-computer.service >/dev/null 2>&1; then
      info "Stopped the previous daemon; the next agent connection starts the new version."
    else
      warn "Could not stop the previous daemon; run: systemctl --user stop hypr-computer.service"
    fi
  fi
}

# A mise "lazy" shim on PATH downloads the whole agent the moment it runs, so
# agent CLIs run only through agent(), which checks with `mise which` first.
has_agent() {
  local p; p=$(command -v "$1") || return 1
  case "$p" in
    */mise/shims/*) mise which "$1" >/dev/null 2>&1 ;;
    *) return 0 ;;
  esac
}
agent() { has_agent "$1" || return 127; "$@"; }

# Registers the shim with client `$1`. A file client's file is written
# through a temp file and a rename (`hypr-computer register`), so a failed
# write leaves it as it was.
register() {
  case "$1" in
    claude)
      has_agent claude || { warn "claude is not installed; skipped (install it, then re-run this command)"; return 0; }
      point_claude ;;
    *) "$LIB/hypr-computer" register "$1" 2>&1 | sed 's/^/    /' ;;
  esac
}

# Points client `$1`'s hypr-computer server at the shim, if it has one.
repoint() {
  case "$1" in
    claude) has_agent claude && [ "$CLAUDE_HAD" != 0 ] || return 0; point_claude ;;
    *) "$LIB/hypr-computer" register --registered "$1" 2>&1 | sed 's/^/    /' ;;
  esac
}

# Whether client `$1` had a hypr-computer server before this install.
had_server() {
  case "$1" in
    claude) [ "$CLAUDE_HAD" = 1 ] ;;
    *) [ -f "$TMP/before/client-$1" ] && has_entry "$TMP/before/client-$1" ;;
  esac
}

# claude's hypr-computer server as it was (`claude mcp get`, before any
# change): CLAUDE_HAD (0 none, 1 a command, 2 one this can't read back, such
# as an http server), its scope, command and arguments.
read_claude() {
  local out line scope
  CLAUDE_HAD=0 CLAUDE_SCOPE=user CLAUDE_CMD="" CLAUDE_ARGS=() CLAUDE_ADDED=0 CLAUDE_REMOVED=0
  has_agent claude || return 0
  project_note
  out=$(claude_cli mcp get hypr-computer 2>/dev/null) || return 0
  while IFS= read -r line; do
    line=${line#"${line%%[![:space:]]*}"}
    case "$line" in
      Scope:*) scope=${line#Scope:}; read -r scope _ <<<"$scope"; scope=${scope,,}
               case "$scope" in user|local|project) CLAUDE_SCOPE=$scope ;; esac ;;
      Command:*) CLAUDE_CMD=${line#Command:}; CLAUDE_CMD=${CLAUDE_CMD# } ;;
      Args:*) read -r -a CLAUDE_ARGS <<<"${line#Args:}" ;;
    esac
  done <<<"$out"
  if [ "$CLAUDE_SCOPE" = project ]; then
    # A project's .mcp.json is its team's: never changed.
    CLAUDE_HAD=0 CLAUDE_SCOPE=user CLAUDE_CMD="" CLAUDE_ARGS=()
  elif [ -n "$CLAUDE_CMD" ]; then CLAUDE_HAD=1
  else CLAUDE_HAD=2; fi
  return 0
}

# claude's CLI, run where no project is, so it sees the user's own scopes
# (user, local) and never a project's .mcp.json, which would hide them.
claude_cli() { (cd "$TMP" && agent claude "$@"); }

# Says that the project's .mcp.json here, if it has a hypr-computer server,
# is left as it is (claude's project scope is the team's, maybe in git).
project_note() {
  local dir=$PWD
  while :; do
    if [ -f "$dir/.mcp.json" ] && grep -q '"hypr-computer"[[:space:]]*:' "$dir/.mcp.json"; then
      warn "$dir/.mcp.json (claude's project scope) has its own hypr-computer server; it was left as it is. Change it there by hand if it should use this install."
      return 0
    fi
    [ "$dir" = / ] && return 0
    dir=$(dirname "$dir")
  done
}

# claude's CLI changes a server only by removing and adding it again. If the
# add fails, the server it had is added back as it was. A server it couldn't
# add back the same is never removed.
point_claude() {
  local shim="$LIB/hypr-computer-shim"
  if [ "$CLAUDE_HAD" = 2 ]; then
    warn "claude's hypr-computer server isn't a command this can read back (an http or sse server?), so it was left as it is"
    return 1
  fi
  if [ "$CLAUDE_HAD" = 1 ] && [ "$CLAUDE_SCOPE" = user ] && [ "$CLAUDE_CMD" = "$shim" ] && [ "${#CLAUDE_ARGS[@]}" = 0 ]; then
    info "claude: already registered"; return 0
  fi
  if [ "$CLAUDE_HAD" = 1 ]; then
    claude_cli mcp remove --scope "$CLAUDE_SCOPE" hypr-computer >/dev/null 2>&1 || {
      warn "can't remove claude's hypr-computer server to point it at this install"; return 1; }
    CLAUDE_REMOVED=1
  fi
  if claude_cli mcp add --scope user hypr-computer -- "$shim" 2>&1 | sed 's/^/    /'; then
    CLAUDE_ADDED=1; return 0
  fi
  restore_claude
  return 1
}

# Undoes what point_claude() did, and only that: removes the server it
# added, and adds back the one it removed, as read_claude() found it.
restore_claude() {
  if [ "$CLAUDE_ADDED" = 1 ]; then
    if claude_cli mcp remove --scope user hypr-computer >/dev/null 2>&1; then CLAUDE_ADDED=0
    else warn "can't remove the hypr-computer server this install gave claude"; fi
  fi
  if [ "$CLAUDE_REMOVED" = 1 ]; then
    if claude_cli mcp add --scope "$CLAUDE_SCOPE" hypr-computer -- "$CLAUDE_CMD" "${CLAUDE_ARGS[@]}" >/dev/null 2>&1; then CLAUDE_REMOVED=0
    else warn "can't put back claude's hypr-computer server ($CLAUDE_CMD ${CLAUDE_ARGS[*]})"; fi
  fi
  return 0
}

main "$@"
exit
