# Prepare a model

Use `3dp help model` and the current capability inventory before constructing a request.
Import with explicit units or a declared target height, retain the original source, and
inspect multiple views and actual geometry. Name and protect the features that matter to
the user on the current revision. A saved review view, mesh check, offline slice and
physical acceptance answer different questions.

## From an imported model to a reviewed slice

Start with `3dp capabilities --compact --available`. Check the machine profile,
QIDI Studio and the FModeller worker. The launcher builds the companion beside
the CLI. Temporary work uses a private directory per operation. Set
`FMODELLER_WORKER_SCRATCH` to an existing writable directory for a different
disk or `FMODELLER_WORKER_BIN` for a separately installed worker. A plan is
available even when the worker is missing. It reports availability separately.

This example assumes a new document and unused output paths. For an STL with
millimetre coordinates, replace the import with
`3dp model import --source sculpture.stl --stl-unit-mm 1 --document figure`.

```sh
./3dp model import --source sculpture.glb --height-mm 80 --document figure
./3dp model observe --document figure --output views-01
./3dp model check --document figure
```

Review the front, oblique and underside images. Look for an existing base.
Inspect the check findings. Name important features on this revision using
[selection](SELECTION.md). After reviewing the model, preview the exact settings.

```sh
./3dp model prepare --document figure --height-mm 80 --base-mm 2 --plan-only > plan.json
jq -e 'select(.ok) | .request_template' plan.json > prepare.json
```

The example targets **80 mm overall**, including the attached base. Omitting
`--base-mm` leaves the underside alone. The shortcut includes all existing
protected features. Repeat `--protect NAME` to require particular protected
names or `--fragile NAME` to flag named details for support review. A flag cannot
locate a feature by itself. The default minimum wall comes from the inner and
outer process line widths. Use `--wall-mm` for a design minimum in millimetres.

Check `validation`, `boundary_warnings`, `plan.steps` and `slice_settings`. Keep the
request's exact parent. Changing a selection, feature or revision requires a fresh
plan. Review any edited request with `--request prepare.json --plan-only`.
When the plan matches the design, run it once into a new directory.

```sh
./3dp model prepare --document figure --request prepare.json --output run-01
```

You can also supply the height and base options directly with `--output`. A run
preserves its actual request, plan, step results, views and offline slice evidence.
Review `measurements.final_dimensions_mm`, `views.before`, `views.after`, feature
preservation, `residuals` and `ready` in `result.json`. A completed run can still
have blocking findings. Review the exact attempt using `3dp assess slice` with
`slice.attempt_directory`. This workflow never sends a job to a printer.

## Reading the measurements

In `thickness.whole_model_before`, a ray reaching its probe limit supplies
a lower bound. When `measured_faces` is zero, inspect `sampled_faces`,
`at_least_probe_faces`, `unresolved_faces` and `complete` before drawing
conclusions. The report describes the revision named in `thickness.measured_on`.
Inspect support and overhang locations using `feedback.report.path`.
If the slicer stops first with `model_island_foundations`, use
`failure.details.findings` for layer, Z height, plate coordinates and G-code
line numbers. The full audit is at `failure.details.report`. Review orientation
and support placement. A failed attempt cannot be selected for printing.
Missing or inconsistent verification evidence also blocks readiness.

Automatic thickening excludes low-confidence selections. Inspect any
`uncertain_thin_candidate` findings before editing. If an automatic inflation
has no measurable core, the edit is refused. FModeller can continue the offline
slice for diagnosis. The unresolved finding blocks readiness. Inspect the
selection and transition width before considering another attempt.

## Adjustments and recovery

- An attached base defaults to an ellipse. Its width and depth are the scaled
  footprint spans plus twice `base.margin_mm`. Check the actual contact patch,
  especially near the corners. Set `base.shape` to `box` for a rectangular base.
  `blend_radius_mm` requests rounding and `blend_band_mm` bounds the join region.
- `failure.step` identifies what stopped. Inspect `failure.details`, `head` and the
  proposed commands before running any. Preserve the prior output directory.
  Use the generated copy in `next/` with a new request ID to resume at the first
  changed step. Resume can undo later steps. If the document has diverged, inspect
  the head and make a new plan. Never rewind unrelated edits.
- Recovery preserves a custom `--profile` path. If you change the criteria for
  automatic thickening, restart at `thicken` or the earliest affected step.
- A suggested deviation is a measurement. Review [repair](REPAIRING.md) before
  changing a tolerance. Record explicit agreement before allowing a protected
  feature to move, accepting a residual, or shrinking protected membership.
  A change in membership needs a separately confirmed [feature revision](EDITING.md).
- The [construction](CONSTRUCTING.md), [Blender adapter](BLENDER-ADAPTER.md),
  [viewing](LIVE-VIEW.md) and [export](EXPORTING.md) guides cover individual steps.

## Intent and acceptance

Requirements distinguish `hard_geometry`, `qualified_process` and `advisory_prediction`.
A qualified process must identify its supporting evidence; an advisory concern is not
a hard constraint. Criteria can be `nominal_dimension`, `dimension`, `preserve_opening`
or `qualitative`. Bind each requirement to its intended stage: `design`,
`deposited_path`, `as_printed`, `after_removal`, `after_finishing` or `assembled`.
Preserve the original requirement and its provenance through export and handoff.

A prepare request identifies the current parent revision, target size, named protection,
fragile features, minimum-wall source, permitted repairs or thickening, base intent,
export format, slice profile and budgets. Use a fresh request identifier. The command
shows its expanded steps and stops when a step fails; read the resulting step records,
protected-feature preservation and unresolved findings before claiming readiness.
Only record an accepted residual when the user has explicitly accepted that condition.
Use a configured external slicer for the current offline route and review the exact
export and resulting G-code. A completed simulation or slice does not establish support
removal, fit, strength, surface quality or a successful physical print.

Where an edit must alter a protected feature, preserve the original selection and obtain
explicit agreement before changing protection. After a feature changed while unprotected,
reselect it on the current revision before protecting it again. Keep editable source and
comparison views, and retain the reason and evidence for any change.
