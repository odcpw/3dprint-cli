"""FModeller adapter script: replace the selected faces of a repair window with a remeshed patch.

Window mode only. The modeller sends a window made of selected faces (face_role 1: the defect
faces plus their repair halo) and optional context faces (face_role 2), with every vertex that a
face outside the selection touches pinned. This script:

1. rebuilds the window as a bmesh, skipping selected faces that repeat a vertex (they are being
   removed anyway); a context face that repeats a vertex or duplicates another face refuses;
2. finds the hole boundary: edges of selected faces that a kept face also uses, or that join two
   pinned vertices and belong to no other face (a seam with a face outside the exchange);
3. deletes every selected face and every vertex/edge only they used;
4. walks each boundary loop, refusing unless every boundary vertex has exactly two boundary edges,
   and orients it like the removed faces along the loop (majority vote);
5. projects the loop onto the best-fit plane of the loop and its kept neighbours (when it is not a
   simple polygon there, e.g. a window wrapping a thin edge, it lays the loop on a circle by arc
   length instead and every coordinate becomes a harmonic membrane), fills it with a triangular lattice of the target spacing (half a
   spacing clear of the seam) and triangulates it with Blender's constrained Delaunay
   triangulation, so seam edges stay exactly as they were;
6. gives the new points their height over that plane: with shape "quadric" (default) from a
   least-squares quadric fitted to the loop and its kept neighbours, which continues the
   surrounding curvature; with "membrane", or when the fit is not a height field, by harmonic
   interpolation of the seam heights;
7. measures the patch against the removed original: the largest distance from patch vertices and
   face centroids to the removed faces, and from removed vertices and centroids to the patch.

Arguments: max_edge_mm (required; reported, the modeller enforces it), target_edge_mm (lattice
spacing; default the median seam edge, never above 0.85 x max_edge_mm), shape ("quadric" or
"membrane").

Every new vertex and face is written with no parent ID. The modeller decides acceptance: exact
boundary, unchanged pinned and context faces, its own edge-length and deviation gates, and the
complete FM04 checks on the whole result.
"""
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import adapter_io  # noqa: E402

import bmesh  # noqa: E402
import bpy  # noqa: E402
from mathutils import Vector  # noqa: E402
from mathutils.bvhtree import BVHTree  # noqa: E402


def number(args, key, default, low, high, integer=False):
    value = args.get(key, default)
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ValueError(f'{key} must be a number')
    if integer and not isinstance(value, int):
        raise ValueError(f'{key} must be an integer')
    if not low <= value <= high:
        raise ValueError(f'{key} must be in [{low}, {high}]')
    return value


MAX_POINTS = 50000


