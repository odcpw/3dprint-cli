# Design to print

Start with the intended use, dimensions, material, environment and physical interfaces.
Keep measured facts distinct from assumptions. Use `./3dp help brief` to create a
structured project under the configured project base. Keep one editable source of
truth per component and export the exact revision you intend to inspect and slice.

For CAD, use build123d or an appropriate supported editor, then `./3dp help cad` to
record the source/export handoff. For a circuit board, verify the active board and
use `./3dp help board` for DRC, STEP/DXF and mounting-hole handoffs. Board geometry
must include component, plug, cable, fastening and service clearances.

For artwork, begin with `./3dp help import` and the job's `guide` output. Inspect
source fidelity, watertightness, orientation, scale, fragile features and support
access. A render alone cannot establish printable topology. Repair only the named
problem and compare the result against the source before accepting it.
Older review records may be marked stale after the shared Blender renderer moved
to `kernel/blender`; rerun `3dp review` for the existing job to bind fresh views.
The source model and earlier review records are retained.

Use `./3dp help slice` for the external QIDI Studio or PrusaSlicer route. Configure
that engine in the local machine profile. Review the actual exported geometry and
G-code: bed bounds, excluded regions, layer starts, support contacts, temperatures,
seams, travel and estimated time/material. Do not invoke slice kernels directly.

## Review a job offline

For an existing project start with `./3dp triage --project PROJECT`. Use the saved
attempt directory in `./3dp assess slice ATTEMPT`, then inspect the matching file
with `./3dp print-intel GCODE` and `./3dp path-view GCODE --output NEW.html`.
For an `unsupported_wall` finding, compare the indicated layer with the one
below at `tip_xy_mm`. A connected wall may turn back in air. The foundation
audit samples perimeter paths and measures how far an unsupported turn
departs from the straight line between points resting on the previous layer.
At a free end it measures from the one supported point. The default review
threshold is four local extrusion widths (`max_wall_departure_widths`).
Check straight bridge lengths, cooling, adhesion and physical support
removal separately. A passing geometry check cannot establish these.

Use `./3dp compare BEFORE AFTER` to review a revision before selecting it.
Selection never grants permission to print.

An engineered slice retains the exact combined PrusaSlicer INI or the QIDI
machine, process and ordered filament JSON files in the attempt's `profiles/`.
The summary binds their paths and digests. Paths in `input_profiles` are relative
to the slice bundle, including when a separate directory holds the gate.
Keep the original attempt intact. If it predates this evidence, slice a fresh
attempt for approval. Never retroactively attach today's settings to old G-code.

Run `./3dp gate render GCODE --rehearsal` to review the full file offline.
Rehearsals cannot create an approval. Check the line numbers, changed targets
and shutdowns as well as the startup values. Unknown commands, unresolved
targets and out-of-range temperatures prevent approval. The review covers
explicit commands in the file. Verify the printer's macro definitions, loaded
material, actual slot assignments and plate condition separately.

## Record an operator decision

For a print, transfer the exact reviewed G-code bytes under a unique filename
with starting disabled. Collect fresh printer state and file metadata. See
`./3dp help gate render` for the required files. Mapped Box jobs also need
`--box-readback` with enabled status and a matching slot for every tool.
Show the operator the entire unblocked `gate.txt`. After their standalone
`--yes` for that job, record the reply with `./3dp gate authorise GCODE --gate
PATH/TO/gate.txt --by OPERATOR`. An interactive run shows the gate and reads
the answer directly. For a reply already given in chat, pass it unchanged
with `--confirmation=RESPONSE`. Never supply an answer on the operator's behalf.

A separate machine command needs its own JSON request and operator reply.
Start from the [example record](../plugin/skills/_shared/examples/docs/machine-command.json)
and keep only `printer`, `purpose`, `command`, `heats`, `moves`, `expected_duration_s`,
`abort`, `leaves` and any review notes. Describe what continues after abort.
Use `./3dp gate machine-render REQUEST --out-dir NEW_DIRECTORY`, show the full
review, then use `./3dp gate machine-authorise NEW_DIRECTORY --by OPERATOR`
for that exact response. Each gate covers one command only.

Both workflows write offline evidence. They cannot dispatch a command or
authenticate the person answering. Check the final record with
`./3dp doc validate RECORD --require-artifacts --strict` before any separate
operation. A change to the file, reviewed effects, configuration or printer
state requires a fresh review and decision.

## Check the result

After printing, retain photos and measurements, record support removal separately
from the as-printed result, and compare observations with the intended use and any
frozen prediction. A printer's completion status is not physical or functional acceptance.
Adjust one relevant variable when testing a suspected cause and preserve the useful
baseline. Keep process compensation in the slicer rather than altering nominal CAD.

See [physical measurements and print history](QA.md) for confirmed readbacks,
repeatability checks and comparing defects under matching conditions.
