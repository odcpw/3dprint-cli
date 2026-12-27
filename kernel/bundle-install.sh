#!/usr/bin/env bash
# bundle-install.sh — register the marketplace and install 3dprint-pipeline into
# whichever of Claude Code / Codex is present on this machine.
#
#     bash kernel/bundle-install.sh --dry-run     # print the vendor commands, run nothing
#     bash kernel/bundle-install.sh               # do it
#
# Exit codes (the repo's one dictionary):
#   0 installed or already current · 1 post-install verification failed
#   2 bad arguments or bad bundle layout · 3 no vendor CLI present
#   4 a vendor CLI failed · 5 another bundle operation holds the lock · 130 interrupted

usage() {
  cat <<'EOF'
Usage: bash kernel/bundle-install.sh [OPTIONS]

Registers the marketplace at the repo root and installs the 3dprint-pipeline
plugin into every agent CLI found on PATH.

Options:
  -n, --dry-run          Print the exact vendor CLI commands and exit. Writes nothing.
  -q, --quiet            Only warnings and errors on stderr.
  -f, --force            Reinstall even when the recorded version and checksum match.
      --only AGENT       Restrict to one agent: claude | codex.
      --no-gum           Plain ANSI output even when gum is installed.
  -h, --help             This text.

Afterwards:
  bash kernel/bundle-refresh.sh      after any edit under plugin/
  bash kernel/bundle-uninstall.sh    to take it all back out
EOF
}

source "$(dirname "${BASH_SOURCE[0]}")/bundle-common.sh"
bc_parse_flags "$@"

# ------------------------------------------------------------- 1. preflight ---

bc_preflight_layout || exit $?
bc_read_version     || exit 2

skill_count=$(find "$PLUGIN_DIR/skills" -mindepth 1 -maxdepth 1 -type d \
                -exec test -f '{}/SKILL.md' ';' -print 2>/dev/null | wc -l)

bc_input_checksum >/dev/null

draw_box "$PLUGIN_NAME $BUNDLE_VERSION" \
  "marketplace : $MARKETPLACE_NAME" \
  "plugin root : $PLUGIN_DIR" \
  "contents    : $skill_count skills" \
  "inputs sha  : ${INPUT_CHECKSUM:0:16}"

bc_detect_runtimes || exit 3

[ "$HAVE_CLAUDE" -eq 1 ] && note "claude $CLAUDE_VERSION"
[ "$HAVE_CODEX"  -eq 1 ] && note "codex  $CODEX_VERSION"

agents=""
[ "$HAVE_CLAUDE" -eq 1 ] && agents="claude"
[ "$HAVE_CODEX"  -eq 1 ] && agents="${agents:+$agents,}codex"

# ---------------------------------------------- 2. idempotence short-circuit ---

if [ "$DRY_RUN" -eq 0 ] && [ "$FORCE" -eq 0 ]; then
  if [ "$(bc_state_get version)"  = "$BUNDLE_VERSION" ] &&
     [ "$(bc_state_get checksum)" = "$INPUT_CHECKSUM" ] &&
     [ "$(bc_state_get agents)"   = "$agents" ] &&
     [ "$(bc_state_get repo)"     = "$REPO_ROOT" ]; then
    bc_verify_installed || { err "Check the reported files, then re-run with --force."; exit 1; }
    ok "already installed at $BUNDLE_VERSION, inputs unchanged — nothing to do"
    note "re-run with --force to reinstall anyway"
    exit 0
  fi
fi

bc_lock || exit $?

# ----------------------------------------------------- 3. the vendor commands ---

if [ "$DRY_RUN" -eq 1 ]; then
  info "would run:"
fi

if [ "$HAVE_CLAUDE" -eq 1 ]; then
  run_vendor claude plugin marketplace add "$REPO_ROOT"
  run_vendor claude plugin install "$PLUGIN_ID" --yes
fi

if [ "$HAVE_CODEX" -eq 1 ]; then
  run_vendor codex plugin marketplace add "$REPO_ROOT"
  run_vendor codex plugin add "$PLUGIN_ID"
fi

if [ "$DRY_RUN" -eq 1 ]; then
  info "dry run — nothing was installed, no state was written"
  exit 0
fi

if [ "$VENDOR_FAILURES" -gt 0 ]; then
  err "$VENDOR_FAILURES vendor command(s) failed — see the warnings above"
  exit 4
fi

# ------------------------------------------------------------ 4. verification ---

verify_rc=0

if [ "$HAVE_CLAUDE" -eq 1 ]; then
  if claude plugin list --json 2>/dev/null | grep -q "$PLUGIN_NAME"; then
    ok "claude: $PLUGIN_NAME listed"
  else
    warn "claude: $PLUGIN_NAME not in 'claude plugin list --json'"
    verify_rc=1
  fi
fi

if [ "$verify_rc" -ne 0 ] || ! bc_verify_installed; then
  err "installed, but verification did not pass. The installation state was not updated."
  exit 1
fi

bc_state_write "$BUNDLE_VERSION" "$INPUT_CHECKSUM" "$agents"

# --------------------------------------------------------------- 5. summary ---

draw_box "installed" \
  "version   : $BUNDLE_VERSION" \
  "agents    : $agents" \
  "state     : $STATE_FILE" \
  "uninstall : bash kernel/bundle-uninstall.sh" \
  "refresh   : bash kernel/bundle-refresh.sh"

exit 0