def segments_cross(p, q, r, t):
    """True when open segments pq and rt properly cross (2D)."""
    def orient(a, b, c):
        return (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    d1, d2 = orient(p, q, r), orient(p, q, t)
    d3, d4 = orient(r, t, p), orient(r, t, q)
    return d1 * d2 < 0 and d3 * d4 < 0


def point_segment_distance(p, a, b):
    import numpy as np
    d = b - a
    l2 = float(d @ d)
    s = 0.0 if l2 == 0.0 else min(1.0, max(0.0, float((p - a) @ d) / l2))
    return float(np.linalg.norm(p - (a + s * d)))


def patch_loop(loop_points, fit_points, spacing, shape, max_edge, force_circle=False):
    """Plan one loop's patch in its best-fit plane.

    Returns (interior 3D points, triangles over [loop indices..., interior indices...] wound so
    that boundary edges run in loop order, report). Raises when the loop is not a simple polygon
    in that plane (the seam is not a height field there).
    """
    import numpy as np
    from mathutils.geometry import delaunay_2d_cdt
    loop = np.array(loop_points, float)
    fit = np.array(fit_points, float).reshape(-1, 3)
    origin = loop.mean(axis=0)
    _, _, vt = np.linalg.svd(np.vstack([loop, fit]) - origin, full_matrices=False)
    eu, ev, en = vt[0], vt[1], vt[2]
    uv = np.column_stack([(loop - origin) @ eu, (loop - origin) @ ev])
    n = len(uv)
    simple = True
    for i in range(n):
        for j in range(i + 1, n):
            if j == i + 1 or (i == 0 and j == n - 1):
                continue
            if segments_cross(uv[i], uv[(i + 1) % n], uv[j], uv[(j + 1) % n]):
                simple = False
                break
        if not simple:
            break
    area = 0.5 * float(sum(uv[i][0] * uv[(i + 1) % n][1] - uv[(i + 1) % n][0] * uv[i][1]
                           for i in range(n)))
    planar = simple and abs(area) > 1e-12 and not force_circle
    if not planar:
        # The seam folds over itself in every plane we try (e.g. a window wrapping a thin
        # edge): lay the seam on a circle by arc length instead and fill it as a 3D membrane.
        steps = np.linalg.norm(np.roll(loop, -1, axis=0) - loop, axis=1)
        perimeter = float(steps.sum())
        if perimeter <= 0.0:
            raise ValueError('a seam loop has zero length')
        # Zero-length seam steps (coincident seam vertices) would put two points on one angle.
        steps = np.maximum(steps, 1e-3 * perimeter / n)
        perimeter = float(steps.sum())
        angle = 2.0 * np.pi * np.concatenate([[0.0], np.cumsum(steps)[:-1]]) / perimeter
        radius = perimeter / (2.0 * np.pi)
        uv = np.column_stack([radius * np.cos(angle), radius * np.sin(angle)])
        area = 1.0
    ccw = area > 0

    def inside_polygon(point):
        x, y = point
        inside = False
        for i in range(n):
            a, b = uv[i], uv[(i + 1) % n]
            if (a[1] > y) != (b[1] > y) and x < a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]):
                inside = not inside
        return inside

    def seam_distance(point):
        return min(point_segment_distance(point, uv[i], uv[(i + 1) % n]) for i in range(n))

    # One apex per seam edge, just inside its midpoint, so each seam edge gets a triangle whose
    # other two sides are barely longer than half of it.
    inner = []
    for i in range(n):
        a, b = uv[i], uv[(i + 1) % n]
        d = b - a
        length = float(np.linalg.norm(d))
        if length <= spacing:
            continue
        normal = np.array([-d[1], d[0]]) / length
        if not ccw:
            normal = -normal
        point = (a + b) / 2.0 + normal * min(0.3 * length, 0.5 * spacing)
        if inside_polygon(point) and seam_distance(point) >= 0.2 * spacing and all(
                float(np.linalg.norm(point - q)) >= 0.5 * spacing for q in inner):
            inner.append(point)
    # Interior lattice of the target spacing, half a spacing clear of the seam and the apexes.
    lo, hi = uv.min(axis=0), uv.max(axis=0)
    dy = spacing * np.sqrt(3.0) / 2.0
    apexes = list(inner)
    row = 0
    y = lo[1] + dy / 2.0
    while y < hi[1]:
        x = lo[0] + (spacing / 2.0 if row % 2 else 0.0) + spacing / 4.0
        while x < hi[0]:
            point = np.array([x, y])
            if inside_polygon(point) and seam_distance(point) >= 0.5 * spacing and all(
                    float(np.linalg.norm(point - q)) >= 0.5 * spacing for q in apexes):
                inner.append(point)
            x += spacing
        y += dy
        row += 1
    polygon = list(range(n)) if ccw else list(reversed(range(n)))
    seam_pairs = {tuple(sorted((i, (i + 1) % n))) for i in range(n)}

    def triangulate(points2d):
        coords = [Vector((float(p[0]), float(p[1]))) for p in list(uv) + points2d]
        out = delaunay_2d_cdt(coords, [(i, (i + 1) % n) for i in range(n)], [polygon], 1,
                              1e-12, True)
        verts, _, faces, orig, _, _ = out
        if len(verts) != len(coords) or any(len(o) != 1 for o in orig):
            raise ValueError('the planar triangulation merged or moved seam points')
        index = [o[0] for o in orig]
        triangles = []
        for face in faces:
            if len(face) != 3:
                raise ValueError('the planar triangulation returned a non-triangle')
            tri = [index[k] for k in face]
            triangles.append(tri if ccw else list(reversed(tri)))
        return triangles

    # Heights over the plane: a quadric fitted to the loop and its kept neighbours, or harmonic
    # interpolation of the seam heights (membrane).
    report = {'loop_vertices': n, 'seam_apexes': len(apexes)}
    coef = None
    if planar and shape == 'quadric' and len(fit) < 6:
        report['fallback'] = f'{len(fit)} kept neighbour points; six needed beside the seam for a quadric'
    if planar and shape == 'quadric' and len(fit) >= 6 and len(fit) + n >= 12:
        pts = np.vstack([loop, fit]) - origin
        u, w, h = pts @ eu, pts @ ev, pts @ en
        design = np.column_stack([u * u, u * w, w * w, u, w, np.ones_like(u)])
        fitted, *_ = np.linalg.lstsq(design, h, rcond=None)
        residual = float(np.abs(design @ fitted - h).max())
        span = float(max(np.ptp(u), np.ptp(w)))
        report['fit_points'] = int(len(pts))
        report['fit_max_residual_mm'] = residual
        # The fitted surface must stay near the seam's height range inside the loop: a quadric
        # that bulges far beyond it (an extrapolating saddle) is rejected for the membrane.
        probe = uv + 0.0
        probe = np.vstack([probe, uv.mean(axis=0, keepdims=True)])
        pu, pw = probe[:, 0], probe[:, 1]
        sampled = (fitted[0] * pu * pu + fitted[1] * pu * pw + fitted[2] * pw * pw
                   + fitted[3] * pu + fitted[4] * pw + fitted[5])
        seam_h = (loop - origin) @ en
        bulge = float(max(sampled.max() - seam_h.max(), seam_h.min() - sampled.min(), 0.0))
        report['fit_bulge_mm'] = bulge
        if np.isfinite(fitted).all() and residual <= 0.25 * span and bulge <= 0.25 * span:
            coef = fitted
        else:
            report['fallback'] = 'fit points are not a height field in the seam frame'
    seam_heights = (loop - origin) @ en

    span2d = float(max(np.ptp(uv[:, 0]), np.ptp(uv[:, 1])))

    def heights(points2d, triangles):
        nonlocal coef
        if not points2d:
            return np.zeros(0)
        q = np.array(points2d).reshape(-1, 2)
        if coef is not None:
            iu, iw = q[:, 0], q[:, 1]
            h = (coef[0] * iu * iu + coef[1] * iu * iw + coef[2] * iw * iw + coef[3] * iu
                 + coef[4] * iw + coef[5])
            bulge = float(max(h.max() - seam_heights.max(), seam_heights.min() - h.min(), 0.0))
            if bulge <= 0.25 * span2d:
                return h
            coef = None
            report['fallback'] = f'quadric bulges {bulge:.4f} mm beyond the seam heights inside the loop'
        return harmonic(points2d, triangles, seam_heights.reshape(-1, 1))[:, 0]

    def harmonic(points2d, triangles, seam_values):
        total = n + len(points2d)
        values = np.zeros((total, seam_values.shape[1]))
        values[:n] = seam_values
        if not points2d:
            return values[n:]
        pairs = {(min(t[k], t[(k + 1) % 3]), max(t[k], t[(k + 1) % 3]))
                 for t in triangles for k in range(3)}
        a = np.array([p[0] for p in pairs] + [p[1] for p in pairs])
        b = np.array([p[1] for p in pairs] + [p[0] for p in pairs])
        degree = np.bincount(a, minlength=total).astype(float)
        degree[degree == 0] = 1.0
        # Start interior points at the seam centroid, then Jacobi iterations of the mean.
        values[n:] = seam_values.mean(axis=0)
        for _ in range(800):
            sums = np.zeros_like(values)
            np.add.at(sums, a, values[b])
            values[n:] = sums[n:] / degree[n:, None]
        return values[n:]

    def lift(points2d, hs, triangles):
        if not planar:
            return list(harmonic(points2d, triangles, loop))
        return [origin + p[0] * eu + p[1] * ev + float(hh) * en for p, hh in zip(points2d, hs)]

    # Refine: split every new edge whose 3D length exceeds the limit at its planar midpoint and
    # re-triangulate, until none does (or the round budget is spent; the modeller's own gate
    # then refuses).
    limit = 0.9 * max_edge
    tol = 1e-4 * spacing
    rounds = 0
    while True:
        try:
            triangles = triangulate(inner)
        except ValueError:
            if planar:
                return patch_loop(loop_points, fit_points, spacing, shape, max_edge, True)
            raise
        hs = heights(inner, triangles) if planar else None
        all3 = list(loop) + lift(inner, hs, triangles)
        all2 = list(uv) + inner
        long = set()
        grow = []
        for tri in triangles:
            hit = False
            for k in range(3):
                a, b = sorted((tri[k], tri[(k + 1) % 3]))
                if (a, b) in seam_pairs:
                    continue
                if float(np.linalg.norm(all3[a] - all3[b])) > limit:
                    long.add((a, b))
                    hit = True
            if hit:
                grow.append(tri)
        # Bounded: a seam edge longer than about 1.8 x max_edge cannot be spanned by triangles
        # within the limit, so refinement stops and the modeller's edge gate refuses.
        if not long or rounds >= 24 or len(inner) >= MAX_POINTS:
            break
        rounds += 1
        # Insert the centroid of every triangle with a long new edge: it lies strictly inside
        # that triangle, never on an existing edge or the seam.
        taken = {(round(float(q[0]) / tol), round(float(q[1]) / tol)) for q in list(uv) + inner}
        for tri in grow:
            c = (np.array(all2[tri[0]]) + np.array(all2[tri[1]]) + np.array(all2[tri[2]])) / 3.0
            key = (round(float(c[0]) / tol), round(float(c[1]) / tol))
            if key not in taken and seam_distance(c) >= 0.05 * spacing:
                taken.add(key)
                inner.append(c)
    report.update({'interior_points': len(inner), 'triangles': len(triangles),
                   'refine_rounds': rounds, 'long_edges_left': len(long),
                   'shape': 'quadric' if coef is not None else 'membrane',
                   'parametrization': 'best_fit_plane' if planar else 'arc_length_circle'})
    points = lift(inner, hs, triangles)
    return points, triangles, report


