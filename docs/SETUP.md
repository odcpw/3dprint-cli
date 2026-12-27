# Local setup

Run `python3 configure.py --help` for the full options (returned in a JSON envelope).
Use `--dry-run` to inspect detected executables without writing configuration.

For an existing checkout, first run `./3dp doctor --quick --only machine.profile --no-artifacts`.
Check the selected host, profile and resolved path. The CLI uses
`THREEDP_MACHINE_PROFILE` first, then `.local/machine.toml`, then a hostname
profile under `profiles/machines`. Portable profiles can declare `host = "local"`.
If the local profile links to a missing private file, preserve the link and
restore access to its target or explicitly select an existing profile. Never run
setup over linked configuration. Check configured executable paths with
`./3dp capabilities --available` before starting an engine-backed workflow.

## Tools and interpreters

Setup detects `solidcraft-cli`, Blender, QIDI Studio, PrusaSlicer, KiCad CLI and
FreeCAD on PATH. To select a specific executable, pass `--solidcraft`, `--blender`,
`--qidi-studio`, `--prusa-slicer`, `--kicad-cli` or `--freecad` with its full path
or command name. For example, preview the choice with
`python3 configure.py --dry-run --solidcraft /path/to/solidcraft-cli`.

For Python workflows, `--cad-python`, `--mesh-python`, `--pcb-python` and
`--reference-python` select interpreters. Check that each interpreter has the
modules required for its task. Setup only checks executable paths.

| Task | Local dependency |
|---|---|
| Parametric CAD | Solidcraft CLI for Solidcraft designs, or CAD Python with build123d for existing Python designs |
| Blender operations | Local Blender executable for optional mesh editing and rendering |
| Independent mesh checks | mesh Python with NumPy, trimesh and Open3D 0.19.0 |
| KiCad | KiCad CLI; KiCad's Python environment with pcbnew for board scripts |
| Slicing | QIDI Studio or PrusaSlicer, Bash and jq |

The independent self-intersection check requires exactly Open3D 0.19.0. Without
it, intersection status is `unchecked` and the candidate cannot pass that gate.
Create a virtual environment with a Python version supported by that Open3D
release, install `numpy`, `trimesh` and `open3d==0.19.0`, and pass its interpreter
to `configure.py --mesh-python`. `kernel/mesh/requirements.txt` lists additional
optional repair kernels; it does not install the mesh-check dependencies.

On Linux, engine-backed operations require `systemd-run` and a functioning user
systemd manager, including in containers or remote shells. On macOS the bounded
engine runner is not implemented; offline inspection and document commands may
work, but slicing and other engine-backed operations cannot run there. Windows
uses Job Objects, but this distribution's Windows workflow has not been verified.

Keep engine versions and matching Q2 profiles together. The shipped JSON profiles
originate from QIDI Studio 2.07.02.60; the INI route targets PrusaSlicer. Validate the
actual installed version and profile behavior before using the resulting G-code.

`THREEDP_MACHINE_PROFILE` overrides the local profile. Individual process overrides
include `THREEDP_ENGINE_SOLIDCRAFT`, `THREEDP_ENGINE_BLENDER`, `THREEDP_ENGINE_PRUSA_SLICER`,
`THREEDP_ENGINE_QIDI_STUDIO`, `THREEDP_INTERPRETER_CAD`, `THREEDP_INTERPRETER_MESH`,
and `THREEDP_PROJECT_BASE`. Never pass a secret as an executable argument.

For artwork jobs outside the checkout, set `THREEDP_JOB_ROOTS` to a list of
directories separated by your operating system's path separator. Alternatively,
declare a `resources.jobs` path in the machine profile. `3dp triage` searches the
declared location and the checkout's `jobs` directory; it does not guess a disk
or a private directory layout. A `resources.hdd` path is optional and is checked
as a mountpoint only when configured.

## Printer access

Configuration and installation stay offline with respect to the printer. For an
explicit read-only connectivity check, set `MOONRAKER_URL` in the local process
environment and run `./3dp doctor --online --only printer.reach --no-artifacts`.
This probes `/server/info`. Keep connection details and credentials out of Git.
A successful probe grants no permission to heat, move or print.

## Agent skills

The plugin supplies skills that use the local CLI. If upgrading from the old
bundle, preserve any `plugin/.mcp.json` or `plugin/.mcp.json.bak` files or links in
a private location outside `plugin/` before installing or refreshing. Agent
runtimes can load these files automatically or copy them into their caches.
The installer leaves separately registered tools alone.

Use `bash kernel/bundle-install.sh --only claude` or `--only codex` to select one
agent. After changing skills, inspect `bash kernel/bundle-refresh.sh --dry-run`,
then run the refresh without `--dry-run` and restart the relevant agent session.

Install and refresh compare packaged skill files against the source and run the
strict skill checker on the installed version, including the Codex cache under
`CODEX_HOME`. Checks also run when the recorded inputs are unchanged. A failed
check leaves the previous installation receipt intact. After resolving missing
files, inspect `bash kernel/bundle-refresh.sh --only codex --force --dry-run`
before repeating it without `--dry-run`. Set `THREEDP_ROOT` to this checkout
when using cached skills from another project so they can find the launcher
and the checkout's guides. See [local model comparisons](../plugin/skills/3dprint/SELF-TEST.md)
for offline evaluation cases.

The public marketplace is named `3dprint-local`. Installing it alongside another
copy of these skills may duplicate tools. Check your agent's existing plugin list first.

## Optional cloud generation

See [fal.ai generation](FAL.md) for setup, privacy, pricing and result import.
The existing local Meshy-export import path also remains available.

## Recorder

Capture is optional. `./3dp help capture` describes local preparation and recording.
`capture send` requires an explicit `--host user@hostname`; the destination archive
is `print-observations/q2` relative to that remote user's home. Provision the recorder
and SSH access separately before sending. No personal recorder address is supplied.

## Historical experimental slicer adapter

The held native slicer's historical Q2 adapter requires the exact private
machine-capture extraction used to develop it. That capture is not included.
Set `THREEDP_Q2_CAPTURE` to its absolute path, or place it at
`.local/q2-capture.json`. The adapter verifies the file's pinned digest and
refuses a missing or changed capture. Previously saved machine profiles verify
their embedded data without reopening that file. The capture is not a general
configuration for a different printer; use the supported external slicers.

The shipped numerical policy excerpts identify their private source documents
separately from their own hashes. Reports produced with those excerpts carry
different policy identities from older reports that bound the complete source;
the limits are software evidence, not physical qualification.

## Relocation and sharing

After moving the checkout, update `THREEDP_ROOT` and check linked profiles and engine
paths before use. Re-register the local marketplace if its checkout path changed.
Share a clean source archive or fresh Git checkout. Keep local configuration,
credentials, build outputs and print projects private.
