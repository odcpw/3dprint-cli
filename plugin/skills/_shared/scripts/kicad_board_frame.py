#!/usr/bin/env python3
"""Draw a closed Edge.Cuts board frame (and optional mounting holes) on a
KiCad 10 .kicad_pcb, headlessly, using the system pcbnew SWIG bindings.

Interpreter
-----------
MUST be run with `/usr/bin/python3` (the system interpreter that owns
`/usr/lib/python3.14/site-packages/pcbnew.py`).  A uv/venv interpreter will not
find the bindings.  Importing pcbnew writes wxWidgets assertion noise to
STDERR; stdout is pure JSON, so always read stdout and ignore stderr:

    /usr/bin/python3 kicad_board_frame.py BOARD.kicad_pcb --width 60 --height 40 2>/dev/null

Coordinate convention
---------------------
KiCad internal PCB coordinates are X-right / Y-DOWN, in nanometres.  This
script places the frame's TOP-LEFT corner at `--place-at X,Y` (mm, default
100,100) and spans `--width` to the right and `--height` downward.  "Lower
left" therefore means (x0, y0 + height) internally, which is what a human sees
as the bottom-left corner of the board.

Idempotence
-----------
The script refuses to draw a second outline: if any graphic already sits on
Edge.Cuts it exits 2 with {"status": "refused", ...} and changes nothing.
`--replace` deletes the existing Edge.Cuts graphics (and, with
`--mounting-holes`, any mounting-hole footprints this script previously added,
identified by their `kbf_MountingHole_*` footprint name) and redraws.

Exit codes
----------
0  wrote the board (or --dry-run succeeded)
2  refused: an Edge.Cuts outline already exists (use --replace)
3  bad arguments / geometry
4  pcbnew unavailable or the board could not be loaded/saved
"""

from __future__ import annotations

import argparse
import json
import math
import os
import sys
from typing import NoReturn

SQ = math.sqrt(0.5)  # cos(45 deg)

# Footprint name stamped on every mounting hole this script creates, so
# --replace can find and remove exactly its own holes.  Deliberately has NO
# "<library>:" nickname — see the SetFPIDAsString call below.
MH_FP_PREFIX = "kbf_MountingHole_"
MH_FP_NAME = MH_FP_PREFIX + "{d:g}mm"


def _patch_swig_iterators(pcbnew) -> bool:
    """KiCad 10.0.6 ships a SWIG wrapper written for Python 2 iterator protocol:
    `pcbnew.py` implements every list accessor as `list(self.Drawings())`, and
    that list() path calls `it.next()`, which Python 3 removed in favour of
    `__next__`.  Under /usr/bin/python3 == 3.14 this makes GetDrawings(),
    GetFootprints(), GetTracks() and friends raise

        AttributeError: 'SwigPyIterator' object has no attribute 'next'

    Aliasing next -> __next__ on the SwigPyIterator class fixes all of them.
    Returns True if the shim was needed.  Every pcbnew snippet in the
    kicad-board skill must do this before touching a list accessor.
    """
    try:
        it = pcbnew.BOARD().Drawings().iterator()
    except Exception:
        return False
    cls = type(it)
    if hasattr(cls, "next"):
        return False
    cls.next = cls.__next__
    return True


def die(code: int, status: str, message: str, **extra) -> NoReturn:
    json.dump({"status": status, "message": message, **extra}, sys.stdout, indent=1)
    sys.stdout.write("\n")
    sys.exit(code)


def parse_args(argv=None) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        prog="kicad_board_frame.py",
        description="Draw a closed Edge.Cuts outline + aux origin (+ optional mounting holes) headlessly.",
    )
    p.add_argument("pcb", help="path to an existing .kicad_pcb")
    p.add_argument("--width", type=float, required=True, help="board width in mm (X)")
    p.add_argument("--height", type=float, required=True, help="board height in mm (Y)")
    p.add_argument("--radius", type=float, default=0.0,
                   help="corner radius in mm (0 = square corners, default 0)")
    p.add_argument("--place-at", default="100,100", metavar="X,Y",
                   help="mm position of the frame's TOP-LEFT corner on the sheet (default 100,100)")
    p.add_argument("--origin", default="lower-left",
                   choices=["lower-left", "lower-right", "upper-left", "upper-right", "center", "none"],
                   help="where to put the aux (drill/place) origin (default lower-left)")
    p.add_argument("--grid-origin", default="match", choices=["match", "keep"],
                   help="also move the grid origin to the aux origin (default match)")
    p.add_argument("--line-width", type=float, default=0.1,
                   help="Edge.Cuts line width in mm (default 0.1)")
    p.add_argument("--mounting-holes", default="none", choices=["none", "corners"],
                   help="add NPTH/PTH mounting holes (default none)")
    p.add_argument("--hole-diameter", type=float, default=3.2,
                   help="mounting-hole drill diameter in mm (default 3.2, = M3 clearance)")
    p.add_argument("--hole-inset", type=float, default=None,
                   help="mm from each board edge to the hole centre "
                        "(default max(5.0, radius + hole_diameter/2 + 1.0))")
    p.add_argument("--hole-pad", type=float, default=0.0,
                   help="annular pad diameter in mm; >0 makes the holes PTH with a pad, "
                        "0 (default) makes them NPTH")
    p.add_argument("--replace", action="store_true",
                   help="delete the existing Edge.Cuts graphics (and this script's own mounting "
                        "holes) and redraw instead of refusing")
    p.add_argument("--dry-run", action="store_true", help="compute and report, write nothing")
    return p.parse_args(argv)