def main():
    x = adapter_io.load()
    if x.mode != 'window':
        raise ValueError('adapter_repair_patch runs in window mode only')
    adapter_io.require_args(x.args, ('max_edge_mm', 'target_edge_mm', 'shape'))
    shape = x.args.get('shape', 'quadric')
    if shape not in ('quadric', 'membrane'):
        raise ValueError('shape must be "quadric" or "membrane"')
    if 'max_edge_mm' not in x.args:
        raise ValueError('max_edge_mm is required')
    max_edge = float(number(x.args, 'max_edge_mm', None, 1e-6, 1e6))
    target_arg = x.args.get('target_edge_mm')
    if target_arg is not None:
        target_arg = float(number(x.args, 'target_edge_mm', None, 1e-6, 1e6))

    bm = bmesh.new()
    vid = bm.verts.layers.int.new(adapter_io.VERTEX_ID)
    fid = bm.faces.layers.int.new(adapter_io.FACE_ID)
    # Element identity is kept in layers, never in Python wrapper objects: 1 = exchange vertex,
    # 2 = pinned exchange vertex, 0 = created here.
    tag = bm.verts.layers.int.new('fm_repair_vertex')
    # Adding a layer later would invalidate every element wrapper: create them all first.
    face_tag = bm.faces.layers.int.new('fm_repair_face')
    patch_layer = bm.faces.layers.int.new('fm_repair_patch')
    seam_layer = bm.edges.layers.int.new('fm_repair_seam')
    verts = []
    for i, p in enumerate(x.positions):
        v = bm.verts.new(Vector(p))
        v[vid] = int(x.vertex_ids[i].view('int32'))
        v[tag] = 2 if x.pinned[i] else 1
        verts.append(v)

    def is_pinned(v):
        return v[tag] == 2
    selected, context = [], []
    skipped_repeated = skipped_duplicate = 0
    for i, tri in enumerate(x.triangles):
        role = int(x.face_role[i])
        a, b, c = (int(t) for t in tri)
        if len({a, b, c}) < 3:
            if role != 1:
                raise ValueError(f'context face {int(x.face_ids[i])} repeats a vertex')
            skipped_repeated += 1
            continue
        try:
            f = bm.faces.new((verts[a], verts[b], verts[c]))
        except ValueError:
            if role != 1:
                raise ValueError(f'context face {int(x.face_ids[i])} duplicates another face')
            skipped_duplicate += 1
            continue
        f[fid] = int(x.face_ids[i].view('int32'))
        (selected if role == 1 else context).append(f)
    if not selected:
        raise ValueError('the window has no selected faces to replace')
    for f in selected:
        f[face_tag] = 1

    # The removed original, kept for the deviation measurement. Indices of new elements are
    # not assigned until updated; the part and seam bookkeeping below relies on them.
    bm.verts.index_update()
    bm.faces.index_update()
    removed_points = [tuple(v.co) for v in bm.verts]
    removed_polys = [[v.index for v in f.verts] for f in selected]
    removed_vertices = {v.index for f in selected for v in f.verts}
    removed_centroids = [f.calc_center_median().copy() for f in selected]
    removed_tree = BVHTree.FromPolygons(removed_points, removed_polys, all_triangles=True)

    # Hole boundary and the direction each removed face walked it.
    def is_seam(e):
        kept = [g for g in e.link_faces if g[face_tag] != 1]
        return bool(kept) or (len(e.link_faces) == 1 and is_pinned(e.verts[0]) and is_pinned(e.verts[1]))

    boundary = {}
    # Each seam half-edge (a -> b, as a removed face walks it) and the next seam half-edge of the
    # hole: rotate around b through the removed faces of this wedge. At a pinch vertex (the
    # window touching itself) this keeps each wedge's loop separate.
    next_seam = {}
    for f in selected:
        for loop in f.loops:
            e = loop.edge
            if not is_seam(e):
                continue
            a, b = loop.vert.index, loop.link_loop_next.vert.index
            boundary.setdefault(tuple(sorted((a, b))), []).append((a, b))
            c = loop.link_loop_next
            for _ in range(256):
                if is_seam(c.edge):
                    break
                radial = [r for r in c.edge.link_loops if r is not c and r.face[face_tag] == 1]
                if not radial:
                    raise ValueError(f'cannot walk the hole boundary around vertex {b}: an inner '
                                     'edge has no other removed face')
                c = radial[0].link_loop_next
            else:
                raise ValueError(f'hole boundary walk around vertex {b} did not terminate')
            next_seam[(a, b)] = (c.vert.index, c.link_loop_next.vert.index)
    # Each window part (selected faces joined across shared edges) must have ONE connected seam: two separate
    # seam components mean a ring-shaped window, and capping each loop would cover whatever the
    # ring encloses.
    parent_of = {}

    def root(x):
        while parent_of.get(x, x) != x:
            parent_of[x] = parent_of.get(parent_of[x], parent_of[x])
            x = parent_of[x]
        return x

    def join(x, y):
        rx, ry = root(x), root(y)
        if rx != ry:
            parent_of[max(rx, ry)] = min(rx, ry)

    # Parts: removed faces joined across shared edges (sheets touching at a vertex stay apart).
    for f in selected:
        for e in f.edges:
            for g in e.link_faces:
                if g[face_tag] == 1 and g is not f:
                    join(('f', f.index), ('f', g.index))
    part_of_half = {}
    for f in selected:
        for loop in f.loops:
            half = (loop.vert.index, loop.link_loop_next.vert.index)
            if half in next_seam:
                part_of_half[half] = root(('f', f.index))
    seam_parent = {}

    def sroot(x):
        while seam_parent.get(x, x) != x:
            x = seam_parent[x]
        return x
    for (a, b), part in part_of_half.items():
        ra, rb = sroot((part, a)), sroot((part, b))
        if ra != rb:
            seam_parent[max(ra, rb)] = min(ra, rb)
    seams_per_window = {}
    for (a, b), part in part_of_half.items():
        seams_per_window.setdefault(part, set()).add(sroot((part, a)))
    split = [len(c) for c in seams_per_window.values() if len(c) > 1]
    if split:
        raise ValueError(f'disconnected seam: {len(split)} window parts have more than one separate seam '
                         f'component ({split}); a ring-shaped window would be capped over what it '
                         'encloses')
    open_inner_edges = sum(
        1 for f in selected for e in f.edges
        if len(e.link_faces) == 1 and tuple(sorted(v.index for v in e.verts)) not in boundary)

    by_index = {v.index: v for v in bm.verts}
    edge_of = {key: bm.edges.get((by_index[key[0]], by_index[key[1]])) for key in boundary}
    boundary_lengths = [e.calc_length() for e in edge_of.values()]
    for e in edge_of.values():
        e[seam_layer] = 1
    bmesh.ops.delete(bm, geom=selected, context='FACES_ONLY')
    wire = [e for e in bm.edges if not e.link_faces and e[seam_layer] != 1]
    if wire:
        bmesh.ops.delete(bm, geom=wire, context='EDGES')
    loose = [v for v in bm.verts if not v.link_edges]
    if loose:
        bmesh.ops.delete(bm, geom=loose, context='VERTS')

    # Loops, over vertex indices of the pre-deletion numbering.
    incident = {}
    for key in boundary:
        for v in key:
            incident.setdefault(v, []).append(key)
    irregular = [v for v, es in incident.items() if len(es) % 2]
    if irregular:
        raise ValueError(f'hole boundary is not a set of loops: {len(irregular)} boundary '
                         'vertices have an odd number of boundary edges')
    unpinned_boundary = [v for v in incident if not is_pinned(by_index[v])]
    if unpinned_boundary:
        raise ValueError(f'{len(unpinned_boundary)} hole boundary vertices are not pinned')
    seen = set()
    loops = []
    for start in sorted(next_seam):
        if start in seen:
            continue
        order = []
        half = start
        while half not in seen:
            seen.add(half)
            order.append(half[0])
            half = next_seam.get(half)
            if half is None:
                raise ValueError('hole boundary loop does not close')
        if half != start:
            raise ValueError('hole boundary walk merged into another loop (inconsistent winding)')
        loops.append(order)
    pinches = sum(1 for es in incident.values() if len(es) > 2)

    if not loops:
        raise ValueError('the selected faces have no hole boundary (a whole closed component); '
                         'remove it explicitly instead of patching')
    median = statistics.median(boundary_lengths)
    # The default lattice spacing of each loop is its own median seam edge, held below the hard
    # maximum so seam-adjacent triangles stay within it where the seam allows.
    spacing = min(target_arg if target_arg is not None else median, 0.85 * max_edge)
    kept_neighbours = {}
    for v in bm.verts:
        if v.index in incident:
            kept_neighbours[v.index] = [e.other_vert(v) for e in v.link_edges]
    loop_reports = []
    for order in loops:
        n = len(order)
        agree = disagree = 0
        for k in range(n):
            u, w = order[k], order[(k + 1) % n]
            for direction in boundary[tuple(sorted((u, w)))]:
                if direction == (u, w):
                    agree += 1
                else:
                    disagree += 1
        if disagree > agree:
            order = list(reversed(order))
        on_loop = set(order)
        fit = {o.index: tuple(o.co) for i in order for o in kept_neighbours.get(i, [])
               if o.index not in on_loop}
        # Each loop's lattice follows its own seam: the median of its seam edges.
        coords = [by_index[i].co for i in order]
        own = statistics.median((coords[k] - coords[(k + 1) % n]).length for k in range(n))
        loop_spacing = min(target_arg if target_arg is not None else own, 0.85 * max_edge)
        points, triangles, report = patch_loop([tuple(c) for c in coords],
                                               list(fit.values()), loop_spacing, shape, max_edge)
        report['lattice_spacing_mm'] = loop_spacing
        created = []
        for p in points:
            v = bm.verts.new(Vector(tuple(float(c) for c in p)))
            v[tag] = 0
            v[vid] = -1
            created.append(v)
        ring = [by_index[i] for i in order] + created
        for tri in triangles:
            corners = [ring[k] for k in tri]
            clash = [g for g in corners[0].link_faces if set(g.verts) == set(corners)]
            if clash:
                raise ValueError(f'a patch triangle would duplicate kept face '
                                 f'{int(clash[0][fid]) & 0xFFFFFFFF} (a fin inside the hole); '
                                 'grow the window over it')
            face = bm.faces.new(corners)
            face[patch_layer] = 1
            face[fid] = -1
        report.update({'winding_votes_kept': max(agree, disagree),
                       'winding_votes_against': min(agree, disagree)})
        loop_reports.append(report)
    if loop_reports:
        loop_reports[0]['pinch_vertices_in_window'] = pinches
    bm.faces.ensure_lookup_table()

    def patch_faces():
        return [f for f in bm.faces if f[patch_layer] == 1]

    def interior_edges():
        return list({e for f in patch_faces() for e in f.edges if e[seam_layer] != 1})

    shapes = sorted({r['shape'] for r in loop_reports})
    shaping = {'requested': shape, 'applied': shapes}
    new_vertices = [v for v in bm.verts if v[tag] == 0]
    patch = patch_faces()
    for v in new_vertices:
        v[vid] = -1
    for f in patch:
        f[fid] = -1
    lengths = [e.calc_length() for e in interior_edges()]

    patch_points = [tuple(v.co) for v in bm.verts]
    bm.verts.index_update()
    patch_tree = BVHTree.FromPolygons(patch_points, [[v.index for v in f.verts] for f in patch],
                                      all_triangles=True)

    def far(tree, points):
        worst = 0.0
        for p in points:
            hit = tree.find_nearest(p)
            if hit[0] is None:
                return float('inf')
            worst = max(worst, hit[3])
        return worst

    to_original = far(removed_tree, [v.co for v in new_vertices]
                      + [f.calc_center_median() for f in patch])
    to_patch = far(patch_tree, [Vector(removed_points[i]) for i in removed_vertices]
                   + removed_centroids)

    mesh = bpy.data.meshes.new('fm_repair_patch_result')
    bm.to_mesh(mesh)
    bm.free()
    for name in ('fm_repair_patch', 'fm_repair_vertex', 'fm_repair_face', 'fm_repair_seam'):
        if name in mesh.attributes:
            mesh.attributes.remove(mesh.attributes[name])
    adapter_io.write_result(x, mesh, {
        'operation': 'delete_planar_cdt_fill_shape',
        'removed_faces': len(selected) + skipped_repeated + skipped_duplicate,
        'removed_repeated_vertex_faces': skipped_repeated,
        'removed_duplicate_faces': skipped_duplicate,
        'context_faces': len(context),
        'open_edges_closed': open_inner_edges,
        'loops': loop_reports,
        'patch_faces': len(patch),
        'patch_new_vertices': len(new_vertices),
        'lattice_spacing_mm': spacing,
        'max_edge_mm_requested': max_edge,
        'boundary_edge_mm': {'min': min(boundary_lengths), 'median': median,
                             'max': max(boundary_lengths)},
        'patch_interior_edge_mm': {'min': min(lengths) if lengths else None,
                                   'median': statistics.median(lengths) if lengths else None,
                                   'max': max(lengths) if lengths else None},
        'deviation_mm_float32': {'patch_to_removed': to_original, 'removed_to_patch': to_patch},
        'shape': shaping,
    })


main()
