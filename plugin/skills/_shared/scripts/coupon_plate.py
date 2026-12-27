#!/usr/bin/env python3
"""Generate the print-qa calibration coupon set as STL (and STEP) files.

The coupon set is the one specified in
``private historical print-qa reference`` §3.3 — the minimum
set of shapes needed to separate a constant per-side offset from a proportional
scale error, and to measure hole error and slot error independently:

===================  ===========================================================
coupon               what it measures
===================  ===========================================================
``cube20``           short-length term of the offset/scale fit (20 mm nominal)
``bar_x`` (100 mm)   long-length term on X; with ``cube20`` gives s and c
``bar_y`` (100 mm)   same on Y; diagonals on both bars reveal CoreXY skew
``hole_plate``       Ø4 / Ø8 / Ø16 through holes — constant vs proportional
                     hole error (chord/polyhole effect shows up as proportional)
``slot_gauge``       3 / 6 / 10 mm through slots — slot error is NOT hole error
``hex_gauge``        (``--with-hex``) 6 mm A/F hex pockets at 0.00/0.05/0.10/
                     0.20/0.30/0.40 mm per-side clearance + a 6 mm hex peg:
                     fit-class confirmation without arithmetic
===================  ===========================================================

Also emits ``coupon-plate`` — every coupon arranged in **bed coordinates** for the
QIDI Q2 (270 × 270 mm origin at front-left), clear of the machine's excluded bed
area ``0x0,11x0,11x16,0x16`` (see
``<checkout>/skills/_shared/references/q2-limits.md``).

Design rules honoured here (see
``<checkout>/skills/_shared/references/fits-and-fasteners.md``):

* **No shrinkage, no compensation and no fudge factor is baked into this geometry.**
  Every dimension is the exact nominal. Compensation belongs to the ``print-qa``
  skill and lives in the slicer/Klipper profile, never in CAD. A coupon with a
  correction already in it cannot measure that correction.
* Bars are distinguished by **geometry, not text** — one dimple for X, two for Y —
  because ``Text()`` in build123d silently yields an empty sketch when no font is
  given (``cad-stack.md`` gotcha 2). Dimples sit near one end; measure at mid-span.

Run it with a Python interpreter in which build123d is installed::

    /path/to/build123d-venv/bin/python \
        <checkout>/skills/_shared/scripts/coupon_plate.py \
        --out-dir <projects>/<flat-name>/qa/coupons

Writes ``<out-dir>/<name>.stl`` (+ ``.step`` unless ``--no-step``) and a
``manifest.json`` recording every nominal dimension, so the measurement record can
cite the nominal it was measured against instead of re-deriving it.

Exit codes (the one `3dp` dictionary): 0 success · 2 bad arguments · 3 build123d unavailable in
this interpreter · 4 an export failed. Every exit prints one JSON object on stdout, so
``3dp qa coupon`` can re-wrap it into a ``3dp/1`` envelope and diagnostics stay on stderr.

**build123d is imported inside ``main()``, not at module scope**, so ``--help`` works under any
interpreter and an interpreter without build123d gets a named, actionable refusal instead of a
``ModuleNotFoundError`` traceback. That matters because this file is also reachable as
``3dp qa coupon``, and a module-scope engine import there would crash unrelated commands.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

def load_build123d():
    """Import build123d into this module's globals, or refuse by naming the interpreter.

    Returns None on success; on failure prints one JSON object on stdout and returns 3, which
    main() passes straight out as the exit code (3 = environment unavailable).
    """
    global Align, Box, BuildPart, BuildSketch, Cylinder, Locations, Mode, Part, Plane, Pos
    global RegularPolygon, extrude, export_step, export_stl
    try:
        from build123d import (Align, Box, BuildPart, BuildSketch, Cylinder, Locations, Mode,
                               Part, Plane, Pos, RegularPolygon, extrude, export_step,
                               export_stl)
    except ImportError as exc:
        json.dump({'status': 'error', 'code': 'build123d_unavailable',
                   'message': f'{sys.executable} cannot import build123d: {exc}',
                   'interpreter': sys.executable,
                   'fix': 'Install build123d in a Python environment, then run this script '
                          'with that environment\'s interpreter, or configure the CAD interpreter '
                          'and use 3dp qa coupon.'},
                  sys.stdout, indent=1)
        sys.stdout.write('\n')
        return 3
    return None

# --------------------------------------------------------------------------- #
# Nominal dimensions. Every number here is an exact design nominal in mm.
# --------------------------------------------------------------------------- #

CUBE_EDGE = 20.0

BAR_LEN = 100.0
BAR_WIDTH = 20.0
BAR_HEIGHT = 5.0
BAR_DIMPLE_D = 3.0
BAR_DIMPLE_DEPTH = 0.6

HOLE_PLATE = (50.0, 28.0, 6.0)          # X, Y, Z
HOLE_DIAMETERS = (4.0, 8.0, 16.0)
HOLE_MARGIN = 5.0                        # material between holes and at the ends

SLOT_PLATE = (46.0, 30.0, 6.0)
SLOT_WIDTHS = (3.0, 6.0, 10.0)
SLOT_LENGTH = 20.0
SLOT_MARGIN = 5.0

HEX_PLATE = (78.0, 30.0, 6.0)   # wide enough that the largest pockets keep >=2 mm of wall
HEX_ACROSS_FLATS = 6.0
HEX_CLEARANCES = (0.00, 0.05, 0.10, 0.20, 0.30, 0.40)   # per side
HEX_PEG_HEIGHT = 10.0

# Bed layout: front-left origin, keeping everything off the excluded corner.
BED_X, BED_Y = 270.0, 270.0
BED_EXCLUDE = (11.0, 16.0)               # excluded rectangle at (0,0)
PLATE_MARGIN = 15.0                      # keep coupons inside the 10 mm bed-mesh inset
PLATE_ORIGIN = (PLATE_MARGIN, PLATE_MARGIN)
PLATE_GAP = 12.0                         # gap between coupons on the plate

STL_TOLERANCE = 0.005                    # linear deflection, mm
STL_ANGULAR_TOLERANCE = 0.1              # radians


# --------------------------------------------------------------------------- #
# Builders — each returns a build123d Part in its own local frame, sitting on
# Z = 0 with its XY centre at the origin (except the plate, see below).
# --------------------------------------------------------------------------- #


def build_cube20() -> Part:
    """20 mm cube. Short-length term of the two-size offset/scale fit."""
    with BuildPart() as bp:
        Box(CUBE_EDGE, CUBE_EDGE, CUBE_EDGE,
            align=(Align.CENTER, Align.CENTER, Align.MIN))
    return bp.part


def _bar(long_axis: str, dimples: int) -> Part:
    """100 x 20 x 5 bar. `dimples` blind dimples near the -X/-Y end identify it."""
    if long_axis == "X":
        size = (BAR_LEN, BAR_WIDTH, BAR_HEIGHT)
    else:
        size = (BAR_WIDTH, BAR_LEN, BAR_HEIGHT)
    with BuildPart() as bp:
        Box(*size, align=(Align.CENTER, Align.CENTER, Align.MIN))
        spacing = 6.0
        first = -(dimples - 1) * spacing / 2.0
        marks = []
        for i in range(dimples):
            offset = first + i * spacing
            if long_axis == "X":
                marks.append((-BAR_LEN / 2 + 10.0, offset, BAR_HEIGHT))
            else:
                marks.append((offset, -BAR_LEN / 2 + 10.0, BAR_HEIGHT))
        with Locations(*marks):
            Cylinder(BAR_DIMPLE_D / 2, BAR_DIMPLE_DEPTH,
                     align=(Align.CENTER, Align.CENTER, Align.MAX),
                     mode=Mode.SUBTRACT)
    return bp.part


def build_bar_x() -> Part:
    """100 mm bar, long axis on X. One dimple."""
    return _bar("X", 1)


def build_bar_y() -> Part:
    """100 mm bar, long axis on Y. Two dimples."""
    return _bar("Y", 2)


def _spread(sizes, margin, span):
    """Left-to-right centres for `sizes` laid out with `margin` of material between
    them, centred inside `span`."""
    used = sum(sizes) + margin * (len(sizes) + 1)
    x = -span / 2.0 + (span - used) / 2.0 + margin
    centres = []
    for s in sizes:
        centres.append(x + s / 2.0)
        x += s + margin
    return centres


def build_hole_plate() -> Part:
    """Plate with Ø4 / Ø8 / Ø16 through holes on one axis."""
    sx, sy, sz = HOLE_PLATE
    centres = _spread(HOLE_DIAMETERS, HOLE_MARGIN, sx)
    with BuildPart() as bp:
        Box(sx, sy, sz, align=(Align.CENTER, Align.CENTER, Align.MIN))
        for dia, cx in zip(HOLE_DIAMETERS, centres):
            with Locations((cx, 0.0, 0.0)):
                Cylinder(dia / 2, sz,
                         align=(Align.CENTER, Align.CENTER, Align.MIN),
                         mode=Mode.SUBTRACT)
    return bp.part


def build_slot_gauge() -> Part:
    """Plate with 3 / 6 / 10 mm through slots (vertical walls, no bridging)."""
    sx, sy, sz = SLOT_PLATE
    centres = _spread(SLOT_WIDTHS, SLOT_MARGIN, sx)
    with BuildPart() as bp:
        Box(sx, sy, sz, align=(Align.CENTER, Align.CENTER, Align.MIN))
        for width, cx in zip(SLOT_WIDTHS, centres):
            with Locations((cx, 0.0, 0.0)):
                Box(width, SLOT_LENGTH, sz,
                    align=(Align.CENTER, Align.CENTER, Align.MIN),
                    mode=Mode.SUBTRACT)
    return bp.part


def build_hex_gauge() -> Part:
    """Six 6 mm across-flats hex pockets at increasing per-side clearance, plus a
    6 mm across-flats peg to try in them. Fit-class confirmation by hand."""
    sx, sy, sz = HEX_PLATE
    pitch = sx / (len(HEX_CLEARANCES) + 1)
    with BuildPart() as bp:
        Box(sx, sy, sz, align=(Align.CENTER, Align.CENTER, Align.MIN))
        for i, clr in enumerate(HEX_CLEARANCES):
            cx = -sx / 2 + pitch * (i + 1)
            af = HEX_ACROSS_FLATS + 2 * clr
            with BuildSketch(Plane.XY.offset(0.0)) as sk:
                with Locations((cx, sy / 2 - 7.0)):
                    # major_radius=False makes `radius` the apothem, i.e. across-flats/2
                    RegularPolygon(radius=af / 2.0, side_count=6, major_radius=False)
            extrude(sk.sketch, amount=sz, mode=Mode.SUBTRACT)
            # Dot code below each pocket: (i+1) dimples in a column = index into
            # HEX_CLEARANCES. 1.0 mm diameter on a 2.0 mm pitch keeps a 1.0 mm wall.
            for j in range(i + 1):
                with Locations((cx, sy / 2 - 11.0 - j * 2.0, sz)):
                    Cylinder(0.5, 0.6, align=(Align.CENTER, Align.CENTER, Align.MAX),
                             mode=Mode.SUBTRACT)
        # The peg, printed alongside at nominal 6 mm across flats
        with BuildSketch(Plane.XY) as peg:
            with Locations((0.0, sy / 2 + 8.0)):
                RegularPolygon(radius=HEX_ACROSS_FLATS / 2.0, side_count=6,
                               major_radius=False)
        extrude(peg.sketch, amount=HEX_PEG_HEIGHT)
    return bp.part


BUILDERS = {
    "cube20": build_cube20,
    "bar_x": build_bar_x,
    "bar_y": build_bar_y,
    "hole_plate": build_hole_plate,
    "slot_gauge": build_slot_gauge,
}

OPTIONAL_BUILDERS = {
    "hex_gauge": build_hex_gauge,
}


def build_plate(coupons: dict[str, Part]) -> tuple[Part, dict]:
    """Arrange the coupons in Q2 bed coordinates, clear of the excluded corner.

    Returns the combined Part and a placement dict {name: (x, y)} of each coupon's
    local origin in bed coordinates.
    """
    order = [n for n in ("bar_x", "bar_y", "hole_plate", "slot_gauge", "hex_gauge",
                         "cube20") if n in coupons]
    ox, oy = PLATE_ORIGIN
    usable_x = BED_X - PLATE_MARGIN
    cursor_x, cursor_y, row_height = ox, oy, 0.0
    placement: dict[str, tuple[float, float]] = {}
    combined = Part()
    for name in order:
        part = coupons[name]
        bb = part.bounding_box()
        if cursor_x > ox and cursor_x + bb.size.X > usable_x:
            # shelf packing: wrap to a new row
            cursor_x = ox
            cursor_y += row_height + PLATE_GAP
            row_height = 0.0
        dx = cursor_x - bb.min.X
        dy = cursor_y - bb.min.Y
        combined += Pos(dx, dy, 0) * part
        placement[name] = (round(dx, 4), round(dy, 4))
        cursor_x += bb.size.X + PLATE_GAP
        row_height = max(row_height, bb.size.Y)
    return combined, placement


def check_bed_fit(part: Part) -> dict:
    """Confirm the arranged plate fits the Q2 bed and misses the excluded corner."""
    bb = part.bounding_box()
    ex_x, ex_y = BED_EXCLUDE
    return {
        "bbox_mm": {
            "xmin": round(bb.min.X, 3), "xmax": round(bb.max.X, 3),
            "ymin": round(bb.min.Y, 3), "ymax": round(bb.max.Y, 3),
            "zmax": round(bb.max.Z, 3),
        },
        "fits_bed": bool(bb.min.X >= PLATE_MARGIN and bb.min.Y >= PLATE_MARGIN
                         and bb.max.X <= BED_X - PLATE_MARGIN
                         and bb.max.Y <= BED_Y - PLATE_MARGIN),
        "clears_excluded_area": bool(bb.min.X >= ex_x or bb.min.Y >= ex_y),
        "excluded_area_mm": {"x": ex_x, "y": ex_y,
                             "note": "bed_exclude_area 0x0,11x0,11x16,0x16"},
    }


# --------------------------------------------------------------------------- #
# Nominals recorded in the manifest, so a measurement can cite them.
# --------------------------------------------------------------------------- #

NOMINALS = {
    "cube20": {"x": CUBE_EDGE, "y": CUBE_EDGE, "z": CUBE_EDGE,
               "measures": "short-length term (L1) of M = s*L + c"},
    "bar_x": {"x": BAR_LEN, "y": BAR_WIDTH, "z": BAR_HEIGHT, "dimples": 1,
              "measures": "long-length term (L2) on X; measure at mid-span"},
    "bar_y": {"x": BAR_WIDTH, "y": BAR_LEN, "z": BAR_HEIGHT, "dimples": 2,
              "measures": "long-length term (L2) on Y; measure at mid-span"},
    "hole_plate": {"x": HOLE_PLATE[0], "y": HOLE_PLATE[1], "z": HOLE_PLATE[2],
                   "hole_diameters": list(HOLE_DIAMETERS),
                   "measures": "hole error: constant per-side vs proportional"},
    "slot_gauge": {"x": SLOT_PLATE[0], "y": SLOT_PLATE[1], "z": SLOT_PLATE[2],
                   "slot_widths": list(SLOT_WIDTHS), "slot_length": SLOT_LENGTH,
                   "measures": "slot width error (differs from hole error)"},
    "hex_gauge": {"x": HEX_PLATE[0], "y": HEX_PLATE[1], "z": HEX_PLATE[2],
                  "across_flats": HEX_ACROSS_FLATS,
                  "per_side_clearances": list(HEX_CLEARANCES),
                  "peg_height": HEX_PEG_HEIGHT,
                  "measures": "fit class by hand; dot count = clearance index"},
}


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(
        description="Generate the print-qa §3.3 calibration coupon set.")
    ap.add_argument("--out-dir", required=True,
                    help="directory to write the STL/STEP files and manifest.json into")
    ap.add_argument("--with-hex", action="store_true",
                    help="also build the 6 mm hex pocket/peg fit gauge")
    ap.add_argument("--no-step", action="store_true",
                    help="skip the STEP exports (STL only)")
    ap.add_argument("--no-plate", action="store_true",
                    help="skip the combined bed-coordinate plate")
    ap.add_argument("--only", default="",
                    help="comma-separated subset of coupon names to build")
    ap.add_argument("--tolerance", type=float, default=STL_TOLERANCE,
                    help=f"STL linear deflection in mm (default {STL_TOLERANCE})")
    args = ap.parse_args(argv)

    builders = dict(BUILDERS)
    if args.with_hex:
        builders.update(OPTIONAL_BUILDERS)
    if args.only:
        wanted = [n.strip() for n in args.only.split(",") if n.strip()]
        unknown = [n for n in wanted
                   if n not in BUILDERS and n not in OPTIONAL_BUILDERS]
        if unknown:
            known = sorted({**BUILDERS, **OPTIONAL_BUILDERS})
            json.dump({'status': 'error', 'code': 'unknown_coupon',
                       'message': f"unknown coupon(s): {', '.join(unknown)}; known: "
                                  f"{', '.join(known)}",
                       'unknown': unknown, 'known': known},
                      sys.stdout, indent=1)
            sys.stdout.write('\n')
            return 2
        merged = {**BUILDERS, **OPTIONAL_BUILDERS}
        builders = {n: merged[n] for n in wanted}

    # Only now, after --help and after every argument has been checked, is an engine needed.
    # A bad argument must fail the same way whether or not build123d is installed.
    refusal = load_build123d()
    if refusal is not None:
        return refusal

    out = Path(args.out_dir).expanduser().resolve()
    out.mkdir(parents=True, exist_ok=True)

    coupons: dict[str, Part] = {}
    for name, fn in builders.items():
        coupons[name] = fn()

    to_export = dict(coupons)
    plate_info = None
    if not args.no_plate and len(coupons) > 1:
        plate, placement = build_plate(coupons)
        to_export["coupon-plate"] = plate
        plate_info = {"placement_bed_mm": placement, **check_bed_fit(plate)}

    manifest = {
        "schema": "3dp/coupon-set/1",
        "generator": "skills/_shared/scripts/coupon_plate.py",
        "source": "private historical print-qa reference",
        "units": "mm",
        "compensation_baked_in": False,
        "note": ("Exact nominals only. Shrinkage and machine compensation belong to "
                 "the print-qa calibration record, never to this geometry."),
        "stl_tolerance_mm": args.tolerance,
        "stl_angular_tolerance_rad": STL_ANGULAR_TOLERANCE,
        "coupons": {},
    }
    if plate_info:
        manifest["plate"] = plate_info

    for name, part in to_export.items():
        bb = part.bounding_box()
        entry = {
            "volume_mm3": round(part.volume, 4),
            "bbox_mm": [round(bb.size.X, 4), round(bb.size.Y, 4), round(bb.size.Z, 4)],
            "nominals": NOMINALS.get(name, {}),
            "files": {},
        }
        stl_path = out / f"{name}.stl"
        ok = export_stl(part, str(stl_path), tolerance=args.tolerance,
                        angular_tolerance=STL_ANGULAR_TOLERANCE)
        if not ok or not stl_path.exists():
            json.dump({'status': 'error', 'code': 'export_failed',
                       'message': f'STL export failed for {name} at {stl_path}',
                       'coupon': name, 'format': 'stl', 'path': str(stl_path)},
                      sys.stdout, indent=1)
            sys.stdout.write('\n')
            return 4
        entry["files"]["stl"] = {"path": str(stl_path),
                                 "bytes": stl_path.stat().st_size,
                                 "sha256": _sha256(stl_path)}
        if not args.no_step:
            step_path = out / f"{name}.step"
            if not export_step(part, str(step_path)) or not step_path.exists():
                json.dump({'status': 'error', 'code': 'export_failed',
                           'message': f'STEP export failed for {name} at {step_path}',
                           'coupon': name, 'format': 'step', 'path': str(step_path)},
                          sys.stdout, indent=1)
                sys.stdout.write('\n')
                return 4
            entry["files"]["step"] = {"path": str(step_path),
                                      "bytes": step_path.stat().st_size,
                                      "sha256": _sha256(step_path)}
        manifest["coupons"][name] = entry

    manifest_path = out / "manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(manifest, indent=2))
    print(f"\nwrote {len(to_export)} coupon(s) to {out}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
