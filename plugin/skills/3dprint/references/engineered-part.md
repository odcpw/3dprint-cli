# Engineered parts

Start with intended use, loading, mating interfaces, materials, orientation and
assembly or service access. Reuse supplied information and ask only for missing
constraints that affect the design. Record each dimension as measured, derived,
assumed or unknown; carry the uncertainty of a derived measurement through its
arithmetic rather than presenting a guess as a measurement.

Use `3dp help brief` to create or update the project brief and retain source
references. Keep the nominal part separate from any printer or material
compensation. Choose a parametric, organic or hybrid route according to the
interfaces and shape, rather than requiring a separate project for each route.

Use Solidcraft CLI for new parametric parts. For an existing design, preserve its
native workflow. Inspect any persistent CAD session before making changes. Keep
editable source, meaningful datums, deliberate clearances, access for tools and
fasteners, and the accepted baseline. For a board enclosure, take the exact
board outline, holes, origin, thickness and component/connector envelopes from
`kicad-board`; do not redraw board facts from an approximation.

Inspect the design and assembled relationships before export. For Solidcraft
command scripts, read `solidcraft-cli skill solidcraft-modeling` and
`solidcraft-cli skill solidcraft-modeling reference.md` from the installed CLI.
Use a fresh scratch directory outside the project namespace. Place a **copy** of
the editable design there because `cad record` moves its inputs.

From that directory, export STEP and capture the CLI version. Check stderr
even on success. Solidcraft can omit mesh bodies from STEP and still exit zero.
Compare the intended solids with the exported part before recording validation.
Keep any required mesh bodies as separate, identified artifacts.

```sh
solidcraft-cli --version > versions.txt
solidcraft-cli run --in base.sc --validation each_feature --out base.step
```

Check the exit status and validation results. Reopen the export and verify its
dimensions and interfaces. For mesh exports, include the matching report from
`kernel/mesh/check_export.py` via `--export-check`. Keep a printability report
for the same design in the scratch directory. After validation passes, preview
the moves using the checkout's launcher. Substitute the project and scratch
paths in this example.

`3dp cad record --project PROJECT --part base --from SCRATCH --brief brief/brief.md --toolchain-json @SCRATCH/versions.txt --printability SCRATCH/printability.json --validate-passed --dry-run`

Inspect the plan before repeating without `--dry-run`. For build123d, supply
`base.py` and a version object such as `{"build123d":"0.11.1"}` from the actual
exporting Python environment's `importlib.metadata.version("build123d")`.
Carry unresolved dimensions, interfaces and acceptance criteria into the handoff.
A valid solid, render or dimensional check does not establish physical fit or function.

For the full making and service tradeoffs, consult [process selection](process-selection.md)
and [materials and durability](materials-and-durability.md).

For drawings, photographs and uncertainty propagation, use the [dimensioning guide](dimensioning.md).
