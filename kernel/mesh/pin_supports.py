#!/usr/bin/env python
"""pin_supports.py - explicit modelled pin supports for sculptures.

Replaces slicer tree supports on figurines with agent-placed pins that are
exported as a SECOND OBJECT of a plain core-spec 3MF (slicer supports off).

  suggest --mesh M.stl --min-z 5 --out candidates.json
      Cluster downward-facing local-minimum points (face normal nz < -0.7, z a
      local minimum within ~3 mm, above --min-z) into candidate contact sites.

  build --mesh M.stl --contacts contacts.json --tip 0.8 --tip-height 1.0
        --gap 0.16 --taper-deg 45 --stem 1.2 --base-diam 6 --base-height 0.6
        --out-stl supports.stl --out-3mf combined.3mf --report report.json
        [--exclude-box x0,y0,z0,x1,y1,z1 ...] [--bed-centre 135,135]
      contacts.json = list of {x, y, z?, tip?, gap?, gap_bottom?, base_diam?,
      candidate_z?, name?, stand?: "auto" | "vertical" | [xs, ys]}. Missing z:
      vertical ray from the bed at (x,y),
      first downward-facing hit above the bed band (z > 0.3). Every pin top
      sits `gap` below its contact. A pin stands on the bed, or - when the
      model lies under the contact - on the highest upward-facing model
      surface, its base disc `gap_bottom` above the surface maximum inside
      the disc footprint (slice with ENSURE_ON_BED=0 so the slicer keeps that
      z; the disc shrinks until the surface drop under it is
      <= --max-base-drop). When the vertical column is blocked or crosses an
      exclude box, stand "auto" searches rings around the contact for a stand
      whose column is clear and reaches the contact with a --arm-angle leaning
      arm (bed stands preferred, then low floors, then short reach). Exclude
      boxes apply to the contact AND the whole pin body.
      Overlapping pins are unioned; pins whose z ranges leave an empty-layer
      gap are reported (QIDI/Bambu refuse such an object as levitating, which
      is also why --bed-anchor is off by default; --bed-mast adds a coin +
      column beside the model up to the lowest pin base instead, giving the
      object a filled first layer). The 3MF is refused if any pin
      penetrates the model. --bed-centre gives BOTH build items the same
      translation (slicer CLIs with arrange off need objects inside the bed).

  pack --mesh M.stl --supports supports.stl --out-3mf combined.3mf [--bed-centre X,Y] [--report report.json]
      Re-write the 3MF without rebuilding the pins.

Interpreter: a Python environment containing build123d, trimesh and scipy.
The implementation does not require rtree, embree, open3d or shapely,
so ray casting and distances are done here with numpy + a KD-tree:
  distance = exact point-to-triangle distance over the K nearest face
  centroids (K=96, faces subdivided to <=0.3 mm edges); exact whenever the K-th centroid distance minus the
  largest face circumradius exceeds the found distance (reported as
  `exact_fraction`). Sign = dot(p - closest, normal of closest face)
  (pseudo-normal; can misjudge at concave edges). The pin AXIS is additionally
  checked by ray parity, which is exact.
"""
import argparse
import hashlib
import io
import json
import math
import sys
import zipfile
from pathlib import Path

import numpy as np

DENSITY_G_CM3 = 1.24
EPS = 1e-6


def log(msg):
    print(msg, file=sys.stderr)


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def load_mesh(path, process=False):
    import trimesh
    return trimesh.load(str(path), force='mesh', process=process)


