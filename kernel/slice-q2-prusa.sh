#!/usr/bin/env bash
# Slice one STL/3MF for the QIDI Q2 with PrusaSlicer 2.9.6 and the repo-owned config.
#
#   kernel/slice-q2-prusa.sh <model.stl|model.3mf> <outdir> [config.ini]
#
# Single-material fallback when QIDI Studio is not installed. Mirrors the
# JSON envelope, exit codes and fresh-output-dir discipline of kernel/slice-q2.sh so the
# two routes are interchangeable for a caller that only needs one colour.
# Default config: profiles/qidi-q2/prusa/q2-0.4-pla.ini (Q2 0.4 nozzle, generic PLA, 0.16 mm).
# Writes <outdir>/plate_1.gcode (same name as the QIDI route), summary.json, slicer.log,
# and prints one JSON summary on stdout. Output directory must be new.
#
# Exit codes (same meaning as kernel/slice-q2.sh):
#   1 validation gate failed · 2 usage · 3 missing input · 4 slicer/artifact failure
#   5 output directory already exists
#
# Gotchas verified on 2026-09-14 with PrusaSlicer-2.9.6+arch5:
#   - A custom-G-code template error exits 1 and leaves a <output>.gcode.tmp instead of the
#     G-code (verified: a bad {chamber_temperature} scalar reference). The .tmp/log checks
#     below are belt-and-braces in case a future build reports it differently.
#   - Grams are 0.00 unless filament_density is set (it is, in the ini).
#   - autoemit_temperature_commands = 0 keeps PrusaSlicer from wrapping M190/M109 around
#     PRINT_START; the gate below re-checks that on every run.
#   - No thumbnails from the CLI (needs a GL context), so Fluidd shows no preview.
#   - This route cannot emit a QIDI Box tool change; >1 filament must use kernel/slice-q2.sh.
set -euo pipefail

fail() {
  local rc="$1" code="$2" message="$3"
  jq -n --arg code "$code" --arg message "$message" '{schema:"3dp/1",command:"slice-q2-prusa",ok:false,errors:[{code:$code,message:$message}]}'
  exit "$rc"
}

