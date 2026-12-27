#!/usr/bin/env bash
# Slice one STL for the QIDI Q2 with the repo's captured profiles.
#
#   kernel/slice-q2.sh <model.stl|painted.3mf> <outdir> [process.json] [filament.json[;filament2.json;...]]
#
# Defaults: process-0.16-figurine.json (tree supports, 4 walls, gyroid) and
# filament-generic-pla.json. Several filaments (semicolon-separated names from
# profiles/qidi-q2) become extruders 1..N in that order, which is what a painted
# 3MF's per-triangle paint_color codes refer to. Writes <outdir>/plate_1.gcode,
# <outdir>/<name>.3mf (print job with the gcode embedded), result.json, slicer.log,
# and prints one JSON summary on stdout. Output directory must be new.
# Exit 4 means slicer/artifact failure; exit 1 means a validation gate failed.
#
# Gotchas learned on 2026-09-11 with QIDI Studio 2.07.02.60 in CLI mode:
#   - --export-3mf takes a name relative to --outputdir; an absolute path gets doubled.
#   - --export-png needs OpenGL (OSMesa) and fails headless; it is not used here.
#   - --skip-useless-pick is a bare flag; "--skip-useless-pick 1" makes "1" a model file.
set -euo pipefail

fail() {
  local rc="$1" code="$2" message="$3"
  jq -n --arg code "$code" --arg message "$message" '{schema:"3dp/1",command:"slice-q2",ok:false,errors:[{code:$code,message:$message}]}'
  exit "$rc"
}