# --------------------------------------------------------------------------- geometry
class ModelIndex:
    """KD-tree on face centroids + exact point-triangle distance on the K nearest faces."""

    def __init__(self, mesh, k=96, max_edge=0.3):
        from scipy.spatial import cKDTree
        from trimesh.remesh import subdivide_to_size
        self.mesh = mesh
        v, f = subdivide_to_size(np.asarray(mesh.vertices, float), np.asarray(mesh.faces), max_edge, max_iter=8)
        self.tri = v[f]
        self.centroids = self.tri.mean(axis=1)
        e1, e2 = self.tri[:, 1] - self.tri[:, 0], self.tri[:, 2] - self.tri[:, 0]
        nrm = np.cross(e1, e2)
        self.normals = nrm / np.maximum(np.linalg.norm(nrm, axis=1), 1e-12)[:, None]
        self.tree = cKDTree(self.centroids)
        self.k = min(k, len(self.tri))
        self.r_max = float(np.linalg.norm(self.tri - self.centroids[:, None, :], axis=2).max())
        self.xy_min = self.tri[:, :, :2].min(axis=1)
        self.xy_max = self.tri[:, :, :2].max(axis=1)

    def signed_distance(self, pts, batch=20000):
        from trimesh.triangles import closest_point
        pts = np.asarray(pts, float)
        out_d = np.empty(len(pts))
        out_face = np.empty(len(pts), int)
        out_cp = np.empty((len(pts), 3))
        out_exact = np.empty(len(pts), bool)
        for s in range(0, len(pts), batch):
            p = pts[s:s + batch]
            n = len(p)
            d_c, idx = self.tree.query(p, k=self.k)
            idx = idx.reshape(n, self.k)
            d_c = d_c.reshape(n, self.k)
            flat_idx = idx.reshape(-1)
            flat_p = np.repeat(p, self.k, axis=0)
            cp = closest_point(self.tri[flat_idx], flat_p)
            d = np.linalg.norm(cp - flat_p, axis=1).reshape(n, self.k)
            j = d.argmin(axis=1)
            rows = np.arange(n)
            best = idx[rows, j]
            dist = d[rows, j]
            closest = cp.reshape(n, self.k, 3)[rows, j]
            sign = np.sign(np.einsum('ij,ij->i', p - closest, self.normals[best]))
            sign[sign == 0] = 1.0
            out_d[s:s + n] = dist * sign
            out_face[s:s + n] = best
            out_cp[s:s + n] = closest
            out_exact[s:s + n] = dist <= d_c[:, -1] - self.r_max
        return out_d, out_face, out_cp, out_exact

    def vertical_crossings(self, x, y):
        """All z where the vertical line (x,y) crosses the surface, with face nz. Exact."""
        cand = np.nonzero((self.xy_min[:, 0] <= x) & (self.xy_max[:, 0] >= x) &
                          (self.xy_min[:, 1] <= y) & (self.xy_max[:, 1] >= y))[0]
        if len(cand) == 0:
            return []
        t = self.tri[cand]
        a, b, c = t[:, 0], t[:, 1], t[:, 2]
        v0 = b[:, :2] - a[:, :2]
        v1 = c[:, :2] - a[:, :2]
        v2 = np.array([x, y]) - a[:, :2]
        den = v0[:, 0] * v1[:, 1] - v1[:, 0] * v0[:, 1]
        ok = np.abs(den) > 1e-12
        den = np.where(ok, den, 1.0)
        u = (v2[:, 0] * v1[:, 1] - v1[:, 0] * v2[:, 1]) / den
        v = (v0[:, 0] * v2[:, 1] - v2[:, 0] * v0[:, 1]) / den
        inside = ok & (u >= -1e-9) & (v >= -1e-9) & (u + v <= 1 + 1e-9)
        if not inside.any():
            return []
        z = a[inside, 2] + u[inside] * (b[inside, 2] - a[inside, 2]) + v[inside] * (c[inside, 2] - a[inside, 2])
        nz = self.normals[cand[inside], 2]
        order = np.argsort(z)
        hits = []
        for zi, ni in zip(z[order], nz[order]):
            if hits and abs(zi - hits[-1][0]) < 1e-5:
                continue  # shared edge/vertex reported twice
            hits.append((float(zi), float(ni)))
        return hits


def first_downward_hit(index, x, y, z_floor=0.3):
    for z, nz in index.vertical_crossings(x, y):
        if z > z_floor and nz < 0:
            return z
    return None


def in_box(p, box):
    return all(box[i] - EPS <= p[i] <= box[i + 3] + EPS for i in range(3))


def parse_box(s):
    v = [float(t) for t in s.split(',')]
    if len(v) != 6:
        raise argparse.ArgumentTypeError('--exclude-box needs x0,y0,z0,x1,y1,z1')
    return [min(v[0], v[3]), min(v[1], v[4]), min(v[2], v[5]),
            max(v[0], v[3]), max(v[1], v[4]), max(v[2], v[5])]


# --------------------------------------------------------------------------- suggest
def cmd_suggest(args):
    from scipy.spatial import cKDTree
    from scipy.sparse import coo_matrix
    from scipy.sparse.csgraph import connected_components

    mesh = load_mesh(args.mesh)
    normals = np.asarray(mesh.face_normals)
    tri = np.asarray(mesh.triangles)
    cent = tri.mean(axis=1)
    area = np.asarray(mesh.area_faces)
    down = np.nonzero((normals[:, 2] < args.nz) & (cent[:, 2] > args.min_z))[0]
    log(f'[suggest] {len(mesh.faces)} faces, {len(down)} downward (nz<{args.nz}) above z={args.min_z}')
    if len(down) == 0:
        raise SystemExit('no downward-facing faces above --min-z')
    # voxel subsample: keep the lowest downward centroid per cell
    key = np.floor(cent[down] / args.voxel).astype(np.int64)
    order = np.lexsort((cent[down, 2], key[:, 2], key[:, 1], key[:, 0]))
    ks = key[order]
    first = np.ones(len(order), bool)
    first[1:] = np.any(ks[1:] != ks[:-1], axis=1)
    pts_idx = down[order[first]]
    pts = cent[pts_idx]
    # local minimum within radius among downward points
    tree = cKDTree(pts)
    neigh = tree.query_ball_point(pts, r=args.radius)
    zmin = np.array([pts[n, 2].min() for n in neigh])
    is_min = pts[:, 2] <= zmin + args.z_tol
    mins = np.nonzero(is_min)[0]
    log(f'[suggest] {len(pts)} subsampled points, {len(mins)} local minima')
    # cluster minima with single linkage at radius
    mtree = cKDTree(pts[mins])
    pairs = np.array(list(mtree.query_pairs(r=args.radius)), dtype=int).reshape(-1, 2)
    n = len(mins)
    g = coo_matrix((np.ones(len(pairs)), (pairs[:, 0], pairs[:, 1])), shape=(n, n))
    ncomp, labels = connected_components(g, directed=False)
    boxes = args.exclude_box or []
    down_tree = cKDTree(cent[down][:, :2])
    cands = []
    for c in range(ncomp):
        members = mins[labels == c]
        P = pts[members]
        low = P[P[:, 2].argmin()]
        centre = P.mean(axis=0)
        near = down_tree.query_ball_point(centre[:2], r=args.radius)
        near = np.array(near, int)
        patch = near[cent[down[near], 2] < low[2] + args.patch_height]
        patch_area = float(area[down[patch]].sum()) if len(patch) else 0.0
        cands.append({
            'id': None,
            'x': round(float(centre[0]), 3), 'y': round(float(centre[1]), 3), 'z': round(float(low[2]), 3),
            'lowest': [round(float(v), 3) for v in low],
            'patch_area_mm2': round(patch_area, 3),
            'n_points': int(len(members)),
            'excluded': any(in_box(low, b) for b in boxes),
        })
    cands.sort(key=lambda c: c['z'])
    for i, c in enumerate(cands):
        c['id'] = i
    out = {
        'schema': 'pin-supports/candidates/1',
        'mesh': str(Path(args.mesh).resolve()), 'mesh_sha256': sha256(args.mesh),
        'bounds': [[round(float(v), 3) for v in row] for row in mesh.bounds],
        'params': {'min_z': args.min_z, 'nz': args.nz, 'radius_mm': args.radius, 'voxel_mm': args.voxel,
                   'z_tol_mm': args.z_tol, 'patch_height_mm': args.patch_height,
                   'exclude_boxes': boxes},
        'notes': ['centre = mean of the cluster local-minimum points; z = lowest point',
                  'patch_area = area of downward faces within radius (xy) of the centre and '
                  'below lowest+patch_height'],
        'candidates': cands,
    }
    Path(args.out).write_text(json.dumps(out, indent=1) + '\n')
    log(f'[suggest] {len(cands)} candidates -> {args.out}')
    print(json.dumps({'candidates': len(cands), 'out': args.out}))