def main(argv=None) -> int:
    a = parse_args(argv)

    pcb_path = os.path.abspath(a.pcb)
    if not os.path.isfile(pcb_path):
        die(3, "error", f"no such board file: {pcb_path}")
    if a.width <= 0 or a.height <= 0:
        die(3, "error", "width and height must be > 0")
    if a.radius < 0:
        die(3, "error", "radius must be >= 0")
    if a.radius * 2 > min(a.width, a.height):
        die(3, "error",
            f"radius {a.radius} mm does not fit: 2*radius must be <= min(width, height) "
            f"= {min(a.width, a.height)} mm")
    try:
        px, py = (float(v) for v in a.place_at.split(","))
    except Exception:
        die(3, "error", f"--place-at must be 'X,Y' in mm, got {a.place_at!r}")

    # Validate hole arguments before touching the board, so a bad call fails
    # fast and identically in --dry-run and for real.
    hole_inset = None
    if a.mounting_holes != "none":
        if a.hole_diameter <= 0:
            die(3, "error", "--hole-diameter must be > 0")
        if a.hole_pad and a.hole_pad <= a.hole_diameter:
            die(3, "error", "--hole-pad must be larger than --hole-diameter (it is the outer "
                            "annular-ring diameter, not the drill)")
        hole_inset = a.hole_inset
        if hole_inset is None:
            hole_inset = max(5.0, a.radius + a.hole_diameter / 2.0 + 1.0)
        if hole_inset * 2 > min(a.width, a.height):
            die(3, "error",
                f"hole inset {hole_inset} mm does not fit in a {a.width}x{a.height} mm board")

    try:
        import pcbnew  # noqa: PLC0415  (import is deliberately late: it prints to stderr)
    except Exception as exc:  # pragma: no cover - environment failure
        die(4, "error", f"cannot import pcbnew: {exc}. Run this with /usr/bin/python3.")

    swig_shim_applied = _patch_swig_iterators(pcbnew)

    mm = pcbnew.FromMM  # mm (float) -> internal nanometres (int)

    def V(x_mm: float, y_mm: float):
        return pcbnew.VECTOR2I(mm(x_mm), mm(y_mm))

    try:
        board = pcbnew.LoadBoard(pcb_path)
    except Exception as exc:
        die(4, "error", f"LoadBoard failed for {pcb_path}: {exc}")

    # ---------------------------------------------------------------- idempotence
    existing_edge = [d for d in board.GetDrawings() if d.GetLayer() == pcbnew.Edge_Cuts]
    existing_mh = [f for f in board.GetFootprints()
                   if f.GetFPIDAsString().startswith(MH_FP_PREFIX)]
    if existing_edge and not a.replace:
        die(2, "refused",
            f"{len(existing_edge)} graphic(s) already on Edge.Cuts; refusing to add a second "
            f"outline. Re-run with --replace to redraw.",
            board=pcb_path, existing_edge_cuts_items=len(existing_edge),
            existing_script_mounting_holes=len(existing_mh))

    removed = {"edge_cuts": 0, "mounting_holes": 0}
    if a.replace:
        for d in existing_edge:
            board.Remove(d)
            removed["edge_cuts"] += 1
        if a.mounting_holes != "none":
            for f in existing_mh:
                board.Remove(f)
                removed["mounting_holes"] += 1

    # ---------------------------------------------------------------- geometry
    x0, y0 = px, py                      # top-left  (Y grows downward)
    x1, y1 = px + a.width, py + a.height  # bottom-right
    r = a.radius

    segments: list[tuple[tuple[float, float], tuple[float, float]]] = []
    arcs: list[tuple[tuple[float, float], tuple[float, float], tuple[float, float]]] = []

    if r == 0:
        segments = [
            ((x0, y0), (x1, y0)),   # top
            ((x1, y0), (x1, y1)),   # right
            ((x1, y1), (x0, y1)),   # bottom
            ((x0, y1), (x0, y0)),   # left
        ]
    else:
        segments = [
            ((x0 + r, y0), (x1 - r, y0)),   # top
            ((x1, y0 + r), (x1, y1 - r)),   # right
            ((x1 - r, y1), (x0 + r, y1)),   # bottom
            ((x0, y1 - r), (x0, y0 + r)),   # left
        ]
        # (centre, start, end) per corner, walking clockwise on screen
        corners = [
            ((x1 - r, y0 + r), (x1 - r, y0), (x1, y0 + r), (+1, -1)),  # top-right
            ((x1 - r, y1 - r), (x1, y1 - r), (x1 - r, y1), (+1, +1)),  # bottom-right
            ((x0 + r, y1 - r), (x0 + r, y1), (x0, y1 - r), (-1, +1)),  # bottom-left
            ((x0 + r, y0 + r), (x0, y0 + r), (x0 + r, y0), (-1, -1)),  # top-left
        ]
        for (cx, cy), start, end, (sx, sy) in corners:
            mid = (cx + sx * r * SQ, cy + sy * r * SQ)
            arcs.append((start, mid, end))

    lw = mm(a.line_width)
    made_segments = 0
    for s, e in segments:
        sh = pcbnew.PCB_SHAPE(board)
        sh.SetShape(pcbnew.SHAPE_T_SEGMENT)
        sh.SetLayer(pcbnew.Edge_Cuts)
        sh.SetWidth(lw)
        sh.SetStart(V(*s))
        sh.SetEnd(V(*e))
        board.Add(sh)
        made_segments += 1

    made_arcs = 0
    for s, m_, e in arcs:
        sh = pcbnew.PCB_SHAPE(board)
        sh.SetShape(pcbnew.SHAPE_T_ARC)
        sh.SetLayer(pcbnew.Edge_Cuts)
        sh.SetWidth(lw)
        sh.SetArcGeometry(V(*s), V(*m_), V(*e))
        board.Add(sh)
        made_arcs += 1

    # ---------------------------------------------------------------- origin
    origin_xy = {
        "lower-left":  (x0, y1),
        "lower-right": (x1, y1),
        "upper-left":  (x0, y0),
        "upper-right": (x1, y0),
        "center":      (x0 + a.width / 2.0, y0 + a.height / 2.0),
    }.get(a.origin)

    ds = board.GetDesignSettings()
    if origin_xy is not None:
        ds.SetAuxOrigin(V(*origin_xy))
        if a.grid_origin == "match":
            ds.SetGridOrigin(V(*origin_xy))

    def rel(x_mm: float, y_mm: float) -> dict:
        """Report a point in both sheet mm and mm relative to the aux origin,
        with Y flipped so 'up' is positive — the convention kicad-cli's
        --drill-origin and every downstream CAD tool expect."""
        out = {"sheet_mm": [round(x_mm, 6), round(y_mm, 6)]}
        if origin_xy is not None:
            out["origin_mm"] = [round(x_mm - origin_xy[0], 6),
                                round(-(y_mm - origin_xy[1]), 6)]
        return out

    # ---------------------------------------------------------------- holes
    holes: list[dict] = []
    if a.mounting_holes == "corners":
        inset = hole_inset
        pad_dia = a.hole_pad if a.hole_pad > 0 else a.hole_diameter
        crtyd_dia = pad_dia + 0.5

        centres = [
            (x0 + inset, y0 + inset),
            (x1 - inset, y0 + inset),
            (x1 - inset, y1 - inset),
            (x0 + inset, y1 - inset),
        ]
        for i, (hx, hy) in enumerate(centres, start=1):
            fp = pcbnew.FOOTPRINT(board)
            # No library nickname, and FP_BOARD_ONLY: without both, DRC emits
            # "The current configuration does not include the footprint library
            # '<nick>'" for every hole, and schematic-parity treats them as
            # unplaced components.
            fp.SetFPIDAsString(MH_FP_NAME.format(d=a.hole_diameter))
            fp.SetPosition(V(hx, hy))
            fp.SetReference(f"MH{i}")
            fp.SetValue(MH_FP_NAME.format(d=a.hole_diameter))
            fp.SetAttributes(pcbnew.FP_THROUGH_HOLE | pcbnew.FP_BOARD_ONLY
                             | pcbnew.FP_EXCLUDE_FROM_BOM
                             | pcbnew.FP_EXCLUDE_FROM_POS_FILES)
            for fld in (fp.Reference(), fp.Value()):
                fld.SetVisible(False)

            pad = pcbnew.PAD(fp)
            if a.hole_pad > 0:
                pad.SetAttribute(pcbnew.PAD_ATTRIB_PTH)
                pad.SetLayerSet(pad.PTHMask())
            else:
                pad.SetAttribute(pcbnew.PAD_ATTRIB_NPTH)
                pad.SetLayerSet(pad.UnplatedHoleMask())
            pad.SetShape(pcbnew.PAD_SHAPE_CIRCLE)
            pad.SetSize(pcbnew.VECTOR2I(mm(pad_dia), mm(pad_dia)))
            pad.SetDrillShape(pcbnew.PAD_DRILL_SHAPE_CIRCLE)
            pad.SetDrillSize(pcbnew.VECTOR2I(mm(a.hole_diameter), mm(a.hole_diameter)))
            pad.SetNumber("" if a.hole_pad <= 0 else "1")
            pad.SetPosition(V(hx, hy))
            pad.SetFPRelativePosition(pcbnew.VECTOR2I(0, 0))
            fp.Add(pad)

            # A courtyard keeps DRC's courtyard tests quiet without needing a library.
            for layer in (pcbnew.F_CrtYd, pcbnew.B_CrtYd):
                cy = pcbnew.PCB_SHAPE(fp)
                cy.SetShape(pcbnew.SHAPE_T_CIRCLE)
                cy.SetLayer(layer)
                cy.SetWidth(mm(0.05))
                cy.SetFilled(False)
                cy.SetCenter(V(hx, hy))
                cy.SetEnd(V(hx + crtyd_dia / 2.0, hy))
                fp.Add(cy)

            board.Add(fp)
            holes.append({
                "ref": f"MH{i}",
                "drill_mm": a.hole_diameter,
                "pad_mm": pad_dia,
                "plating": "PTH" if a.hole_pad > 0 else "NPTH",
                **rel(hx, hy),
            })

    # ---------------------------------------------------------------- save
    summary = {
        "status": "ok",
        "board": pcb_path,
        "pcbnew_version": pcbnew.GetBuildVersion(),
        "swig_iterator_shim_applied": swig_shim_applied,
        "dry_run": bool(a.dry_run),
        "replaced": removed if a.replace else None,
        "outline": {
            "width_mm": a.width,
            "height_mm": a.height,
            "corner_radius_mm": r,
            "line_width_mm": a.line_width,
            "segments": made_segments,
            "arcs": made_arcs,
            "closed": True,
            "top_left": rel(x0, y0),
            "bottom_right": rel(x1, y1),
        },
        "origin": {
            "mode": a.origin,
            "aux_origin": rel(*origin_xy) if origin_xy else None,
            "grid_origin_follows_aux": a.grid_origin == "match" and origin_xy is not None,
        },
        "mounting_holes": holes,
    }

    if a.dry_run:
        json.dump(summary, sys.stdout, indent=1)
        sys.stdout.write("\n")
        return 0

    try:
        pcbnew.SaveBoard(pcb_path, board)
    except Exception as exc:
        die(4, "error", f"SaveBoard failed for {pcb_path}: {exc}")

    # Read back what KiCad actually persisted, so the caller never has to trust
    # the in-memory numbers.
    try:
        rb = pcbnew.LoadBoard(pcb_path)
        rb_edge = [d for d in rb.GetDrawings() if d.GetLayer() == pcbnew.Edge_Cuts]
        aux = rb.GetDesignSettings().GetAuxOrigin()
        bb = rb.GetBoardEdgesBoundingBox()
        summary["verified_after_save"] = {
            "edge_cuts_items": len(rb_edge),
            "aux_origin_sheet_mm": [round(pcbnew.ToMM(aux.x), 6), round(pcbnew.ToMM(aux.y), 6)],
            "board_bbox_mm": {
                "width": round(pcbnew.ToMM(bb.GetWidth()), 6),
                "height": round(pcbnew.ToMM(bb.GetHeight()), 6),
            },
            "footprints": rb.GetFootprints().GetCount()
            if hasattr(rb.GetFootprints(), "GetCount") else len(list(rb.GetFootprints())),
        }
    except Exception as exc:  # pragma: no cover
        summary["verified_after_save"] = {"error": str(exc)}

    json.dump(summary, sys.stdout, indent=1)
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
