# Measured photos and listings

Use the checkout's `docs/REFERENCE.md` and `3dp help reference` for exact requests
and setup. Keep the user's images, requests and attempt records inside their private
project or artwork job. Generate a labelled grid, identify a same-plane scale and
camera axes, and record dimensions with their uncertainty. For an angled planar
face, rectify from its four corners and known size before measuring it. Mark hidden
depth and anything else that cannot be inferred as unknown. Listing dimensions
need the actual quotation; recording a URL does not fetch it.

Carry `reference.json` forward with `--input` for each immutable revision. Preserve
the editable model and explicit assumptions. Compare an exported mesh against
recorded outlines or masks, inspect the overlays and pose diagnostics, and explain
that a 2D match cannot prove hidden geometry, fit, strength or a physical print.
Use fit advice only with caller-supplied printer, material, nozzle, process and
clearances; do not turn an assumption into a claimed measured calibration.

For Blender scripts, disclose that they execute with the user's permissions and
run only the explicitly selected script. Preserve parts, print pose, colors and fit
intent. Use `slice_plan` for a single-color object, then the existing QIDI or Prusa
`3dp slice` workflow. Fused multi-color STL output is refused; use a supported,
explicit QIDI 3MF mapping or print separate parts. Follow the existing slicing,
review and physical authorization gates. A reference report does not authorize a
printer action. The optional `slice_summary` in the handoff binds the actual model
and G-code to their hashes; keep the slice's profile and reviewable output.