# --------------------------------------------------------------------------- build
def make_disc(x, y, z, d, h):
    from build123d import Align, Cylinder, Pos
    return Pos(x, y, z) * Cylinder(d / 2, h, align=(Align.CENTER, Align.CENTER, Align.MIN))


def make_bar(p0, p1, d):
    """Cylinder of diameter d from p0 to p1 with spheres on both ends (smooth joints)."""
    from build123d import Align, Cylinder, Plane, Pos, Sphere
    p0, p1 = np.asarray(p0, float), np.asarray(p1, float)
    v = p1 - p0
    L = float(np.linalg.norm(v))
    bar = Plane(origin=tuple(p0), z_dir=tuple(v / L)) * Cylinder(d / 2, L, align=(Align.CENTER, Align.CENTER, Align.MIN))
    return bar + Pos(*p0) * Sphere(d / 2) + Pos(*p1) * Sphere(d / 2)


def make_pin(plan, a):
    """plan: stand (xs,ys), z_base, base_diam, arm_top (x,y,z) where the cone starts, contact x,y,z_top."""
    from build123d import Align, Cone, Cylinder, Pos
    al = (Align.CENTER, Align.CENTER, Align.MIN)
    xs, ys = plan['stand']
    x, y = plan['x'], plan['y']
    z_arm0, z_arm1 = plan['z_stem_top'], plan['z_cone_bottom']
    solids = [make_disc(xs, ys, plan['z_base'], plan['base_diam_used'], a.base_height),
              Pos(xs, ys, plan['z_base']) * Cylinder(a.stem / 2, z_arm0 - plan['z_base'], align=al)]
    if plan['arm'] is not None:
        solids.append(make_bar((xs, ys, z_arm0), (x, y, z_arm1), a.stem))
    if plan['cone_height'] > 0:
        solids.append(Pos(x, y, z_arm1) * Cone(a.stem / 2, plan['tip'] / 2, plan['cone_height'], align=al))
    solids.append(Pos(x, y, plan['z_cone_top']) * Cylinder(plan['tip'] / 2, a.tip_height, align=al))
    pin = solids[0]
    for s in solids[1:]:
        pin = pin + s
    return pin


def write_3mf(path, objects, title, translate=(0.0, 0.0, 0.0)):
    """Plain core-spec 3MF: objects = [(name, vertices, faces)]; every build item carries the SAME
    transform (identity, or one shared translation) so the objects stay coincident."""
    tx, ty, tz = translate
    xf = '' if (tx, ty, tz) == (0.0, 0.0, 0.0) else f' transform="1 0 0 0 1 0 0 0 1 {tx:.4f} {ty:.4f} {tz:.4f}"'
    def mesh_xml(oid, name, v, f):
        buf = io.StringIO()
        buf.write(f'  <object id="{oid}" name="{name}" type="model">\n   <mesh>\n    <vertices>\n')
        np.savetxt(buf, np.asarray(v, float), fmt='     <vertex x="%.5f" y="%.5f" z="%.5f"/>')
        buf.write('    </vertices>\n    <triangles>\n')
        np.savetxt(buf, np.asarray(f, np.int64), fmt='     <triangle v1="%d" v2="%d" v3="%d"/>')
        buf.write('    </triangles>\n   </mesh>\n  </object>\n')
        return buf.getvalue()

    model = ['<?xml version="1.0" encoding="UTF-8"?>\n',
             '<model unit="millimeter" xml:lang="en-US" '
             'xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02">\n',
             f' <metadata name="Title">{title}</metadata>\n',
             ' <metadata name="Application">pin_supports.py</metadata>\n',
             ' <resources>\n']
    for i, (name, v, f) in enumerate(objects, start=1):
        model.append(mesh_xml(i, name, v, f))
    model.append(' </resources>\n <build>\n')
    for i in range(1, len(objects) + 1):
        model.append(f'  <item objectid="{i}"{xf}/>\n')
    model.append(' </build>\n</model>\n')
    ctypes = ('<?xml version="1.0" encoding="UTF-8"?>\n'
              '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">\n'
              ' <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>\n'
              ' <Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>\n'
              '</Types>\n')
    rels = ('<?xml version="1.0" encoding="UTF-8"?>\n'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">\n'
            ' <Relationship Target="/3D/3dmodel.model" Id="rel0" '
            'Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>\n'
            '</Relationships>\n')
    with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as z:
        z.writestr('[Content_Types].xml', ctypes)
        z.writestr('_rels/.rels', rels)
        z.writestr('3D/3dmodel.model', ''.join(model))


