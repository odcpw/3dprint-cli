#!/usr/bin/env bash
# bundle-uninstall.sh — take 3dprint-pipeline back out of both agents.
#
#     bash kernel/bundle-uninstall.sh --dry-run
#     bash kernel/bundle-uninstall.sh
#
# Uninstalls the plugin, removes the marketplace, clears both caches, drops the
# state file. Nothing under plugin/ is deleted — the checkout is the source.
#
# Exit codes: 0 removed · 1 something survived · 2 bad arguments
#             3 no vendor CLI · 4 a vendor CLI failed · 5 lock held · 130 interrupted

usage() {
  cat <<'EOF'
Usage: bash kernel/bundle-uninstall.sh [OPTIONS]

Options:
  -n, --dry-run   Print the exact vendor CLI commands and exit. Removes nothing.
  -q, --quiet     Only warnings and errors.
  -f, --force     Keep going past a failing vendor command and clear the caches anyway.
      --only AGENT   claude | codex
      --no-gum    Plain ANSI output.
  -h, --help      This text.
EOF
}

source "$(dirname "${BASH_SOURCE[0]}")/bundle-common.sh"
bc_parse_flags "$@"

bc_detect_runtimes || exit 3

recorded_version=$(bc_state_get version)
draw_box "uninstall $PLUGIN_NAME" \
  "recorded  : ${recorded_version:-none installed by these scripts}" \
  "plugin id : $PLUGIN_ID" \
  "caches    : $CLAUDE_CACHE" \
  "            $CODEX_CACHE"

bc_lock || exit $?

[ "$DRY_RUN" -eq 1 ] && info "would run:"

if [ "$HAVE_CLAUDE" -eq 1 ]; then
  run_vendor claude plugin uninstall "$PLUGIN_ID" --yes
  run_vendor claude plugin marketplace remove "$MARKETPLACE_NAME"
fi

if [ "$HAVE_CODEX" -eq 1 ]; then
  run_vendor codex plugin remove "$PLUGIN_ID"
  run_vendor codex plugin marketplace remove "$MARKETPLACE_NAME"
fi

# The caches are ours to clear; the vendor commands normally do it, and a failed
# or partial install can leave one behind.
for cache in "$CLAUDE_CACHE" "$CODEX_CACHE"; do
  [ "$ONLY_AGENT" = "codex"  ] && [ "$cache" = "$CLAUDE_CACHE" ] && continue
  [ "$ONLY_AGENT" = "claude" ] && [ "$cache" = "$CODEX_CACHE"  ] && continue
  if [ -e "$cache" ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
      printf '%s\n' "rm -rf $(bc_quote_cmd "$cache")"
    else
      info "rm -rf $cache"
      rm -rf "$cache"
    fi
  fi
done

if [ "$DRY_RUN" -eq 1 ]; then
  printf '%s\n' "rm -f $(bc_quote_cmd "$STATE_FILE")"
  info "dry run — nothing was removed"
  exit 0
fi

if [ "$VENDOR_FAILURES" -gt 0 ] && [ "$FORCE" -eq 0 ]; then
  err "$VENDOR_FAILURES vendor command(s) failed — state file kept"
  note "re-run with --force to clear the caches and the state file anyway"
  exit 4
fi

bc_state_clear

# ------------------------------------------------------------ verification ---

left=0

if [ "$HAVE_CLAUDE" -eq 1 ]; then
  if claude plugin list --json 2>/dev/null | grep -q "$PLUGIN_NAME"; then
    warn "claude still lists $PLUGIN_NAME"
    left=$((left + 1))
  else
    ok "claude: gone"
  fi
fi

if [ "$HAVE_CODEX" -eq 1 ]; then
  if [ -e "$CODEX_CACHE" ]; then
    warn "codex cache survives at $CODEX_CACHE"
    left=$((left + 1))
  else
    ok "codex: gone"
  fi
fi

if [ "$left" -ne 0 ]; then
  err "uninstall incomplete — $left check(s) still see the bundle"
  exit 1
fi

ok "uninstalled; plugin/ in the checkout is untouched"
exit 0
