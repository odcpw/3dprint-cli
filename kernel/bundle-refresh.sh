#!/usr/bin/env bash
# bundle-refresh.sh — make the agents see an edit under plugin/.
#
# Claude can use the plugin source in place.
# Codex serves a versioned *copy*, so any edit at all needs remove + add.
#
#     bash kernel/bundle-refresh.sh --dry-run
#     bash kernel/bundle-refresh.sh
#
# Exit codes: 0 refreshed · 1 verification failed · 2 bad arguments or layout · 3 no vendor CLI
#             4 a vendor CLI failed · 5 lock held · 130 interrupted

usage() {
  cat <<'EOF'
Usage: bash kernel/bundle-refresh.sh [OPTIONS]

Re-copies the plugin into Codex's cache (remove + add) after any edit under
plugin/. Verifies installed skills against the checkout.

Options:
  -n, --dry-run   Print the exact vendor CLI commands and exit.
  -q, --quiet     Only warnings and errors.
  -f, --force     Refresh even when the recorded checksum is unchanged.
      --only AGENT   claude | codex
      --no-gum    Plain ANSI output.
  -h, --help      This text.
EOF
}

source "$(dirname "${BASH_SOURCE[0]}")/bundle-common.sh"
bc_parse_flags "$@"

bc_preflight_layout || exit $?
bc_read_version     || exit 2
bc_input_checksum >/dev/null
bc_detect_runtimes  || exit 3

agents=""
[ "$HAVE_CLAUDE" -eq 1 ] && agents="claude"
[ "$HAVE_CODEX"  -eq 1 ] && agents="${agents:+$agents,}codex"

prev_checksum=$(bc_state_get checksum)
prev_version=$(bc_state_get version)

draw_box "refresh $PLUGIN_NAME $BUNDLE_VERSION" \
  "recorded : ${prev_version:-none} ${prev_checksum:0:16}" \
  "current  : $BUNDLE_VERSION ${INPUT_CHECKSUM:0:16}"

if [ "$DRY_RUN" -eq 0 ] && [ "$FORCE" -eq 0 ] && [ -n "$prev_checksum" ] &&
   [ "$prev_checksum" = "$INPUT_CHECKSUM" ] && [ "$prev_version" = "$BUNDLE_VERSION" ] &&
   [ "$(bc_state_get agents)" = "$agents" ] && [ "$(bc_state_get repo)" = "$REPO_ROOT" ]; then
  bc_verify_installed || { err "Check the reported files, then re-run with --force."; exit 1; }
  ok "inputs unchanged since the last install — nothing to refresh"
  note "re-run with --force to re-copy anyway"
  exit 0
fi

if [ -n "$prev_version" ] && [ "$prev_version" != "$BUNDLE_VERSION" ]; then
  info "version moved $prev_version → $BUNDLE_VERSION; Codex keys its cache by version"
fi

bc_lock || exit $?

[ "$DRY_RUN" -eq 1 ] && info "would run:"

if [ "$HAVE_CODEX" -eq 1 ]; then
  run_vendor codex plugin remove "$PLUGIN_ID"
  run_vendor codex plugin add "$PLUGIN_ID"
else
  [ "$ONLY_AGENT" = "claude" ] || note "codex not on PATH — nothing to re-copy"
fi

if [ "$HAVE_CLAUDE" -eq 1 ]; then
  note "claude reads $PLUGIN_DIR in place — no reinstall needed"
fi

if [ "$DRY_RUN" -eq 1 ]; then
  info "dry run — nothing was refreshed, no state was written"
  exit 0
fi

if [ "$VENDOR_FAILURES" -gt 0 ]; then
  err "$VENDOR_FAILURES vendor command(s) failed"
  exit 4
fi

bc_verify_installed || exit 1
bc_state_write "$BUNDLE_VERSION" "$INPUT_CHECKSUM" "$agents"

ok "refreshed to $BUNDLE_VERSION (${INPUT_CHECKSUM:0:16})"
exit 0
