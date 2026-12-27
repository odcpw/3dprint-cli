# Physical measurements and print history

Use `qa fit` for one measured part and `qa history` to check whether a result
repeats. Both run locally and leave printer settings, profiles and source
documents untouched.

Try the bundled synthetic example first. It demonstrates one observation only.

```sh
example=plugin/skills/_shared/examples/docs/measurement.json
./3dp qa fit "$example" --route prusaslicer
./3dp qa history "$example"
```

## Record a print

1. Choose stable feature IDs and nominal dimensions from the exact design
   revision. For scale and offset, measure two distinct sizes on each relevant
   axis. For hole compensation use two diameters. `./3dp help qa coupon`
   describes how to generate test geometry. Each physical job needs its own
   explicit approval.
2. Zero the instrument, then record at least two readings per measured feature
   in millimetres. Recheck spreads above 0.08 mm. Record where you measured and
   any visible defects, with locations, severity and photo references where
   available. Keep derived and low-confidence estimates labelled separately.
3. Prepare `<id>.request.toml` like the
   [example readback](../plugin/skills/_shared/examples/docs/assets/coupon-2026-09-22-1.request.toml).
   Include the measurement stage at the top level when known. Use `on-bed`,
   `before-removal`, `after-removal` or `after-finishing`. Read the actual values
   back to the operator and obtain confirmation. Preserve the confirmed file.
4. Save a new `qa/measurement/<id>.json` in the project, following
   [the measurement example](../plugin/skills/_shared/examples/docs/measurement.json).
   Match the request's ID, design, revision, stage, instrument, feature IDs,
   axes, kinds, nominal dimensions and readings. Include `readback` with the
   file's path, SHA-256 and confirmation time. Set `print.authorisation` to the
   job's authorisation path and SHA-256, and `print.gcode_sha256` to the
   authorised G-code digest. Use paths relative to the record or absolute paths.
   Preserve linked files. Record orientation, bed position, temperatures,
   material and calibration version as precisely as known.

## Compare prints

```sh
./3dp qa history --project "$project"
./3dp qa history --project "$project" --project "$other_project"
./3dp qa history "$first_measurement" "$second_measurement"
```

History reads `qa/measurement/*.json` in each named project. It checks the
linked files, authorisation, chronology and confirmed readings on every run.
Older authorisations missing profile evidence or the heater schedule cannot
pass these checks. Keep those observations separate.
Identical copies count once. Different records reusing a print approval or
readback in a group are ambiguous and excluded. Exit 1 reports exclusions with
reasons alongside the usable groups. Exit 2 means input is missing.

Compare within each group. The grouping uses recorded design, revision,
geometry, printer, profile hashes, material, nozzle, layer height, calibration
reference, placement, temperature schedule, stage and instrument. Missing stage,
orientation or model information further restricts comparison to
identical G-code. A missing value remains unknown. Check that unrecorded
conditions really were comparable.

Each measured feature contributes one median reading per print. Positive
errors mean oversized. Review the range and latest minus earliest error
against the feature tolerance and instrument resolution. A single size can
show a repeated error but cannot separate scale from offset. Use `qa fit` on
the source records for that distinction. A recurring defect code flags two
or more prints for review. Follow its zero-based indices into `sources` for
the original records and photo references. Check competing explanations,
change one variable and measure again. Authorisation and machine completion
alone never establish print quality.
