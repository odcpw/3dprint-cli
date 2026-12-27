#!/usr/bin/env python
"""coupons.py - one calibration coupon plate for the QIDI Q2 (PLA, 0.4 mm nozzle).

Run with a Python interpreter containing build123d:

  coupons.py --out-dir DIR [--name coupons-v1]

Writes DIR/<name>.stl (one object, nine base tabs, plate <= 150 x 150 mm) and
DIR/coupons.json describing every feature's plate position, nominal value and
what it measures, so photos of the printed plate can be scored feature by feature.
Every tab is 1.2 mm thick and carries a 7-segment embossed label (no font needed).

Coupons (plate mm, origin = plate corner, z up from the bed):
  1   overhang ladder      fins 30..70 deg from vertical, 15 long, 8 tall, 2 thick
  2   bridge ladder        spans 5..40 mm, 3 wide, on 3x3x8 pillars
  3A-C support-tip scar    2 mm roof on 8 mm pillars, pins of tip 0.4..1.2 stopping
                           0.08 / 0.16 / 0.24 below the roof
  4   tip hold ladder      12 mm cantilevers, one pin (0.6..1.2) under the free end
  5A  web comb             free walls 0.42..1.26 thick, 10 tall, 8 long
  5B  gap comb             1.2 mm walls with 0.3..1.5 gaps
  6   stringing posts      6 mm posts, 20 tall, edge gaps 5..40 mm
Nothing here contacts a printer; the file is a CAD source only.
"""
import argparse
import json
import math
from pathlib import Path

from build123d import Box, Compound, Cone, Cylinder, Plane, Polygon, Pos, export_stl, extrude

T = 1.2          # tab thickness
EMB = 0.4        # label emboss height
SEG_T = 0.7      # 7-segment stroke
GLYPH_W, GLYPH_H, GLYPH_PITCH = 3.0, 5.0, 4.0
SEGMENTS = {'0': 'abcdef', '1': 'bc', '2': 'abged', '3': 'abgcd', '4': 'fgbc', '5': 'afgcd',
            '6': 'afgedc', '7': 'abc', '8': 'abcdefg', '9': 'abcfgd', 'A': 'abcefg',
            'B': 'fgecd', 'C': 'afed'}


def box(x0, y0, z0, dx, dy, dz):
    return Pos(x0 + dx / 2, y0 + dy / 2, z0 + dz / 2) * Box(dx, dy, dz)


def cyl(cx, cy, z0, d, h):
    return Pos(cx, cy, z0 + h / 2) * Cylinder(d / 2, h)


def cone(cx, cy, z0, d_bottom, d_top, h):
    return Pos(cx, cy, z0 + h / 2) * Cone(d_bottom / 2, d_top / 2, h)


def place(shape, x0, y0, z0):
    """Translate so the bounding-box minimum lands on (x0, y0, z0)."""
    lo = shape.bounding_box().min
    return Pos(x0 - lo.X, y0 - lo.Y, z0 - lo.Z) * shape


def label(text, x0, y0):
    """Embossed 7-segment characters, GLYPH_W x GLYPH_H each, on top of a tab."""
    solids = []
    w, h, t = GLYPH_W, GLYPH_H, SEG_T
    for i, ch in enumerate(text):
        x = x0 + i * GLYPH_PITCH
        seg = {'a': (x, y0 + h - t, w, t), 'b': (x + w - t, y0 + h / 2, t, h / 2),
               'c': (x + w - t, y0, t, h / 2), 'd': (x, y0, w, t), 'e': (x, y0, t, h / 2),
               'f': (x, y0 + h / 2, t, h / 2), 'g': (x, y0 + h / 2 - t / 2, w, t)}
        for s in SEGMENTS[ch]:
            sx, sy, sw, sh = seg[s]
            solids.append(box(sx, sy, T, sw, sh, EMB))
    return solids


def pin(cx, cy, top, tip_d, tip_h=1.0, stem_d=1.6, base_d=5.0, base_h=0.6, taper_deg=45.0):
    """Free-standing support pin: base disc, stem, 45 deg cone, tip cylinder ending at `top`."""
    cone_h = (stem_d - tip_d) / 2 / math.tan(math.radians(taper_deg))
    stem_h = top - T - base_h - cone_h - tip_h
    assert stem_h > 0.5, (tip_d, stem_h)
    z = T
    parts = [cyl(cx, cy, z, base_d, base_h)]
    z += base_h
    parts.append(cyl(cx, cy, z, stem_d, stem_h))
    z += stem_h
    parts.append(cone(cx, cy, z, stem_d, tip_d, cone_h))
    z += cone_h
    parts.append(cyl(cx, cy, z, tip_d, tip_h))
    return parts


