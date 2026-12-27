# Diagnosis and physical feedback

Bind the observation to the actual job, part and revision. Record the available
photos, dimensions, printer state, commanded settings and intervention sequence.
Distinguish what was observed from a proposed cause, and distinguish printer
completion, visible quality, support removal and functional fit.

Measure the feature that matters in its actual orientation and repeat readings
where they affect a decision. Keep nominal geometry, slicer compensation and
physical measurement separate. One measurement at one size cannot determine both
a proportional scale error and a constant offset; do not apply the same observed
error twice. Check fit, motion, material condition and measurement uncertainty
before proposing a global correction.

For a formal `3dp/measurement/1` record, request the relevant readings, receive
them, read them back for confirmation, then write the record. Preserve the exact
`<id>.request.toml` used for the confirmed readback and bind its path, hash and
confirmation time in `readback`. The validator requires at least two readings for
a feature marked measured; take three when practical. Use `3dp doc example
3dp/measurement/1` and the current validator for the actual schema and gates. Do not
represent a single reading or an unconfirmed transcription as a measured record.

For a failed extrusion, attachment, bridge or support, examine the corresponding
source geometry and actual paths along with the physical evidence. A reported
temperature, a motor command or an attractive render is not proof of material
delivery or the underlying cause. State competing explanations and the next
observation that would distinguish them; do not turn a single failure into a
universal setting.

Propose a bounded change to the affected design or process and retain the
original baseline and failure record. Any physical test or printer command still
needs the relevant explicit authorization. Offline checks and simulations are
evidence for their stated questions, not proof of a physical outcome.

Use `3dp help qa fit` for a single record. Use `3dp qa history --project PATH`
to compare measurements across prints under comparable conditions. Consult
`docs/QA.md` in the checkout for evidence requirements. Keep unconfirmed readings
and recommendations separate from applied settings.
