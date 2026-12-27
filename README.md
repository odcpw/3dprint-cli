# 3dprint-cli

Local tools for designing, inspecting and preparing 3D prints, with agent skills for
CAD, mesh artwork and KiCad board-to-enclosure work. The `3dp` command records inputs,
checks and outputs in a consistent JSON format. You keep the editable design and
print evidence on your own machine.

The supplied printer profiles target a **QIDI Q2 with a 0.4 mm nozzle**. External
QIDI Studio and PrusaSlicer are the supported slicing routes. Other printers require
appropriate profiles and limits; changing the connection address alone is insufficient.

## Start here

Install Python 3.11+ and Rust through rustup. The build uses the pinned Rust 1.98.0
toolchain. On Linux, also install a C/C++ build toolchain and `pkg-config`. Bounded
engine execution, including slicing, requires `systemd-run` and a running user
systemd manager. Slicing uses Bash and `jq`, plus your chosen external slicer. Install only the CAD/mesh tools
you need; missing optional engines do not prevent offline CLI help and document work.

```bash
python3 configure.py --dry-run
python3 configure.py
./3dp capabilities --compact
./3dp help brief init
./3dp doctor --quick --only machine --json
```

On Windows use `py -3 configure.py` and `3dp.cmd`. External slice kernels also require
Git Bash. Windows setup has not been verified for this distribution. On macOS,
bounded external engine execution is not implemented; it cannot currently run the
slicing or other engine-backed workflows.

The first CLI invocation compiles the program and can take several minutes. The
simulation library is included under `vendor/f3dprintsim`; no private sibling checkout
is needed. Generated machine settings live in `.local/machine.toml` and are ignored
by Git. The default project location is `~/Projects/print`.

To check the Linux QIDI Q2 slicing route without connecting to a printer, install
PrusaSlicer and run this from the checkout after configuration:

```bash
mkdir -p "$HOME/Projects/print/3dp-example"
./3dp slice --project "$HOME/Projects/print/3dp-example" \
  --model "$PWD/assets/slicer-tests/cube20x20x10.stl" \
  --label example --route prusa
```

The command writes an attempt, including `plate_1.gcode`, under the project's
`print/` directory. It does not upload or start a print. The profile and start/end
macros are Q2-specific; inspect the output and use settings appropriate to the
actual printer before any physical operation.

### Prepare a figurine with FModeller

For an STL measured in millimetres, create an editable document and preview an
80 mm figurine with a 2 mm base. The preview creates no run and changes no geometry.

```sh
./3dp model import --source figure.stl --stl-unit-mm 1 --document figure
./3dp model prepare --document figure --height-mm 80 --base-mm 2 --plan-only
```

Inspect the plan before running it. The [preparation guide](docs/fmodeller/PREPARE.md)
covers protected details, the editable request and the offline QIDI slice. For a
dimensioned mechanical part, keep the [Solidcraft design](plugin/skills/3dprint/references/engineered-part.md)
as the editable source.

### Find the next step

Use `./3dp capabilities --compact` for the index, `./3dp capabilities --workflow slicing`
for related commands and examples, and `./3dp help cad record` for the exact arguments
of a nested command. Add `--compact` to a workflow to skip the flag inventory.
`./3dp capabilities --available` checks configured executable locations without running
them or contacting hardware. Plain `./3dp capabilities` retains the full contracts.

| Goal | Command |
|---|---|
| Resume an engineered project or artwork job | `./3dp triage --project PROJECT` or `./3dp guide JOB` |
| Verify an existing slice | `./3dp assess slice ATTEMPT_DIR` |
| Check deposition and supports | `./3dp print-intel FILE.gcode` |
| Inspect the toolpaths in a new local page | `./3dp path-view FILE.gcode --output preview.html` |
| Compare attempts without slicing again | `./3dp compare BEFORE_ATTEMPT_DIR AFTER_ATTEMPT_DIR` |
| Compare confirmed physical measurements | `./3dp qa history --project PROJECT` |

Use `attempt_directory` and `gcode.path` from the slice result in place of
`ATTEMPT_DIR` and `FILE.gcode`. Its `next_actions` include read-only command lines.
After review, project triage gives the current selection token for `slice-select`.
Selecting a slice grants no permission to print.

### Configure tools outside `PATH`

```bash
python3 configure.py --force \
  --project-base "$HOME/Projects/print" \
  --blender /path/to/blender \
  --prusa-slicer /path/to/prusa-slicer \
  --cad-python /path/to/cad-venv/bin/python \
  --mesh-python /path/to/mesh-venv/bin/python
```

Use the complete desired configuration when running `--force`; it replaces the
previous settings and keeps `.bak` copies. Configuration discovers executables;
it does not install them or certify their Python modules, versions or live connections.

## Agent plugin

The `3dprint` and `kicad-board` skills in `plugin/skills` use local tools and can
run offline. Setup detects `solidcraft-cli` for parametric CAD. Blender is
optional for mesh operations.

```bash
bash kernel/bundle-install.sh --dry-run
bash kernel/bundle-install.sh
```

The installer registers the local marketplace with installed Claude Code and/or
Codex CLIs. It changes agent configuration, so run it when you want installation.
See [setup](docs/SETUP.md) for engine configuration, printer checks and upgrades, and
[the workflow](docs/WORKFLOW.md) for design, slicing and review.

## Capabilities and limits

- Engineered parts: structured briefs, CAD records, KiCad handoffs and export checks.
- Artwork: Meshy GLB/STL import, mesh inspection, bounded repair, editable modelling and comparison views.
- Optional cloud generation: [fal.ai queue client](docs/FAL.md), including Meshy endpoints.
- Measured references: photo scaling, likeness overlays, model iteration and fit advice; see [reference workflow](docs/REFERENCE.md).
- Print preparation: external slicing, G-code analysis, printable gates and QA records.
- Simulation: offline estimates with explicit maturity and calibration limits. A
  simulation result is not physical validation of a printer, material or object.
- Capture: optional local archives and explicit SSH transfer to a recorder you configure.

The native FSlicer implementation is experimental and on hold. Its code, numerical
policies and constructed software fixtures remain included; use the external slicers
for printing. Captured tests involving private projects are maintained separately.
The portable skill validators run the strict structural checker and selected offline
CLI self-tests; they do not reproduce every machine-specific historical check.

## Development

```bash
python3 -m unittest discover -s tests -p 'test_public_setup.py'
cd rust-port
cargo test --release --locked --features model-render --test machine_conformance
cargo test --release --locked --features model-render --test capability_conformance
```

The Rust source and portable regression tests are included. Some historical integration
tests need external CAD engines or separately maintained private research inputs; the
commands above are focused portable checks. GitHub Actions workflows are not included.

## License

**A project license has not been selected.** This snapshot is marked `UNLICENSED`.
Do not describe it as an open-source release until a license is chosen. Bundled
third-party licenses are retained; see [third-party notices](THIRD_PARTY_NOTICES.md).