def fin(angle_deg, thick=2.0, tall=8.0, long=15.0):
    """Slab leaning +x by angle_deg from vertical: perpendicular thickness `thick`, vertical height `tall`."""
    a = math.radians(angle_deg)
    w, s = thick / math.cos(a), tall * math.tan(a)
    prism = extrude(Plane.XZ * Polygon((0, 0), (w, 0), (w + s, tall), (s, tall), align=None), amount=long)
    return prism, w, s


class Plate:
    def __init__(self):
        self.solids, self.features, self.tabs = [], [], []

    def tab(self, cid, x, y, w, h, text, lx, ly):
        self.tabs.append({'coupon': cid, 'x': x, 'y': y, 'w': w, 'h': h, 'label': text})
        self.solids.append(box(x, y, 0, w, h, T))
        self.solids.extend(label(text, x + lx, y + ly))

    def feature(self, **kw):
        self.features.append(kw)


def build():
    P = Plate()
    fx, fy = 0, 0
    # 1 overhang ladder ------------------------------------------------------
    x, y = 0, 0
    P.tab('1', x, y, 35, 142, '1', 2, 2)
    for i, ang in enumerate((30, 40, 45, 50, 55, 60, 65, 70)):
        fy = y + 9 + 16.5 * i
        prism, w, s = fin(ang)
        P.solids.append(place(prism, x + 4, fy, T))
        P.feature(id=f'1-{ang}', coupon='1', kind='overhang_fin', nominal=ang, unit='deg_from_vertical',
                  position_mm={'x': x + 4, 'y': fy, 'z': T}, footprint_mm={'w': round(w + s, 2), 'h': 15},
                  measures='underside surface at this angle prints without sag or curl (lean +x)',
                  scores=['clean', 'sagged', 'broke'])
    # 2 bridge ladder --------------------------------------------------------
    x, y = 38, 0
    P.tab('2', x, y, 52, 40, '2', 40, 3)
    for i, span in enumerate((5, 10, 15, 20, 30, 40)):
        by = y + 3 + 6 * i
        P.solids += [box(x + 3, by, T, 3, 3, 8), box(x + 6 + span, by, T, 3, 3, 8),
                     box(x + 3, by, T + 8, span + 6, 3, 2)]
        P.feature(id=f'2-{span}', coupon='2', kind='bridge', nominal=span, unit='mm_span',
                  position_mm={'x': x + 6, 'y': by, 'z': T + 8}, footprint_mm={'w': span + 6, 'h': 3},
                  measures='2 mm deck bridges this span between 3x3 pillars without sag or dropped strands',
                  scores=['clean', 'sagged', 'broke', 'strung'])
    # 3A-C support-tip scar ladders ----------------------------------------
    for j, gap in enumerate((0.08, 0.16, 0.24)):
        cid = '3' + 'ABC'[j]
        x, y = 99, 17 * j
        P.tab(cid, x, y, 49, 14, cid, 40, 4)
        P.solids += [box(x + 3, y + 3, T, 3, 8, 8), box(x + 36, y + 3, T, 3, 8, 8),
                     box(x + 3, y + 3, T + 8, 36, 8, 2)]
        for i, tip in enumerate((0.4, 0.6, 0.8, 1.0, 1.2)):
            px = x + 9 + 6 * i
            P.solids += pin(px, y + 7, T + 8 - gap, tip)
            P.feature(id=f'{cid}-{tip}', coupon=cid, kind='support_tip', nominal=tip, unit='mm_tip_diameter',
                      gap_mm=gap, position_mm={'x': px, 'y': y + 7, 'z': T + 8 - gap},
                      measures=f'tip {tip} mm prints to full height; roof {gap} mm above it releases clean, scars, or breaks',
                      scores=['clean', 'scarred', 'broke', 'tip_missing', 'fused'])
    # 4 tip hold ladder ------------------------------------------------------
    x, y = 38, 86
    P.tab('4', x, y, 24, 34, '4', 3, 27)
    for i, tip in enumerate((0.6, 0.8, 1.0, 1.2)):
        yc = y + 5 + 6.5 * i
        P.solids += [box(x + 3, yc - 1.5, T, 3, 3, 8), box(x + 3, yc - 1.5, T + 8, 15, 3, 2)]
        P.solids += pin(x + 16.5, yc, T + 8 - 0.16, tip)
        P.feature(id=f'4-{tip}', coupon='4', kind='cantilever_on_pin', nominal=tip, unit='mm_tip_diameter',
                  gap_mm=0.16, position_mm={'x': x + 16.5, 'y': yc, 'z': T + 8 - 0.16},
                  measures='a single pin of this tip holds a 12 mm cantilever level (arm leans +x)',
                  scores=['clean', 'sagged', 'scarred', 'broke'])
    # 5A web comb ------------------------------------------------------------
    x, y = 65, 86
    P.tab('5A', x, y, 27, 20, '5A', 3, 13)
    wx = x + 3
    for web in (0.42, 0.6, 0.84, 0.9, 1.0, 1.26):
        P.solids.append(box(wx, y + 3, T, web, 8, 10))
        P.feature(id=f'5A-{web}', coupon='5A', kind='web', nominal=web, unit='mm_wall_thickness',
                  position_mm={'x': round(wx, 3), 'y': y + 3, 'z': T},
                  measures='free wall of this thickness prints as a continuous 10 mm wall',
                  scores=['clean', 'wall_missing', 'gappy', 'broke'])
        wx += web + 3
    # 5B gap comb ------------------------------------------------------------
    x, y = 65, 109
    P.tab('5B', x, y, 21, 20, '5B', 3, 13)
    gx = x + 3
    P.solids.append(box(gx, y + 3, T, 1.2, 8, 10))
    gx += 1.2
    for gap in (0.3, 0.5, 0.8, 1.0, 1.2, 1.5):
        P.feature(id=f'5B-{gap}', coupon='5B', kind='gap', nominal=gap, unit='mm_gap',
                  position_mm={'x': round(gx, 3), 'y': y + 3, 'z': T},
                  measures='slot of this width between 1.2 mm walls stays open, string-free, unfused',
                  scores=['clean', 'strung', 'fused', 'partly_open'])
        gx += gap
        P.solids.append(box(gx, y + 3, T, 1.2, 8, 10))
        gx += 1.2
    # 6 stringing posts ------------------------------------------------------
    x, y = 38, 43
    P.tab('6', x, y, 58, 40, '6', 52, 3)
    for i, gap in enumerate((5, 10, 20, 40)):
        yc = y + 6 + 9 * i
        P.solids += [cyl(x + 5, yc, T, 6, 20), cyl(x + 11 + gap, yc, T, 6, 20)]
        P.feature(id=f'6-{gap}', coupon='6', kind='string_pair', nominal=gap, unit='mm_edge_gap',
                  position_mm={'x': x + 5, 'y': yc, 'z': T}, footprint_mm={'w': gap + 12, 'h': 6},
                  measures='travel across this gap between 6 mm posts leaves no strings or blobs',
                  scores=['clean', 'strung', 'blobbed'])
    return P


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument('--out-dir', required=True)
    ap.add_argument('--name', default='coupons-v1')
    ap.add_argument('--tolerance', type=float, default=0.01)
    args = ap.parse_args()
    out = Path(args.out_dir)
    out.mkdir(parents=True, exist_ok=True)

    P = build()
    part = P.solids[0]
    for s in P.solids[1:]:
        part = part + s
    bb = part.bounding_box()
    size = (round(bb.size.X, 3), round(bb.size.Y, 3), round(bb.size.Z, 3))
    assert size[0] <= 150 and size[1] <= 150, size
    stl = out / f'{args.name}.stl'
    export_stl(part, str(stl), tolerance=args.tolerance, angular_tolerance=0.1)
    doc = {
        'schema': 'coupon-plate/1', 'printer': 'q2', 'material': 'pla_generic', 'nozzle_mm': 0.4,
        'generator': 'kernel/mesh/coupons.py', 'stl': stl.name,
        'plate_mm': {'x': size[0], 'y': size[1], 'z': size[2]}, 'tab_thickness_mm': T,
        'coordinates': 'plate corner = (0,0); slicers centre the plate on the bed, so score by tab label, not bed position',
        'volume_mm3': round(part.volume, 1), 'solids': len(part.solids()),
        'score_vocabulary': ['clean', 'scarred', 'broke', 'sagged', 'strung', 'fused', 'blobbed',
                             'tip_missing', 'wall_missing', 'gappy', 'partly_open'],
        'tabs': P.tabs, 'features': P.features,
        'measured': False, 'note': 'Nominal geometry only. No value here is measured until the plate is printed and scored.',
    }
    (out / 'coupons.json').write_text(json.dumps(doc, indent=2) + '\n')
    print(json.dumps({'stl': str(stl), 'json': str(out / 'coupons.json'), 'plate_mm': size,
                      'solids': len(part.solids()), 'features': len(P.features), 'volume_mm3': round(part.volume, 1)}))


if __name__ == '__main__':
    main()
