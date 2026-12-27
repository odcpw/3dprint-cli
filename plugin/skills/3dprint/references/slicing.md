# Offline slicing and review

Use the configured external QIDI Studio or PrusaSlicer route through `3dp slice`;
run `3dp help slice` for the current arguments. The supplied Q2 profiles and
limits are specific to that machine and nozzle. A different printer needs its
own reviewed configuration, not just a different network address.

Start from the exact intended exported model and an explicit project, material,
orientation and profile. Preserve the editable master and create a new attempt;
do not overwrite an earlier result. Record assumptions about colour-to-tool
mapping, process settings, support contacts and any uncertain dimensions. A declared
filament-to-slot mapping is intent, not proof of what is loaded or enabled. For
multi-material work, inspect the actual tool changes and purge/time cost, and check
current material compatibility and machine state before physical operation. Painted
3MF input needs a route that preserves its paint; never silently discard it.

Review the generated G-code and its associated result together. Check model and
bed bounds, orientation, first layers, support placement and removal access,
temperatures, material/tool mapping, seams, layer count and the stated time and
filament basis. Confirm that each material has actual deposition and that a
preview corresponds to the same saved slice. Treat an absent or failed check as
unresolved; a successful slicer process alone is not acceptance.

For the engineered route, pass the directory containing `summary.json` to
`3dp assess slice`. Inspect its `plate_1.gcode` using `3dp print-intel` and
`3dp path-view`. Check actual model extrusion separately from purge or tower
extrusion. Compare the two attempt directories with `3dp compare`. Review the
current selection in `3dp triage --project PATH` before using `3dp slice-select`.

Compare measured or simulated behavior within its evidence scope. A screen
preview, a numerical result and an offline slice do not establish physical fit,
finish, support release or reliable printer behavior. If a later print is
requested, render the exact-job confirmation gate and retain the skill's
per-action authorization requirements; slicing itself starts no printer action.
