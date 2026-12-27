# Board-to-enclosure handoff

The saved board owns the outline, holes, board thickness and component positions;
the enclosure model owns intended clearance and construction. Confirm the actual
project and board path before using a stateful KiCad server. If that confirmation
is unavailable, use explicit files with headless KiCad tools and report the
unmet stateful confirmation rather than inventing an equivalent result.

From the same saved board revision, export a board STEP and an Edge.Cuts DXF
with explicit, consistent millimetre and origin settings. Reopen or independently
inspect both. Compare the real board outline and mounting-hole coordinates in
their declared frame; measure the STEP thickness rather than assuming a nominal
stackup. Retain the source revision, export identities and actual DRC report with
the handoff using `3dp help board` for current arguments.

Describe both faces' component envelopes, mated plug and cable paths, screw or
insert stack, tool access and service clearance. Missing or simplified component
models are unresolved clearance evidence, not empty space. Give the exact board
geometry, coordinate frame and uncertainties to the enclosure workflow. A matched
export is not a physical board fit or proof of a working circuit.