if [ $# -lt 2 ]; then
  sed -n '2,12p' "$0" >&2
  exit 2
fi

PRUSA="${PRUSA_SLICER:-/usr/bin/prusa-slicer}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PROFILES="$(cd "$(dirname "$0")/../profiles/qidi-q2" && pwd)"
MODEL="$(realpath "$1")"
OUT="$(realpath -m "$2")"
CONFIG="${3:-prusa/q2-0.4-pla.ini}"
# PRUSA_ARGS="--scale 1.5 --rotate 90" appends word-split extra flags (transforms only;
# do not use it to override profile values, the config file is the record of what was sliced).
read -r -a EXTRA_ARGS <<< "${PRUSA_ARGS:-}"

case "$CONFIG" in
  /*) CONFIG_PATH="$(realpath -m -- "$CONFIG")" ;;
  *) CONFIG_PATH="$(realpath -m -- "$PROFILES/$CONFIG")" ;;
esac

command -v "$PRUSA" >/dev/null 2>&1 || [ -x "$PRUSA" ] || fail 3 missing_input "missing or not executable: $PRUSA"
for f in "$MODEL" "$CONFIG_PATH"; do
  [ -f "$f" ] || fail 3 missing_input "missing: $f"
done
SUMMARY_BIN="${GCODE_SUMMARY_BIN:-$REPO_ROOT/kernel/gcode-summary}"
[ -x "$SUMMARY_BIN" ] || fail 3 summary_unavailable "Missing Rust G-code summary helper: $SUMMARY_BIN"
# Pre-slice mesh gates. A QIDI/Orca painted 3MF carries per-triangle paint_color; this route
# has one extruder, so PrusaSlicer would slice it as a silent single-colour part. Refuse
# instead (ALLOW_PAINTED_3MF=1 to override when the paint is knowingly being discarded).
MESH_PROBE="$("$SUMMARY_BIN" --mesh "$MODEL" 2>/dev/null || echo '{}')"
painted="$(printf '%s' "$MESH_PROBE" | jq -r '.painted_triangles // 0')"
if [ "${ALLOW_PAINTED_3MF:-0}" != "1" ] && [ "$painted" != "0" ] && [ "$painted" != "null" ]; then
  fail 1 painted_input "$MODEL has $painted painted triangles; this route is single-material. Use kernel/slice-q2.sh (QIDI Studio), or set ALLOW_PAINTED_3MF=1 to discard the paint deliberately."
fi
# Build volume from profiles/qidi-q2/machine-q2-0.4.json: printable_area 270x270, height 256.
if ! printf '%s' "$MESH_PROBE" | jq -e '(.bbox_mm == null) or (.bbox_mm[0] <= 270 and .bbox_mm[1] <= 270 and .bbox_mm[2] <= 256)' >/dev/null; then
  fail 1 bed_fit "$MODEL bbox $(printf '%s' "$MESH_PROBE" | jq -c '.bbox_mm') exceeds the Q2 build volume 270x270x256"
fi

# Reserve a fresh directory atomically; old successes can never satisfy this run.
mkdir -p "$(dirname "$OUT")"
mkdir "$OUT" 2>/dev/null || fail 5 output_exists "Choose a new output directory; refusing to reuse $OUT"

GCODE="$OUT/plate_1.gcode"
echo "[slice-q2-prusa] slicing $MODEL with $(basename "$CONFIG_PATH") into $OUT" >&2
set +e
"$PRUSA" --export-gcode --load "$CONFIG_PATH" --output "$GCODE" "${EXTRA_ARGS[@]}" "$MODEL" \
  > "$OUT/slicer.log" 2>&1
process_rc=$?
set -e
[ "$process_rc" = 0 ] || fail 4 slicer_failed "PrusaSlicer exited $process_rc; see $OUT/slicer.log"
# PrusaSlicer exits 0 on a custom-G-code template error and writes only a .tmp file.
if [ -e "$GCODE.tmp" ]; then
  fail 4 gcode_template_failed "Custom G-code template failed; see $GCODE.tmp and $OUT/slicer.log"
fi
[ -s "$GCODE" ] || fail 4 missing_artifact "Missing or empty artifact: $GCODE"
grep -q "Failed to process the custom G-code template" "$OUT/slicer.log" \
  && fail 4 gcode_template_failed "Custom G-code template failed; see $OUT/slicer.log"

"$SUMMARY_BIN" "$GCODE" "$MODEL" > "$OUT/summary.json" \
  || fail 4 summary_failed "Could not parse $GCODE; see $OUT/summary.json"

# --- gates -------------------------------------------------------------------
# Mass and time must be real; a zero here means filament_density or the estimator is wrong.
jq -e '.filament_g > 0' "$OUT/summary.json" >/dev/null \
  || fail 1 zero_filament "Slicer reports 0 g used; check filament_density in $CONFIG_PATH"
jq -e '.print_time_s > 0' "$OUT/summary.json" >/dev/null \
  || fail 1 zero_time "Slicer reports no print time; inspect $GCODE"
# The Q2's PRINT_START macro owns homing, Z_TILT_ADJUST, bed mesh, nozzle clean and every
# wait. Anything heating-related emitted before it means autoemit_temperature_commands crept
# back on and the bed would heat and wait before PRINT_START ran.
jq -e '.has_print_start' "$OUT/summary.json" >/dev/null \
  || fail 1 start_macro_missing "No PRINT_START in $GCODE; the Q2 would print unhomed and unlevelled"
jq -e '.preamble_heat == []' "$OUT/summary.json" >/dev/null \
  || fail 1 preheat_before_start "$(jq -c '.preamble_heat' "$OUT/summary.json") emitted before PRINT_START; set autoemit_temperature_commands = 0 in $CONFIG_PATH"
jq -e '.has_print_end' "$OUT/summary.json" >/dev/null \
  || fail 1 end_macro_missing "No PRINT_END in $GCODE; the printer would be left hot"

jq --arg gcode "$GCODE" --arg config "$CONFIG" --arg slicer "$PRUSA" --slurpfile s "$OUT/summary.json" '
{
  schema: "3dp/1", command: "slice-q2-prusa", ok: true,
  return_code: 0, error_string: "",
  print_time_s: $s[0].print_time_s,
  filament_g: $s[0].filament_g,
  filaments: [{id: 1, used_g: $s[0].filament_g}],
  filament_changes: 0,
  layer_height: $s[0].layer_height,
  warning: $s[0].warning,
  triangles: $s[0].triangles,
  bbox_mm: $s[0].bbox_mm,
  profiles: {config: $config, slicer: $slicer, route: "prusaslicer"},
  outputs: {gcode: $gcode, summary: ($gcode | sub("plate_1\\.gcode$"; "summary.json"))}
}' -n
