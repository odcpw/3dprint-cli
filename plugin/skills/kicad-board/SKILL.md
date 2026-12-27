---
name: kicad-board
description: Create and inspect KiCad electronics, verify ERC/DRC and exports, and hand off exact board geometry and clearance requirements for a printed enclosure.
---

# KiCad board work

Locate the user's configured 3dp checkout and use `3dp help board` for the actual
handoff interface. Use KiCad CLI with explicit files, or the configured pcbnew interpreter.
Inspect any open session and confirm the project and board before editing. Do not replace unrelated open work.

Read the design intent, schematic, stackup, board outline, mounting holes and both-side
component envelopes. Include mating plugs, cables, fasteners, tool access and service
clearance. Missing component geometry remains an unverified envelope, not empty space.
Use the detailed [board-to-enclosure handoff](references/handoff.md) when the
board will drive a printed enclosure.

Run ERC and DRC and inspect the report contents; process exit status alone does not
prove zero violations. Read every schematic sheet. Keep reference designators, library
identities, units and coordinate frames stable across export and handoff.

Export STEP and Edge.Cuts DXF from the same saved board using a consistent origin.
Reopen and measure the exports. Verify mounting-hole coordinates and actual STEP
thickness rather than substituting a nominal stackup value. Use `3dp board handoff`
to record the source-bound artifacts and checks. A passing export tolerance is not
physical fit or a functioning circuit.

Hand the board, component/plug envelopes, coordinate frame and remaining uncertainty
to `3dprint`. CAD owns deliberate enclosure clearances; the board master stays nominal.
Before calling a fabrication package complete, inventory layers, drills, BOM and
placement files and state which checks were performed; follow the [fabrication
review](references/fabrication.md). Manufacturing submission and purchase need the
user's instruction. Do not operate printer tools from this skill.

## Reference Index

- [Board-to-enclosure handoff](references/handoff.md): exact geometry, coordinate frames and unresolved envelopes.
- [Fabrication review](references/fabrication.md): ERC, DRC, exports and remaining checks.