def footprint_points(x, y, radius):
    pts = [(x, y)]
    for n, r in ((8, radius * 0.5), (16, radius * 0.98)):
        for i in range(n):
            ang = 2 * math.pi * i / n
            pts.append((x + r * math.cos(ang), y + r * math.sin(ang)))
    return pts


def choose_base(index, xs, ys, z_limit, base_d, stem, max_drop, gap_bottom, base_h, on_model):
    """Largest base diameter (<= base_d, step 1 mm) whose footprint (centre + rings of 8 and 16)
    is acceptable: on the model, the highest upward surface under the samples varies by <= max_drop
    and the disc (gap_bottom above the highest) sits under the lowest crossing above it; on the bed,
    no model under any sample and nothing within base_h + gap_bottom of the bed."""
    d = float(base_d)
    while True:
        floors, lows = [], []
        for px, py in footprint_points(xs, ys, d / 2):
            cr = index.vertical_crossings(px, py)
            ups = [zc for zc, nz in cr if nz > 0 and zc < z_limit]
            fl = max(ups) if ups else 0.0
            floors.append(fl)
            above = [zc for zc, nz in cr if zc > fl + 1e-4]
            lows.append(min(above) if above else math.inf)
        f_max, f_min = max(floors), min(floors)
        z_base = f_max + gap_bottom if on_model else 0.0
        ok_drop = (f_max - f_min <= max_drop) if on_model else (f_max == 0.0)
        ok_clear = min(lows) > z_base + base_h + gap_bottom
        if ok_drop and ok_clear:
            return d, f_max, f_min, sum(1 for f in floors if f == 0.0)
        if d - 1.0 < stem + 0.6:
            return None
        d -= 1.0


def axis_points(p0, p1, step=0.5):
    p0, p1 = np.asarray(p0, float), np.asarray(p1, float)
    n = max(2, int(np.ceil(np.linalg.norm(p1 - p0) / step)) + 1)
    return p0 + (p1 - p0) * np.linspace(0, 1, n)[:, None]


def any_in_boxes(pts, boxes):
    return any(in_box(p, b) for b in boxes for p in pts)


def plan_vertical(index, a, boxes, x, y, z_top, z_cone_bot):
    """Vertical pin at (x,y); returns plan or a refusal string."""
    crossings = index.vertical_crossings(x, y)
    ups = [zc for zc, nz in crossings if nz > 0 and zc < z_cone_bot - 1e-4]
    floor = max(ups) if ups else 0.0
    if any(floor + 1e-4 < zc < z_cone_bot - 1e-4 for zc, _ in crossings):
        return f'column at ({x:.2f},{y:.2f}) crosses the model between {floor:.2f} and {z_cone_bot:.2f}'
    return finish_plan(index, a, boxes, (x, y), floor, x, y, z_top, z_cone_bot, arm=None)


def finish_plan(index, a, boxes, stand, floor, x, y, z_top, z_cone_bot, arm):
    xs, ys = stand
    z_stem_top = z_cone_bot if arm is None else z_cone_bot - arm['rise_mm']
    if arm is not None:
        sd = index.signed_distance(axis_points((xs, ys, z_stem_top), (x, y, z_cone_bot), 0.3))[0]
        if sd.min() < a.stem / 2 + a.arm_margin:
            return f'arm from ({xs:.2f},{ys:.2f}) too close to the model ({sd.min():.2f} mm)'
    on_model = floor > 0.0
    fit = choose_base(index, xs, ys, z_stem_top - 0.5, a.base_diam, a.stem, a.max_base_drop,
                      a.gap_bottom_eff, a.base_height, on_model)
    if fit is None:
        return (f'stand ({xs:.2f},{ys:.2f}) surface too steep or obstructed for a base '
                f'(drop > {a.max_base_drop} mm or model within the disc footprint)')
    d, f_max, f_min, n_bed = fit
    z_base = f_max + a.gap_bottom_eff if on_model else 0.0
    stands_on = 'model' if on_model else 'bed'
    if z_stem_top < z_base + a.base_height + 0.2:
        return f'no room: stem top {z_stem_top:.2f} vs base {z_base:.2f}+{a.base_height}'
    pts = list(axis_points((xs, ys, z_base), (xs, ys, z_stem_top)))
    if arm is not None:
        pts += list(axis_points((xs, ys, z_stem_top), (x, y, z_cone_bot)))
    pts += list(axis_points((x, y, z_cone_bot), (x, y, z_top)))
    if any_in_boxes(pts, boxes):
        return f'pin body at stand ({xs:.2f},{ys:.2f}) passes through an exclude box'
    return {'stand': [round(xs, 3), round(ys, 3)], 'stands_on': stands_on, 'floor_z': round(floor, 4),
            'z_base': round(z_base, 4), 'base_diam_used': d, 'footprint_floor_max': round(f_max, 4),
            'footprint_floor_min': round(f_min, 4), 'footprint_drop_mm': round(f_max - f_min, 4),
            'footprint_samples_over_bed': n_bed, 'z_stem_top': round(z_stem_top, 4), 'arm': arm,
            'path_length_mm': round((z_stem_top - z_base) + (0.0 if arm is None else math.hypot(arm['reach_mm'], arm['rise_mm'])) + (z_top - z_cone_bot), 3)}


