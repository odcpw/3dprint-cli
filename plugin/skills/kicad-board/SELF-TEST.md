# Skill exercises

Use actual supplied files in a temporary workspace. No fixture or skill check establishes
circuit function, fabrication success or physical enclosure fit.

## Positive trigger cases

- Inspect a supplied board and use its saved outline, drill origin, holes and actual
  thickness for a source-bound STEP and DXF handoff.
- Review all schematic sheets and inspect ERC and DRC report contents, including any
  violations when the command itself exited successfully.
- Inventory requested fabrication outputs, drill data, BOM and placement files and report
  unknown connector and cable envelopes.

## Negative trigger cases

- A printer status request follows the read-only printer status route.
- A board-only STEP does not prove connector clearance or assembled physical fit.

## Contract regression cases

Run this skill's validator in its scripts directory with `--self-test` after setting
`THREEDP_ROOT` to the configured checkout. It checks the native strict skill checker
and verifies that a missing reference is refused, then runs the offline board-handoff
CLI self-test. Independently inspect the board, reports and exact generated exports
for the task being performed.

## Required proof distinctions

Report source identity, software checks, manufacturing readiness and physical fit as
separate conclusions. Manufacturing submission requires the user's instruction.
