# Artwork and model preparation

Preserve the selected source image or editable master, requested size, silhouette,
recognizable details and any protected functional interfaces. Mark hidden or
reconstructed surfaces as uncertain rather than presenting them as source facts.
Choose generated, sculpted or hybrid geometry according to the user's objective.
When combining generated parts, masks or separate component models, preserve each
source and its units, origin and transform. Register internal landmarks and protected
openings as well as the outer silhouette; a matching outline can still place an
important detail incorrectly. Treat generated hidden surfaces as proposals. For a
decorative shell around a functional part, keep the measured parametric interface
authoritative and verify the assembled relationship separately.

## FModeller for a standalone mesh

1. Use `3dp capabilities --compact --available` and `3dp help model prepare`.
   Import a GLB with `3dp model import --source SOURCE.glb --height-mm N --document DOC`.
   For STL, use `--stl-unit-mm 1` only when its units are millimetres.
2. Use `3dp model observe --document DOC --output VIEWS` and `3dp model check --document DOC`.
   Review the actual images and named selections. For a pick, take the original
   view's `pick_template` and replace the centre pixel with the intended point.
   For templates,
   filter `3dp help model` with `jq '.model_contract | {requests, selection_requests}'`.
3. Use `3dp model prepare --document DOC --height-mm N --plan-only`. Add
   `--base-mm H` only for an additional base included in the overall height.
   It will not resize a built-in pedestal. Inspect `base_review`. Existing
   protected names carry over. `--fragile NAME` flags a named feature for review.
   Save `request_template` from a successful plan as a new request file. Check the
   dimensions, process, filament, wall source and proposed changes.
4. Use `3dp model prepare --document DOC --request REQUEST --output NEW_RUN`.
   Inspect the comparison views, preservation results, residuals and QIDI attempt.
   Follow `feedback.report.path` to locate overhangs. Distinguish a lower-bound
   thickness sample from a missed measurement. Treat an unmeasured automatic
   inflation as blocked even if the diagnostic slice completed.
   If slicing stops with `model_island_foundations`, use `failure.details.findings`
   to locate the affected layers. Check the support plan and orientation. A
   failed step can leave an intermediate revision. Read the head and recovery
   instructions before retrying.
5. If the tool proposes releasing a protected feature, show the affected area,
   consequence and alternatives. Wait for explicit user agreement to this exact
   change before passing the returned digest to `--confirm-protection-change`.
   Never invent a quote, allow reshaping, increase tolerances or accept unresolved
   findings on the user's behalf.

For an existing artwork job, use `3dp guide JOB` to continue its own history.
The separate Blender scene route can preserve editable materials. Inspect any
open scene before editing. For a new cloud model see [generation](cloud-generation.md).

Compare source and result from useful matched views and inspect actual geometry,
not only a shaded render. Check topology, outward surfaces, minimum features,
separate islands, protected openings, support access and the selected physical
size. Report each condition as checked, failed or unverified. A texture alone is
not a printable multi-material assignment; validate the actual regions, palette
mapping and resulting deposition separately.

Keep shape approval, geometry checks, offline slicing and physical acceptance as
distinct decisions. A passing mesh or slice does not prove visual fidelity or
that a fragile feature survives support removal.

For detailed triage, protected features, shape, colour and manufacturing assessment,
use the [model assessment guide](assessment.md).

For native model selections and preparation, read `docs/fmodeller/SELECTION.md`
and `docs/fmodeller/PREPARE.md` in the configured 3dp checkout. Resolve these paths
from `THREEDP_ROOT` even when the agent loads this skill from a plugin cache.