def find_stand(index, a, boxes, x, y, z_top, z_cone_bot):
    """Search stands on rings around the contact for an a.arm_angle leaning arm.
    Cheap prefilter (one ray + box check) over every ring point, then the full base fit
    on the best candidates: bed stands first, then low floors, then short reach."""
    tan = math.tan(math.radians(a.arm_angle))
    cands = []
    for R in np.arange(a.arm_step, a.arm_max + 1e-9, a.arm_step):
        rise = R / tan
        z_stem_top = z_cone_bot - rise
        for k in range(a.arm_angles):
            ang = 2 * math.pi * k / a.arm_angles
            xs, ys = x + R * math.cos(ang), y + R * math.sin(ang)
            crossings = index.vertical_crossings(xs, ys)
            ups = [zc for zc, nz in crossings if nz > 0 and zc < z_stem_top - 1e-4]
            floor = max(ups) if ups else 0.0
            if any(floor + 1e-4 < zc < z_stem_top - 1e-4 for zc, _ in crossings):
                continue
            z_base0 = floor + a.gap_bottom_eff if floor > 0 else 0.0
            if z_stem_top < z_base0 + a.base_height + 0.2:
                continue
            pts = list(axis_points((xs, ys, z_base0), (xs, ys, z_stem_top))) + \
                list(axis_points((xs, ys, z_stem_top), (x, y, z_cone_bot)))
            if any_in_boxes(pts, boxes):
                continue
            length = (z_stem_top - floor) + float(R) * math.sqrt(1 + 1 / tan ** 2)
            key = (int(length // 10), 0 if floor == 0.0 else 1, round(floor, 1), float(R), k)
            cands.append((key, xs, ys, floor, {'reach_mm': round(float(R), 3), 'rise_mm': round(float(rise), 3),
                                               'angle_deg': a.arm_angle}))
    cands.sort(key=lambda c: c[0])
    reasons = []
    for key, xs, ys, floor, arm in cands[:a.arm_tries]:
        plan = finish_plan(index, a, boxes, (xs, ys), floor, x, y, z_top, z_cone_bot, arm)
        if isinstance(plan, str):
            reasons.append(plan)
            continue
        return plan
    return f'no stand within {a.arm_max} mm reach ({len(cands)} clear columns; tried {min(len(cands), a.arm_tries)}: ' + \
        ('; '.join(reasons[:3]) if reasons else 'none') + ')'


def bed_translation(mesh, bed_centre):
    """Translation that moves the model's xy bbox centre to bed_centre (None -> identity)."""
    if not bed_centre:
        return (0.0, 0.0, 0.0)
    cx, cy = [float(v) for v in bed_centre.split(',')]
    lo, hi = mesh.bounds
    return (cx - (lo[0] + hi[0]) / 2.0, cy - (lo[1] + hi[1]) / 2.0, 0.0)


def pack_3mf(mesh, supports_stl, out_3mf, bed_centre):
    import trimesh
    sup_clean = trimesh.load(str(supports_stl), force='mesh', process=True)
    # The STL loader keeps one vertex per triangle corner; a 3MF written that way is a triangle soup
    # with no shared edges and QIDI Studio fails on it mid-pipeline. Merge vertices for the export.
    model_clean = mesh.copy()
    model_clean.merge_vertices()
    log(f'[3mf] model vertices merged {len(mesh.vertices)} -> {len(model_clean.vertices)} for {len(model_clean.faces)} faces')
    t = bed_translation(mesh, bed_centre)
    write_3mf(out_3mf, [('model', model_clean.vertices, model_clean.faces),
                        ('pin-supports', sup_clean.vertices, sup_clean.faces)], Path(out_3mf).stem, translate=t)
    log(f'[3mf] wrote {out_3mf} (objects: model, pin-supports; shared item translation {tuple(round(v, 3) for v in t)})')
    return t


def cmd_pack(args):
    mesh = load_mesh(args.mesh)
    t = pack_3mf(mesh, args.supports, args.out_3mf, args.bed_centre)
    out = {'combined_3mf': str(Path(args.out_3mf).resolve()), 'combined_3mf_sha256': sha256(args.out_3mf),
           'item_translation': [round(v, 4) for v in t]}
    if args.report and Path(args.report).exists():
        rep = json.loads(Path(args.report).read_text())
        rep.update(out)
        Path(args.report).write_text(json.dumps(rep, indent=1) + '\n')
    print(json.dumps(out))


def cmd_build(args):
    from build123d import export_stl
    import trimesh

    mesh = load_mesh(args.mesh)
    mesh_sha = sha256(args.mesh)
    index = ModelIndex(mesh, k=args.index_k, max_edge=args.index_max_edge)
    contacts = json.loads(Path(args.contacts).read_text())
    if isinstance(contacts, dict):
        contacts = contacts['contacts']
    boxes = args.exclude_box or []
    args.gap_bottom_eff = args.gap_bottom if args.gap_bottom is not None else args.gap
    h_cone = ((args.stem - args.tip) / 2.0) / math.tan(math.radians(args.taper_deg)) if args.stem > args.tip else 0.0
    if args.stem < args.tip:
        raise SystemExit(f'stem {args.stem} must be >= tip {args.tip}')

    resolved, refused = [], []
    for i, c in enumerate(contacts):
        name = c.get('name', f'pin{i}')
        x, y = float(c['x']), float(c['y'])
        z, cz = c.get('z'), c.get('candidate_z')
        crossings = index.vertical_crossings(x, y)
        if z is None and cz is not None:
            downs = [zc for zc, nz in crossings if nz < 0 and zc > 0.3]
            near = min(downs, key=lambda v: abs(v - float(cz))) if downs else None
            if near is None or abs(near - float(cz)) > 0.3:
                refused.append({'name': name, 'x': x, 'y': y, 'reason': f'no downward crossing within 0.3 mm of candidate_z {cz}'})
                continue
            z = near
        elif z is None:
            z = first_downward_hit(index, x, y)
            if z is None:
                refused.append({'name': name, 'x': x, 'y': y, 'reason': 'no downward-facing surface above the bed'})
                continue
        z = float(z)
        if any(in_box((x, y, z), b) for b in boxes):
            refused.append({'name': name, 'x': x, 'y': y, 'z': z, 'reason': 'contact inside an exclude box'})
            continue
        tip = float(c.get('tip', args.tip))
        gap = float(c.get('gap', args.gap))
        z_top = z - gap
        z_cone_top = z_top - args.tip_height
        z_cone_bot = z_cone_top - (((args.stem - tip) / 2.0) / math.tan(math.radians(args.taper_deg)) if args.stem > tip else 0.0)
        stand = c.get('stand', 'auto')
        why_vertical = None
        plan = None
        if stand in ('auto', 'vertical', None):
            plan = plan_vertical(index, args, boxes, x, y, z_top, z_cone_bot)
            if isinstance(plan, str):
                why_vertical, plan = plan, None
        if plan is None and stand == 'auto' and args.arm_max > 0:
            plan = find_stand(index, args, boxes, x, y, z_top, z_cone_bot)
        elif plan is None and isinstance(stand, (list, tuple)):
            xs, ys = float(stand[0]), float(stand[1])
            R = math.hypot(x - xs, y - ys)
            rise = R / math.tan(math.radians(args.arm_angle))
            cr = index.vertical_crossings(xs, ys)
            ups = [zc for zc, nz in cr if nz > 0 and zc < z_cone_bot - rise - 1e-4]
            floor = max(ups) if ups else 0.0
            plan = finish_plan(index, args, boxes, (xs, ys), floor, x, y, z_top, z_cone_bot,
                               {'reach_mm': round(R, 3), 'rise_mm': round(rise, 3), 'angle_deg': args.arm_angle})
        if plan is None or isinstance(plan, str):
            refused.append({'name': name, 'x': x, 'y': y, 'z': z, 'reason': plan or why_vertical,
                            'vertical_refused_because': why_vertical})
            continue
        plan.update({'name': name, 'x': x, 'y': y, 'z': round(z, 4), 'tip': tip, 'gap': gap, 'z_top': round(z_top, 4),
                     'z_cone_top': round(z_cone_top, 4), 'z_cone_bottom': round(z_cone_bot, 4),
                     'cone_height': round(z_cone_top - z_cone_bot, 4), 'vertical_refused_because': why_vertical,
                     'height_mm': round(z_top - plan['z_base'], 3),
                     'slenderness': round((z_top - plan['z_base']) / args.stem, 1)})
        resolved.append(plan)
    for r in refused:
        log(f'[build] REFUSED {r["name"]} at ({r["x"]}, {r["y"]}, {r.get("z")}): {r["reason"]}')
    if (refused and not args.drop_refused) or not resolved:
        Path(args.report).write_text(json.dumps({
            'schema': 'pin-supports/refusal/1', 'mesh_sha256': mesh_sha,
            'requested_count': len(contacts), 'resolved_count': len(resolved),
            'refused_contacts': refused,
        }, indent=1) + '\n')
        raise SystemExit(f'{len(refused)} contact(s) refused; inspect {args.report} and revise the sites')

    pins = []
    for p in resolved:
        pin = make_pin(p, args)
        p['volume_mm3'] = round(float(pin.volume), 4)
        pins.append(pin)
    union = pins[0]
    for p in pins[1:]:
        union = union + p
    anchor = None
    if args.bed_mast and not any(p['stands_on'] == 'bed' for p in resolved):
        # QIDI/Bambu need every object to have a filled first layer (brim/skirt) and no empty layers
        # between filled ones: a sacrificial coin + column beside the model up to the lowest pin base.
        ax = float(mesh.bounds[1][0]) + args.base_diam / 2 + 4.0
        z_low = min(p['z_base'] for p in resolved)
        anchor = {'kind': 'mast', 'x': round(ax, 3), 'y': 0.0, 'coin_diam': args.base_diam, 'coin_height': args.base_height,
                  'mast_diam': args.mast_diam, 'mast_top_z': round(z_low + args.base_height, 4),
                  'why': 'no pin reaches the bed; gives the supports object a first layer on the bed and '
                         'continuous layers up to the lowest pin (QIDI refuses empty first layers / gaps)'}
        union = union + make_disc(ax, 0.0, 0.0, args.base_diam, args.base_height)
        union = union + make_disc(ax, 0.0, 0.0, args.mast_diam, z_low + args.base_height)
    elif args.bed_anchor and not any(p['stands_on'] == 'bed' for p in resolved):
        ax = float(mesh.bounds[1][0]) + args.base_diam / 2 + 4.0
        anchor = {'x': round(ax, 3), 'y': 0.0, 'diam': args.base_diam, 'height': args.base_height,
                  'why': 'no pin reaches the bed; keeps the supports object min z at 0 so a slicer '
                         'drop-to-bed cannot shift the pins'}
        union = union + make_disc(ax, 0.0, 0.0, args.base_diam, args.base_height)
    # z-continuity: an object with an empty-layer gap between filled layers is refused by QIDI/Bambu
    spans = sorted((p['z_base'], p['z_top']) for p in resolved)
    z_gaps, reach = [], spans[0][1]
    for lo, hi in spans[1:]:
        if lo > reach + args.layer_gap_tol:
            z_gaps.append([round(reach, 3), round(lo, 3)])
        reach = max(reach, hi)
    if anchor is not None and anchor.get('kind') != 'mast' and spans[0][0] > anchor['height'] + args.layer_gap_tol:
        z_gaps.insert(0, [anchor['height'], round(spans[0][0], 3)])
    if z_gaps:
        log(f'[build] WARNING empty-layer gaps in the supports object (slicer may refuse as levitating): {z_gaps}')
    total_vol = float(union.volume)
    out_stl = Path(args.out_stl)
    out_stl.parent.mkdir(parents=True, exist_ok=True)
    export_stl(union, str(out_stl), tolerance=args.stl_tolerance, angular_tolerance=0.05)
    log(f'[build] {len(pins)} pins, union volume {total_vol:.3f} mm^3 -> {out_stl}')

    # ---- clearance: sample the pin surfaces against the model
    sup = trimesh.load(str(out_stl), force='mesh')
    samples = [np.asarray(sup.vertices, float), trimesh.sample.sample_surface(sup, args.samples)[0]]
    tops = np.array([[p['x'], p['y'], p['z_top']] for p in resolved])
    samples.append(tops)
    S = np.vstack(samples)
    sd, face, cp, exact = index.signed_distance(S)
    # owner: nearest pin polyline (stem column or arm) in 3D
    owner = np.full(len(S), -1)
    best_d = np.full(len(S), np.inf)
    for k, p in enumerate(resolved):
        xs, ys = p['stand']
        segs = [((xs, ys, p['z_base']), (xs, ys, p['z_stem_top'])),
                ((xs, ys, p['z_stem_top']), (p['x'], p['y'], p['z_cone_bottom'])),
                ((p['x'], p['y'], p['z_cone_bottom']), (p['x'], p['y'], p['z_top']))]
        for q0, q1 in segs:
            q0, q1 = np.asarray(q0, float), np.asarray(q1, float)
            v = q1 - q0
            L2 = float(v @ v)
            t = np.clip(((S - q0) @ v) / L2, 0, 1) if L2 > 0 else np.zeros(len(S))
            d = np.linalg.norm(S - (q0 + t[:, None] * v), axis=1)
            closer = d < best_d
            best_d[closer], owner[closer] = d[closer], k
    if anchor is not None:
        r_anchor = anchor.get('diam', anchor.get('coin_diam')) / 2 + 1e-3
        owner[np.hypot(S[:, 0] - anchor['x'], S[:, 1] - anchor['y']) <= r_anchor] = -1
    tip_sd = sd[len(S) - len(tops):]
    penetrating = False
    for k, p in enumerate(resolved):
        sel = np.nonzero(owner == k)[0]
        j = sel[sd[sel].argmin()]
        p.update({'min_clearance_mm': round(float(sd[j]), 4), 'min_clearance_at': [round(float(v), 3) for v in S[j]],
                  'min_clearance_exact': bool(exact[j]), 'tip_top_clearance_mm': round(float(tip_sd[k]), 4),
                  'samples': int(len(sel)), 'penetrates_model': bool(sd[sel].min() < 0)})
        penetrating |= p['penetrates_model']
    report = {
        'schema': 'pin-supports/report/2',
        'mesh': str(Path(args.mesh).resolve()), 'mesh_sha256': mesh_sha,
        'mesh_bounds': [[round(float(v), 3) for v in row] for row in mesh.bounds],
        'parameters': {'tip_mm': args.tip, 'tip_height_mm': args.tip_height, 'gap_mm': args.gap,
                       'gap_bottom_mm': args.gap_bottom_eff, 'taper_deg_from_vertical': args.taper_deg,
                       'stem_mm': args.stem, 'base_diam_mm': args.base_diam, 'base_height_mm': args.base_height,
                       'max_base_drop_mm': args.max_base_drop, 'arm_angle_deg': args.arm_angle,
                       'arm_max_reach_mm': args.arm_max, 'arm_margin_mm': args.arm_margin,
                       'exclude_boxes': boxes, 'bed_anchor': args.bed_anchor, 'clearance_samples': int(len(S)),
                       'distance_k_nearest_faces': index.k, 'index_faces': int(len(index.tri)),
                       'face_circumradius_max_mm': round(index.r_max, 4)},
        'contacts': resolved,
        'refused_contacts': refused,
        'bed_anchor': anchor,
        'z_gaps_between_pins': z_gaps,
        'lowest_pin_base_z': round(spans[0][0], 4),
        'pin_volume_mm3': round(total_vol, 4),
        'pin_mass_g': round(total_vol / 1000.0 * DENSITY_G_CM3, 4),
        'density_g_cm3': DENSITY_G_CM3,
        'min_clearance_mm': round(float(sd.min()), 4),
        'exact_fraction': round(float(exact.mean()), 4),
        'penetration': penetrating,
        'supports_stl': str(out_stl.resolve()), 'supports_stl_sha256': sha256(out_stl),
        'combined_3mf': None,
        'method': 'exact point-triangle distance over K nearest face centroids of the (large faces subdivided) '
                  'model mesh; sign from the closest face normal; every pin axis column verified by vertical '
                  'ray parity; per-pin volume counts overlaps twice, pin_volume_mm3 is the union',
    }
    if penetrating:
        Path(args.report).write_text(json.dumps(report, indent=1) + '\n')
        bad = [p['name'] for p in resolved if p['penetrates_model']]
        raise SystemExit(f'REFUSED: pin(s) {bad} penetrate the model; 3MF not written (report at {args.report})')
    if args.out_3mf:
        t = pack_3mf(mesh, out_stl, args.out_3mf, args.bed_centre)
        report['combined_3mf'] = str(Path(args.out_3mf).resolve())
        report['combined_3mf_sha256'] = sha256(args.out_3mf)
        report['item_translation'] = [round(v, 4) for v in t]
    Path(args.report).write_text(json.dumps(report, indent=1) + '\n')
    print(json.dumps({'pins': len(pins), 'refused': len(refused), 'pin_mass_g': report['pin_mass_g'],
                      'min_clearance_mm': report['min_clearance_mm'], 'penetration': penetrating,
                      'report': args.report, 'combined_3mf': report['combined_3mf']}))


# --------------------------------------------------------------------------- cli
def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest='cmd', required=True)
    s = sub.add_parser('suggest', help='cluster downward local minima into candidate contacts')
    s.add_argument('--mesh', required=True)
    s.add_argument('--min-z', type=float, default=5.0)
    s.add_argument('--nz', type=float, default=-0.7, help='face normal z threshold (downward)')
    s.add_argument('--radius', type=float, default=3.0, help='local-minimum / cluster radius mm')
    s.add_argument('--voxel', type=float, default=0.4, help='subsample cell mm')
    s.add_argument('--z-tol', type=float, default=0.05)
    s.add_argument('--patch-height', type=float, default=1.0)
    s.add_argument('--exclude-box', type=parse_box, action='append')
    s.add_argument('--out', required=True)
    s.set_defaults(func=cmd_suggest)
    b = sub.add_parser('build', help='model pins, check clearance, export STL + 3MF')
    b.add_argument('--mesh', required=True)
    b.add_argument('--contacts', required=True)
    b.add_argument('--tip', type=float, default=0.8)
    b.add_argument('--tip-height', type=float, default=1.0)
    b.add_argument('--gap', type=float, default=0.16)
    b.add_argument('--gap-bottom', type=float, default=None,
                   help='gap between a pin base and the model surface it stands on (default: --gap)')
    b.add_argument('--taper-deg', type=float, default=45.0, help='cone wall angle from vertical')
    b.add_argument('--stem', type=float, default=1.2)
    b.add_argument('--base-diam', type=float, default=6.0)
    b.add_argument('--base-height', type=float, default=0.6)
    b.add_argument('--max-base-drop', type=float, default=1.5,
                   help='shrink a model-standing base until the surface drop under it is <= this')
    b.add_argument('--arm-angle', type=float, default=45.0, help='leaning arm angle from vertical')
    b.add_argument('--arm-max', type=float, default=12.0, help='max horizontal reach of a leaning arm (0 = never)')
    b.add_argument('--arm-step', type=float, default=1.0)
    b.add_argument('--arm-angles', type=int, default=16)
    b.add_argument('--arm-tries', type=int, default=30, help='full base fits attempted per contact')
    b.add_argument('--arm-margin', type=float, default=0.3, help='extra clearance demanded along an arm axis')
    b.add_argument('--drop-refused', action='store_true', help='build without refused contacts (listed in report)')
    b.add_argument('--bed-mast', action='store_true',
                   help='when no pin reaches the bed, add a sacrificial coin + column beside the model up to the '
                        'lowest pin base so the supports object has a filled first layer and no empty-layer gap '
                        '(what QIDI/Bambu require for brim/skirt and the levitating check)')
    b.add_argument('--mast-diam', type=float, default=2.0)
    b.add_argument('--bed-anchor', action='store_true',
                   help='add a coin at z=0 beside the model when no pin reaches the bed (NOT for QIDI/Bambu: an '
                        'object with empty layers between non-empty layers is refused as levitating; slice with '
                        'ENSURE_ON_BED=0 instead so the supports object keeps its z)')
    b.add_argument('--exclude-box', type=parse_box, action='append')
    b.add_argument('--samples', type=int, default=40000)
    b.add_argument('--layer-gap-tol', type=float, default=0.32, help='z gap between pins reported as an empty-layer gap')
    b.add_argument('--index-k', type=int, default=96, help='nearest faces examined per distance query')
    b.add_argument('--index-max-edge', type=float, default=0.3, help='subdivide model faces longer than this for distances')
    b.add_argument('--stl-tolerance', type=float, default=0.002)
    b.add_argument('--out-stl', required=True)
    b.add_argument('--out-3mf')
    b.add_argument('--bed-centre', default=None,
                   help='X,Y in bed mm: both 3MF items get the same translation putting the model bbox centre '
                        'there (slicer CLIs with arrange off need the objects inside the bed)')
    b.add_argument('--report', required=True)
    b.set_defaults(func=cmd_build)
    k = sub.add_parser('pack', help='re-write the two-object 3MF from a model mesh and a supports STL')
    k.add_argument('--mesh', required=True)
    k.add_argument('--supports', required=True)
    k.add_argument('--out-3mf', required=True)
    k.add_argument('--bed-centre', default=None)
    k.add_argument('--report', default=None, help='report.json to update with the new 3MF hash/translation')
    k.set_defaults(func=cmd_pack)
    args = ap.parse_args()
    args.func(args)


if __name__ == '__main__':
    main()
