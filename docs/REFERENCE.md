# Measured photos and model handoff

`3dp reference` brings the printer-independent measurement, likeness, Blender and
advice functions from print3d v0.1.0 into the existing CLI. It runs locally and
never contacts a printer or fetches a listing. Keep photos, requests and resulting
attempts in your private project or job directory. They can contain personal paths
and image metadata; do not commit them when sharing the tool.

Reference outputs must be outside Git worktrees or in a Git-ignored directory;
the CLI refuses stageable output paths to help prevent accidental publication.

Install the optional dependency once in a virtual environment, then select it:

```bash
python3 -m venv .local/reference-venv
.local/reference-venv/bin/python -m pip install -r kernel/reference/requirements.txt
export THREEDP_REFERENCE_PYTHON="$PWD/.local/reference-venv/bin/python"
./3dp help reference
```

Alternatively pass `--interpreter` or configure `--reference-python` with
`configure.py`. Linux engine execution requires a running user systemd manager;
macOS engine execution is currently unavailable. `--blender` selects Blender for
model generation. Scripts run with your user permissions: resource limits are not
a security sandbox. Only run scripts you trust.

Each operation takes a JSON request and writes a new, private output directory:

```bash
./3dp reference --request "$PROJECT/scale.json" --output "$PROJECT/reference/001-scale"
./3dp reference --request "$PROJECT/width.json" --input "$PROJECT/reference/001-scale/reference.json" --output "$PROJECT/reference/002-width"
```

Create the parent directory first. Every subsequent request can use the prior
`reference.json` as `--input`. Source files and earlier records are SHA-256 bound;
changed or missing evidence is rejected. Output directories are never overwritten,
and a failed attempt may leave its directory for inspection. File paths in requests
are resolved relative to the request file. The JSON envelope returns paths for
images, the new record and the actual failure or gate result.
Source files are limited to 64 MiB, JSON records to 4 MiB, images to 30 megapixels,
and a history to 255 revisions. The worker defaults to a 600-second timeout and an
8 GiB memory limit; `--timeout` can be set from 1 to 1800 seconds.

For example, when a known 20 mm reference and the target are on the same flat plane,
make the following request files (coordinates are `[x, y]` in the EXIF-upright
image):

```json
{"action":"scale","photo":"photo.jpg","view":"front","reference":20,"points":[[50,100],[150,100]]}
```

```json
{"action":"measure","view":"front","name":"width","points":[[50,100],[150,100]]}
```

The view records the reference, picked endpoints, inferred scale, camera axes,
original image orientation and assumptions. Measured dimensions include estimated
endpoint/reference uncertainty; treat those values as estimates, not precision
certification. If the reference plane is tilted, use `rectify` with four corners
in order and a known rectangular face size; subsequent coordinates refer to the
rectified image. Features outside that plane remain uncertain. Explicitly record
unseen depth or other unresolved details with `unknown`.

Actions and their request fields:

| Action | Fields and purpose |
| --- | --- |
| `grid` | `photo`, optional `crop` as `[x0,y0,x1,y1]`, optional integer `step`; generates a labelled image for choosing points. |
| `scale` | `photo`, `view`, `reference` in mm or named reference, two `points`; optional `look` and `up` axes. |
| `rectify` | `photo`, `view`, four `corners`, `size_mm` `[width,height]`; optional `look` and `up`. |
| `meet` | Two two-point lines `edge_a` and `edge_b`; find their intersection. |
| `measure` | `view`, dimension `name`, two `points`; records a scaled dimension and uncertainty. |
| `given` | `name`, positive `mm`, `source` (`user` or `assumed`); include `why` for an assumption. |
| `listing` | `url`, optional `name`, `price` and `currency`; does not retrieve the page. |
| `listing_dimension` | `name`, `mm`, `quote`, optional `tolerance_mm`; quote the listing's actual text. |
| `outline` | `view` and either polygon `points` or a local `mask`; do not supply both. |
| `unknown` | `text` describing something not determined from the source. |
| `compare` | `mesh` STL; optional `thresholds` object with `warn` and `error` IoU values from 0 to 1. Returns per-view overlays and orientation/mirror diagnostics. Defaults 0.90/0.80 are heuristics. |
| `analyze` | `mesh` STL, optional `bed_mm` and `gcode`; reports mesh checks and printability advice. If extrusion state is unknown, inch units are used or multiple tools occur, layer-based advice is suppressed. |
| `model` | `script` and optional `params`; runs a local Blender Python script. Recorded dimensions are passed as `params['dims']`. |
| `fits` | `pairs`, `declared`, `context` (`printer`, `material`, `process`, `nozzle_mm`), and explicit `clearances` for `press`, `snug`, `slide`, `free`. An asserted `calibrated: true` also requires an `evidence` file, which is hashed. |
| `slice_plan` | `route` (`qidi` or `prusa`) and generated `object` name; provides the exact single-color print-pose STL for the existing slicer route. |
| `handoff` | Optional `slice_summary` path to an existing `3dp/slice-bundle/1` summary; creates an HTML summary and checks model and G-code hashes. |
| `inspect` | Show recorded dimensions, views, unknowns and listing. |

For a simple editable box whose three dimensions have been recorded as `width`,
`depth` and `height`, a local `box.py` can use the sourced dimensions directly:

```python
import bpy
bpy.ops.mesh.primitive_cube_add(size=1)
obj = bpy.context.active_object
obj.scale = (params['dims']['width'], params['dims']['depth'], params['dims']['height'])
bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
part(obj, 'body', color='white')
```

Write `{"action":"model","script":"box.py"}` beside that script and run it
with the last measurement record as `--input`. Then run a new request
`{"action":"slice_plan","route":"prusa","object":"body"}` using the model
record as input. The returned `result.model` is the printable STL to pass to
`3dp slice --project <project> --model <result.model> --label <label> --route prusa`.
Use the returned slice `summary` as `slice_summary` in a later `handoff` request.

For `model`, a script can call `part(object, name, color=..., group=..., rotate=..., plate=..., settings=...)`
and `fit(a, b, kind)`; each named part is exported with its assembled and print
poses. See the vendored Blender module for the detailed interface. Use `slice_plan`
to select one print object, then pass its `model` to the existing `3dp slice` with
the appropriate QIDI or Prusa settings. A fused object with multiple colors is
refused here because STL does not carry the required mappings. Use the existing
QIDI 3MF workflow only when the assembly and filament mappings are explicitly
supported. The Prusa route remains single-material. Individual parts of different
colors may instead be sliced separately.

The comparison is an orthographic 2D silhouette check, not a determination of
hidden geometry, physical fit or strength. The upstream manifold check does not
prove absence of self-intersections. Printability advice is heuristic; review the
existing mesh and slice gates independently. The model check reports Boolean
intersection volume separately from linear clearance; an unresolved overlap
check needs independent inspection. Fit clearances are caller-supplied, not printer
defaults; a calibration evidence file is a user assertion, not an independent
validation. Inspect the final slice and follow the existing physical
print authorization gate. Neither analysis nor handoff authorizes printing.

Third-party notices and fixture licenses are in `THIRD_PARTY_NOTICES.md` and
`vendor/print3d-reference/tests/fixtures/ATTRIBUTION.md`.
