#!/usr/bin/env bash
# bundle-common.sh — shared machinery for bundle-{install,refresh,uninstall}.sh
#
# Not executable on its own. Source it:
#     source "$(dirname "${BASH_SOURCE[0]}")/bundle-common.sh"
#
# Provides: flag parsing, logging (gum or ANSI), draw_box, vendor-CLI detection,
# the version pin read from the two plugin manifests, the input checksum, the
# state file, an mkdir-based lock, and run_vendor() — the single chokepoint that
# either prints a command (--dry-run) or runs it.

set -euo pipefail
shopt -s lastpipe 2>/dev/null || true
umask 022

# ---------------------------------------------------------------- identity ---

MARKETPLACE_NAME="3dprint-local"
PLUGIN_NAME="3dprint-pipeline"
PLUGIN_ID="${PLUGIN_NAME}@${MARKETPLACE_NAME}"

# Repo root = the parent of this script's directory. Resolved, so a symlinked
# kernel/ or an invocation through $PATH still lands on the real checkout.
_bc_self="${BASH_SOURCE[0]}"
while [ -L "$_bc_self" ]; do
  _bc_dir=$(cd -P "$(dirname "$_bc_self")" && pwd)
  _bc_self=$(readlink "$_bc_self")
  case "$_bc_self" in /*) ;; *) _bc_self="$_bc_dir/$_bc_self" ;; esac
done
KERNEL_DIR=$(cd -P "$(dirname "$_bc_self")" && pwd)
REPO_ROOT=$(cd -P "$KERNEL_DIR/.." && pwd)
PLUGIN_DIR="$REPO_ROOT/plugin"

CLAUDE_MANIFEST="$PLUGIN_DIR/.claude-plugin/plugin.json"
CODEX_MANIFEST="$PLUGIN_DIR/.codex-plugin/plugin.json"
CLAUDE_MARKETPLACE="$REPO_ROOT/.claude-plugin/marketplace.json"
CODEX_MARKETPLACE="$REPO_ROOT/.agents/plugins/marketplace.json"

STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/3dprint-pipeline"
STATE_FILE="$STATE_DIR/bundle.state"
LOCK_DIR="${TMPDIR:-/tmp}/3dprint-bundle.lock"

CLAUDE_CACHE="$HOME/.claude/plugins/cache/$MARKETPLACE_NAME"
CODEX_CACHE="${CODEX_HOME:-$HOME/.codex}/plugins/cache/$MARKETPLACE_NAME"

# ------------------------------------------------------------------- flags ---

DRY_RUN=0
QUIET=0
FORCE=0
NO_GUM=0
ONLY_AGENT=""          # "", "claude" or "codex"
EXTRA_ARGS=()

bc_parse_flags() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --dry-run|-n)         DRY_RUN=1 ;;
      --quiet|-q)           QUIET=1 ;;
      --force|-f)           FORCE=1 ;;
      --no-gum)             NO_GUM=1 ;;
      --only)               shift; ONLY_AGENT="${1:-}" ;;
      --only=*)             ONLY_AGENT="${1#--only=}" ;;
      --help|-h)            usage; exit 0 ;;
      --)                   shift; EXTRA_ARGS+=("$@"); break ;;
      *)                    err "unknown flag: $1"; echo; usage; exit 2 ;;
    esac
    shift
  done
  case "$ONLY_AGENT" in
    ""|claude|codex) ;;
    *) err "--only takes 'claude' or 'codex', not '$ONLY_AGENT'"; exit 2 ;;
  esac
}

# ----------------------------------------------------------------- output ---

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  C_RESET=$'\033[0m'; C_DIM=$'\033[2m'; C_BOLD=$'\033[1m'
  C_RED=$'\033[31m'; C_GREEN=$'\033[32m'; C_YELLOW=$'\033[33m'; C_BLUE=$'\033[34m'
else
  C_RESET=""; C_DIM=""; C_BOLD=""; C_RED=""; C_GREEN=""; C_YELLOW=""; C_BLUE=""
fi

have() { command -v "$1" >/dev/null 2>&1; }
use_gum() { [ "$NO_GUM" -eq 0 ] && [ -t 1 ] && have gum; }

info() { [ "$QUIET" -eq 1 ] && return 0; printf '%s\n' "${C_BLUE}==>${C_RESET} $*" >&2; }
ok()   { [ "$QUIET" -eq 1 ] && return 0; printf '%s\n' "${C_GREEN}ok ${C_RESET} $*" >&2; }
warn() { printf '%s\n' "${C_YELLOW}warn${C_RESET} $*" >&2; }
err()  { printf '%s\n' "${C_RED}err ${C_RESET} $*" >&2; }
note() { [ "$QUIET" -eq 1 ] && return 0; printf '%s\n' "${C_DIM}    $*${C_RESET}" >&2; }

# draw_box TITLE LINE...  — banner on stderr; width from the longest plain line.
draw_box() {
  [ "$QUIET" -eq 1 ] && return 0
  local title="$1"; shift
  local -a lines=("$@")
  local w=${#title} l
  for l in "${lines[@]}"; do [ ${#l} -gt "$w" ] && w=${#l}; done
  w=$((w + 2))
  if use_gum; then
    { printf '%s\n' "$title"; [ ${#lines[@]} -gt 0 ] && printf '%s\n' "${lines[@]}"; } \
      | gum style --border rounded --padding "0 1" --border-foreground 4 >&2
    return 0
  fi
  local bar; bar=$(printf '─%.0s' $(seq 1 "$w"))
  printf '%s\n' "${C_BLUE}┌${bar}┐${C_RESET}" >&2
  printf '%s\n' "${C_BLUE}│${C_RESET} ${C_BOLD}$(printf '%-*s' $((w - 2)) "$title")${C_RESET} ${C_BLUE}│${C_RESET}" >&2
  for l in "${lines[@]}"; do
    printf '%s\n' "${C_BLUE}│${C_RESET} $(printf '%-*s' $((w - 2)) "$l") ${C_BLUE}│${C_RESET}" >&2
  done
  printf '%s\n' "${C_BLUE}└${bar}┘${C_RESET}" >&2
}

# --------------------------------------------------------- vendor commands ---

# Shell-quote a command so the printed line can be pasted back into a shell.
bc_quote_cmd() {
  local out="" a
  for a in "$@"; do
    case "$a" in
      *[!A-Za-z0-9_@%+=:,./-]*) out+=" '${a//\'/\'\\\'\'}'" ;;
      *)                        out+=" $a" ;;
    esac
  done
  printf '%s' "${out# }"
}

VENDOR_FAILURES=0

# run_vendor CMD ARG...  — the only place a vendor CLI is invoked.
# --dry-run: print the exact command line on stdout, run nothing.
# otherwise: run it, tolerate failure, count it, keep going.
run_vendor() {
  local line; line=$(bc_quote_cmd "$@")
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '%s\n' "$line"
    return 0
  fi
  info "$line"
  local rc=0
  "$@" || rc=$?
  if [ "$rc" -eq 0 ]; then
    return 0
  fi
  warn "exit $rc: $line"
  VENDOR_FAILURES=$((VENDOR_FAILURES + 1))
  return 0
}

# ------------------------------------------------------- runtime detection ---

HAVE_CLAUDE=0; CLAUDE_VERSION=""
HAVE_CODEX=0;  CODEX_VERSION=""

bc_detect_runtimes() {
  local t=""
  have timeout && t="timeout 10"
  if [ "$ONLY_AGENT" != "codex" ] && have claude; then
    HAVE_CLAUDE=1
    CLAUDE_VERSION=$($t claude --version 2>/dev/null | head -n1 || true)
    [ -n "$CLAUDE_VERSION" ] || CLAUDE_VERSION="(version unknown)"
  fi
  if [ "$ONLY_AGENT" != "claude" ] && have codex; then
    HAVE_CODEX=1
    CODEX_VERSION=$($t codex --version 2>/dev/null | head -n1 || true)
    [ -n "$CODEX_VERSION" ] || CODEX_VERSION="(version unknown)"
  fi
  if [ "$HAVE_CLAUDE" -eq 0 ] && [ "$HAVE_CODEX" -eq 0 ]; then
    if [ -n "$ONLY_AGENT" ]; then
      err "--only=$ONLY_AGENT but '$ONLY_AGENT' is not on PATH"
    else
      err "neither 'claude' nor 'codex' is on PATH — nothing to install into"
    fi
    return 3
  fi
  return 0
}

# ---------------------------------------------------------- the version pin ---

BUNDLE_VERSION=""

# Read version from BOTH manifests; they must agree (Codex keys its cache by it).
bc_read_version() {
  local cv xv
  cv=$(bc_json_get "$CLAUDE_MANIFEST" version) || return 1
  xv=$(bc_json_get "$CODEX_MANIFEST" version) || return 1
  if [ -z "$cv" ] || [ -z "$xv" ]; then
    err "no 'version' key in one of the plugin manifests"
    return 1
  fi
  if [ "$cv" != "$xv" ]; then
    err "version mismatch: .claude-plugin/plugin.json=$cv .codex-plugin/plugin.json=$xv"
    note "bump both together — Codex keys its plugin cache by version"
    return 1
  fi
  BUNDLE_VERSION="$cv"
  return 0
}

# The interpreter the helpers below run. On Windows (Git Bash) `python3` on PATH is usually the
# Microsoft Store alias, which prints "Python was not found" and exits 9009; find one that answers.
BC_PYTHON=""
bc_python() {
  [ -n "$BC_PYTHON" ] && { printf '%s' "$BC_PYTHON"; return 0; }
  local c
  for c in python3 python "$HOME/.local/bin/python3" "$HOME/.local/bin/python3.exe" py; do
    if "$c" -c 'import sys' >/dev/null 2>&1; then BC_PYTHON="$c"; printf '%s' "$c"; return 0; fi
  done
  err "no working python3 on PATH (on Windows: uv python install 3.12 --default)"
  return 3
}

bc_json_get() {  # FILE KEY -> value on stdout
  "$(bc_python)" - "$1" "$2" <<'PY'
import json, sys
try:
    with open(sys.argv[1]) as fh:
        print(json.load(fh).get(sys.argv[2], ""))
except Exception as exc:                       # noqa: BLE001 - surfaced by caller
    print(f"{sys.argv[1]}: {exc}", file=sys.stderr)
    raise SystemExit(1)
PY
}

# ----------------------------------------------------- checksum of inputs ---

bc_sha256() {  # stdin -> hex digest
  if have sha256sum; then sha256sum | cut -d' ' -f1
  elif have shasum;   then shasum -a 256 | cut -d' ' -f1
  else "$(bc_python)" -c 'import hashlib,sys;print(hashlib.sha256(sys.stdin.buffer.read()).hexdigest())'
  fi
}

# Digest over everything the agents will actually read: the four manifests and
# every file under plugin/skills/, by path and content, in a stable order.
INPUT_CHECKSUM=""
bc_input_checksum() {
  INPUT_CHECKSUM=$(
    {
      for f in "$CLAUDE_MANIFEST" "$CODEX_MANIFEST" "$CLAUDE_MARKETPLACE" \
               "$CODEX_MARKETPLACE"; do
        printf '%s\0' "${f#$REPO_ROOT/}"
        cat "$f"
        printf '\0'
      done
      if [ -d "$PLUGIN_DIR/skills" ]; then
        find "$PLUGIN_DIR/skills" -type f ! -path '*/__pycache__/*' ! -name '*.pyc' -print0 \
          | LC_ALL=C sort -z \
          | while IFS= read -r -d '' f; do
              printf '%s\0' "${f#$REPO_ROOT/}"
              # A file that vanished between find and here must not abort the walk.
              cat "$f" 2>/dev/null || true
              printf '\0'
            done
      fi
    } | bc_sha256
  )
  printf '%s' "$INPUT_CHECKSUM"
}

# Check the exact version that the agent sees. Run only the checkout's checker,
# never an executable from a cache. The shared rule set must come from that copy.
bc_verify_skills() {
  local agent="$1" tree="$2" file relative report
  if [ ! -d "$tree" ]; then
    err "$agent: expected skill directory missing at $tree"
    return 1
  fi
  bc_check_plugin_files "${tree%/skills}" || return 1
  if [ "$tree" != "$PLUGIN_DIR/skills" ]; then
    while IFS= read -r -d '' file; do
      relative=${file#"$PLUGIN_DIR/skills/"}
      if ! cmp -s "$file" "$tree/$relative"; then
        err "$agent: missing or stale installed file $relative in $tree"
        return 1
      fi
    done < <(find "$PLUGIN_DIR/skills" -type f ! -path '*/__pycache__/*' ! -name '*.pyc' -print0)
  fi
  if ! report=$(THREEDP_ROOT="$REPO_ROOT" THREEDP_SHARED="$tree/_shared" \
                "$REPO_ROOT/3dp" skill check --all --strict --json); then
    err "$agent: strict validation of $tree failed"
    printf '%s\n' "$report" >&2
    return 1
  fi
  ok "$agent: checked $tree"
}

bc_verify_installed() {
  local tree
  if [ "$HAVE_CLAUDE" -eq 1 ]; then
    tree="$CLAUDE_CACHE/$PLUGIN_NAME/$BUNDLE_VERSION/skills"
    # Some local marketplace installations reference the source directly.
    if [ ! -d "${tree%/skills}" ]; then tree="$PLUGIN_DIR/skills"; fi
    bc_verify_skills claude "$tree" || return 1
  fi
  if [ "$HAVE_CODEX" -eq 1 ]; then
    bc_verify_skills codex "$CODEX_CACHE/$PLUGIN_NAME/$BUNDLE_VERSION/skills" || return 1
  fi
}

# ------------------------------------------------------------- state file ---

bc_state_get() {  # KEY -> value, empty if absent
  [ -f "$STATE_FILE" ] || return 0
  sed -n "s/^$1=//p" "$STATE_FILE" | tail -n1
}

bc_state_write() {  # VERSION CHECKSUM AGENTS
  [ "$DRY_RUN" -eq 1 ] && return 0
  mkdir -p "$STATE_DIR"
  local tmp="$STATE_FILE.tmp.$$"
  {
    printf 'version=%s\n' "$1"
    printf 'checksum=%s\n' "$2"
    printf 'agents=%s\n' "$3"
    printf 'repo=%s\n' "$REPO_ROOT"
    printf 'installed_utc=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  } > "$tmp"
  mv -f "$tmp" "$STATE_FILE"
}

bc_state_clear() {
  [ "$DRY_RUN" -eq 1 ] && return 0
  rm -f "$STATE_FILE"
}

# ------------------------------------------------------------------ lock ---

LOCK_HELD=0
bc_lock() {
  [ "$DRY_RUN" -eq 1 ] && return 0
  local tries=0
  while ! mkdir "$LOCK_DIR" 2>/dev/null; do
    local pid=""
    [ -f "$LOCK_DIR/pid" ] && pid=$(cat "$LOCK_DIR/pid" 2>/dev/null || true)
    if [ -n "$pid" ] && ! kill -0 "$pid" 2>/dev/null; then
      warn "clearing stale lock from pid $pid"
      rm -rf "$LOCK_DIR"
      continue
    fi
    tries=$((tries + 1))
    if [ "$tries" -ge 30 ]; then
      err "another bundle operation holds $LOCK_DIR (pid ${pid:-unknown})"
      return 5
    fi
    sleep 1
  done
  printf '%s\n' "$$" > "$LOCK_DIR/pid"
  LOCK_HELD=1
  return 0
}

TMP_WORK=""
bc_cleanup() {
  local rc=$?
  [ "$LOCK_HELD" -eq 1 ] && rm -rf "$LOCK_DIR"
  [ -n "$TMP_WORK" ] && [ -d "$TMP_WORK" ] && rm -rf "$TMP_WORK"
  return $rc
}
trap bc_cleanup EXIT
trap 'exit 130' INT

# --------------------------------------------------------------- preflight ---

# Structural checks that do not depend on which agent is present.
bc_preflight_layout() {
  local rc=0 f
  for f in "$CLAUDE_MANIFEST" "$CODEX_MANIFEST" "$CLAUDE_MARKETPLACE" "$CODEX_MARKETPLACE"; do
    if [ -L "$f" ] && [ ! -f "$f" ]; then
      err "Unavailable linked file $f. Restore access to its target and preserve the link."
      rc=2
    elif [ ! -f "$f" ]; then err "missing: $f"; rc=2; fi
  done
  [ "$rc" -eq 0 ] || return "$rc"

  for f in "$CLAUDE_MANIFEST" "$CODEX_MANIFEST" "$CLAUDE_MARKETPLACE" "$CODEX_MARKETPLACE"; do
    if ! "$(bc_python)" -c 'import json,sys;json.load(open(sys.argv[1]))' "$f" 2>/dev/null; then
      err "not valid JSON: $f"; rc=2
    fi
  done
  [ "$rc" -eq 0 ] || return "$rc"

  # Codex copies the plugin directory and drops a symlinked skills/.
  if [ -L "$PLUGIN_DIR/skills" ]; then
    err "$PLUGIN_DIR/skills is a symlink — Codex drops it; it must be a real directory"
    rc=2
  elif [ ! -d "$PLUGIN_DIR/skills" ]; then
    err "missing: $PLUGIN_DIR/skills"; rc=2
  fi

  # A vendor may load .mcp.json by convention or copy it into the cache
  # even when the manifest makes no reference to it. Never follow private links.
  bc_check_plugin_files "$PLUGIN_DIR" || rc=2
  return "$rc"
}

bc_check_plugin_files() {
  local file
  for file in "$1/.mcp.json" "$1/.mcp.json.bak"; do
    if [ -L "$file" ] || [ -e "$file" ]; then
      err "Legacy private configuration at $file. Preserve the file or link outside the plugin directory before installing or refreshing."
      return 1
    fi
  done
  return 0
}