if [ $# -lt 2 ]; then
  sed -n '2,16p' "$0" >&2
  exit 2
fi

QIDI="${QIDI_STUDIO:-$(command -v qidi-studio || true)}"
[ -n "$QIDI" ] || fail 3 environment_unavailable "Configure QIDI_STUDIO or install qidi-studio on PATH."
# Under Git Bash / MSYS the slicer is a native Windows program: bash keeps POSIX paths for its
# own tests and hands the slicer Windows spellings (cygpath -w). Elsewhere native() is identity.
if [[ "${OSTYPE:-}" == msys* || "${OSTYPE:-}" == cygwin* ]] && command -v cygpath >/dev/null 2>&1; then
  QIDI="$(cygpath -u -- "$QIDI")"
  native() { cygpath -w -- "$1"; }
else
  native() { printf '%s' "$1"; }
fi
PROFILES="$(cd "$(dirname "$0")/../profiles/qidi-q2" && pwd)"
# Several models may be given as a semicolon-separated list; with FILAMENT_IDS each file gets the
# filament at the same position, which is the slicer's per-file rule for multi-colour jobs.
MODEL_PATHS=()
IFS=';' read -r -a MODEL_LIST <<< "$1"
for mpath in "${MODEL_LIST[@]}"; do
  MODEL_PATHS+=("$(realpath "$mpath")")
done
MODEL="${MODEL_PATHS[0]}"
OUT="$(realpath -m "$2")"
PROCESS="${3:-process-0.16-figurine.json}"
FILAMENT="${4:-filament-generic-pla.json}"
# MACHINE=<file in profiles/qidi-q2> overrides the printer profile (e.g. machine-q2-0.4-switcher.json
# for multi-filament jobs through the Q2 box).
MACHINE="${MACHINE:-machine-q2-0.4.json}"
# FILAMENT_IDS="1,2,..." assigns a filament (1-based, in --load-filaments order) to each input
# file. Triangle-painted 3MF files instead carry their own per-face assignments.
# ARRANGE=0 keeps the objects where the file puts them (needed when parts must stay aligned).
FILAMENT_IDS="${FILAMENT_IDS:-}"
ARRANGE="${ARRANGE:-1}"
# ENSURE_ON_BED=0 skips --ensure-on-bed (it drops every object to z=0 individually, which
# collapses stacked multi-colour parts onto each other).
ENSURE_ON_BED="${ENSURE_ON_BED:-1}"
NAME="$(basename "${MODEL%.*}")"

profile_path() {
  case "$1" in
    /*) realpath -m -- "$1" ;;
    *) realpath -m -- "$PROFILES/$1" ;;
  esac
}
MACHINE_PATH="$(profile_path "$MACHINE")"
PROCESS_PATH="$(profile_path "$PROCESS")"
FILAMENT_PATHS=""
IFS=';' read -r -a FILAMENT_LIST <<< "$FILAMENT"
for fname in "${FILAMENT_LIST[@]}"; do
  resolved_filament="$(profile_path "$fname")"
  [ -f "$resolved_filament" ] || fail 3 missing_input "missing: $resolved_filament"
  FILAMENT_PATHS="${FILAMENT_PATHS:+$FILAMENT_PATHS;}$(native "$resolved_filament")"
done
for f in "$QIDI" "${MODEL_PATHS[@]}" "$MACHINE_PATH" "$PROCESS_PATH"; do
  [ -f "$f" ] || fail 3 missing_input "missing: $f"
done
# Reserve a fresh directory atomically; old successes can never satisfy this run.
mkdir -p "$(dirname "$OUT")"
mkdir "$OUT" 2>/dev/null || fail 5 output_exists "Choose a new output directory; refusing to reuse $OUT"
mkdir "$OUT/slicedata"

echo "[slice-q2] slicing $MODEL with $PROCESS + ${#FILAMENT_LIST[@]} filament(s) [$FILAMENT] into $OUT" >&2
set +e
EXTRA_ARGS=()
[ "${#FILAMENT_LIST[@]}" -gt 1 ] && EXTRA_ARGS+=(--has-filament-switcher)
[ -n "$FILAMENT_IDS" ] && EXTRA_ARGS+=(--load-filament-ids "$FILAMENT_IDS")
[ "$ENSURE_ON_BED" = "1" ] && EXTRA_ARGS+=(--ensure-on-bed)
NATIVE_MODELS=()
for mpath in "${MODEL_PATHS[@]}"; do NATIVE_MODELS+=("$(native "$mpath")"); done
( cd "$OUT" && "$QIDI" \
    --load-settings "$(native "$MACHINE_PATH");$(native "$PROCESS_PATH")" \
    --load-filaments "$FILAMENT_PATHS" "${EXTRA_ARGS[@]}" \
    --arrange "$ARRANGE" --slice 0 --skip-useless-pick \
    --export-slicedata slicedata --export-3mf "$NAME.3mf" \
    --outputdir "$(native "$OUT")" --debug 1 "${NATIVE_MODELS[@]}" ) > "$OUT/slicer.log" 2>&1
process_rc=$?
set -e
[ "$process_rc" = 0 ] || fail 4 slicer_failed "Slicer exited $process_rc; see $OUT/slicer.log"

if [ ! -f "$OUT/result.json" ]; then
  fail 4 missing_result "No result.json; see $OUT/slicer.log"
fi
jq -e '.return_code == 0 and (.sliced_plates | type == "array" and length > 0)' "$OUT/result.json" >/dev/null \
  || fail 4 invalid_result "Slicer report is invalid or reports failure; see $OUT/result.json"
for artifact in "$OUT/plate_1.gcode" "$OUT/$NAME.3mf"; do
  [ -s "$artifact" ] || fail 4 missing_artifact "Missing or empty artifact: $artifact"
done
# Every requested filament must actually be used; loaded slots alone prove nothing.
used_count="$(jq '[.sliced_plates[].filaments[]? | select(.total_used_g > 0) | .id] | unique | length' "$OUT/result.json")"
[ "$used_count" = "${#FILAMENT_LIST[@]}" ] || fail 1 filament_mismatch "Expected ${#FILAMENT_LIST[@]} used filaments, found $used_count; inspect $OUT/result.json"

jq --arg gcode "$OUT/plate_1.gcode" --arg threemf "$OUT/$NAME.3mf" --arg process "$PROCESS" --arg filament "$FILAMENT" '{
  schema: "3dp/1", command: "slice-q2", ok: (.return_code == 0),
  return_code, error_string,
  print_time_s: .sliced_plates[0].total_predication,
  filament_g: ([.sliced_plates[0].filaments[]?.total_used_g] | add),
  filaments: [.sliced_plates[0].filaments[]? | {id, used_g: .total_used_g}],
  filament_changes: .sliced_plates[0].filament_change_times,
  layer_height: .layer_height, warning: .sliced_plates[0].warning_message,
  triangles: .sliced_plates[0].objects[0].triangle_count,
  bbox_mm: .sliced_plates[0].objects[0].bbox,
  profiles: {process: $process, filament: $filament},
  outputs: {gcode: $gcode, threemf: $threemf}
}' "$OUT/result.json"

rc="$(jq -r '.return_code' "$OUT/result.json")"
[ "$rc" = "0" ]
