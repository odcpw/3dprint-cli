"""FModeller adapter script: a rolling-ball fillet where a sculpture meets a flat base top.

Window mode only. The window is the join band the modeller selected natively: every face with a
corner within `band_width_mm` of the line where the sculpture surface meets the base top plane
z = `plane_z_mm`. The window boundary is pinned and must come back exactly.

Construction (mesh-local millimetres):
1. Classify window faces: plane faces lie on z = plane_z_mm with an upward normal; wall faces are
   the other faces at or above the plane. Join vertices sit on edges between the two.
2. Spine: for every join vertex, march a ball of radius `radius_mm` resting on the plane
   (centre at plane_z_mm + radius_mm) horizontally away from the wall along the wall normal until
   its nearest wall point is exactly radius_mm away (bisection on a BVH of the wall faces). The
   ball touches the plane below its centre and the wall at that nearest point.
3. Refine: split interior window edges longer than `max_edge_mm` that pass within the fillet's
   reach of the join. Window boundary edges are never split.
4. Project: an unpinned vertex inside the corner wedge of its spine ball (between the plane and
   wall contact directions, beyond the ball, within the corner distance) moves onto the ball
   surface. That is the closing of the solid by a ball of radius radius_mm: material is added in
   the concave corner and nowhere else.

A pinned vertex that would have to move means the band is too narrow for the radius; the script
then refuses rather than leave a step. The modeller decides acceptance: exact boundary,
unchanged faces outside the band, FM04 topology and self-intersection checks. A rendered blend is
not a strength claim.
"""
import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import adapter_io  # noqa: E402

import bmesh  # noqa: E402
import numpy as np  # noqa: E402
from mathutils import Vector  # noqa: E402
from mathutils.bvhtree import BVHTree  # noqa: E402
from mathutils.kdtree import KDTree  # noqa: E402
from mathutils.geometry import delaunay_2d_cdt  # noqa: E402



def positive(args, name, default=None):
    value = args.get(name, default)
    if not isinstance(value, (int, float)) or isinstance(value, bool) or not math.isfinite(value) \
            or value <= 0:
        raise ValueError(f'{name} must be a positive finite number of millimetres')
    return float(value)


def retriangulate_plane(bm, plane, join_kd, reach, h, z32, vid):
    faces = [f for f in bm.faces if f in plane]
    if not faces:
        return 0
    verts = []
    index = {}
    for f in faces:
        for v in f.verts:
            if v not in index:
                index[v] = len(verts)
                verts.append(v)
    boundary = []
    for f in faces:
        for e in f.edges:
            if sum(1 for g in e.link_faces if g in plane) == 1:
                boundary.append(e)
    # Region membership by a BVH over the original plane triangles (2D at z = z32).
    coords = [v.co.copy() for v in verts]
    bvh = BVHTree.FromPolygons(coords, [[index[v] for v in f.verts] for f in faces])
    down = Vector((0.0, 0.0, -1.0))

    def inside(p):
        """Whether a point of the plane lies on an original base-top triangle (vertical ray)."""
        hit = bvh.ray_cast(Vector((p.x, p.y, z32 + 1.0)), down, 2.0)
        return hit[0] is not None
    vkd = KDTree(len(verts) + sum(max(1, int(e.calc_length() / (0.25 * h))) for e in boundary))
    count = 0
    for v in verts:
        vkd.insert(v.co, count)
        count += 1
    for e in boundary:
        a, b = e.verts[0].co, e.verts[1].co
        k = max(1, int(e.calc_length() / (0.25 * h)))
        for i in range(k):
            vkd.insert(a.lerp(b, (i + 0.5) / k), count)
            count += 1
    vkd.balance()
    lo = [min(v.co[i] for v in verts) for i in range(2)]
    hi = [max(v.co[i] for v in verts) for i in range(2)]
    points = []
    nx = int((hi[0] - lo[0]) / h) + 1
    ny = int((hi[1] - lo[1]) / h) + 1
    for i in range(nx + 1):
        for j in range(ny + 1):
            p = Vector((lo[0] + i * h, lo[1] + j * h, z32))
            if join_kd.find(p)[2] > reach:
                continue
            if not inside(p):
                continue
            if vkd.find(p)[2] < 0.5 * h:
                continue
            points.append(p)
    origin = Vector((0.5 * (lo[0] + hi[0]), 0.5 * (lo[1] + hi[1])))
    coords2 = [Vector((v.co.x, v.co.y)) - origin for v in verts] + \
        [Vector((p.x, p.y)) - origin for p in points]
    edges = [(index[e.verts[0]], index[e.verts[1]]) for e in boundary]
    out_coords, _out_edges, out_faces, orig_verts, _oe, _of = delaunay_2d_cdt(
        coords2, edges, [], 0, 1e-12 * max(1.0, max(hi[0] - lo[0], hi[1] - lo[1])))
    if len(out_coords) != len(coords2) or any(len(o) != 1 for o in orig_verts):
        raise ValueError('plane re-triangulation merged or added vertices; refusing')
    new_verts = []
    for p in points:
        v = bm.verts.new(p)
        v[vid] = -1
        new_verts.append(v)
    all_verts = verts + new_verts
    # Inside/outside by connected components across non-constraint edges: the constrained
    # boundary separates the region from holes and the hull, so one robust test per component
    # (at its largest triangle) classifies every sliver with it.
    out_index = [o[0] for o in orig_verts]  # output vertex -> input index
    in_to_out = {i: k for k, i in enumerate(out_index)}
    constrained = {tuple(sorted((in_to_out[a], in_to_out[b]))) for a, b in edges}
    by_edge = {}
    for t, tri in enumerate(out_faces):
        for e in range(3):
            by_edge.setdefault(tuple(sorted((tri[e], tri[(e + 1) % 3]))), []).append(t)
    component = [-1] * len(out_faces)
    components = []
    for seed in range(len(out_faces)):
        if component[seed] >= 0:
            continue
        stack = [seed]
        component[seed] = len(components)
        members = []
        while stack:
            t = stack.pop()
            members.append(t)
            tri = out_faces[t]
            for e in range(3):
                key = tuple(sorted((tri[e], tri[(e + 1) % 3])))
                if key in constrained:
                    continue
                for u in by_edge[key]:
                    if component[u] < 0:
                        component[u] = len(components)
                        stack.append(u)
        components.append(members)

    def corners_of(tri):
        return [all_verts[out_index[i]] for i in tri]

    def area2(c):
        a, b, d = (v.co for v in c)
        return (b.x - a.x) * (d.y - a.y) - (b.y - a.y) * (d.x - a.x)

    rows = []
    for members in components:
        largest = max(members, key=lambda t: abs(area2(corners_of(out_faces[t]))))
        c = corners_of(out_faces[largest])
        if not inside((c[0].co + c[1].co + c[2].co) / 3.0):
            continue  # a hole, or outside the band's base top
        for t in members:
            corners = corners_of(out_faces[t])
            a = area2(corners)
            if a < 0:
                corners = [corners[0], corners[2], corners[1]]
            elif a == 0:
                raise ValueError('plane re-triangulation produced a zero-area triangle')
            rows.append(corners)
    used = {v for corners in rows for v in corners}
    if any(v not in used for v in verts):
        raise ValueError('plane re-triangulation dropped an original base-top vertex; refusing')
    face_id = bm.faces.layers.int.get(adapter_io.FACE_ID)
    origin_id = faces[0][face_id] if face_id is not None else None
    bmesh.ops.delete(bm, geom=faces, context='FACES_ONLY')
    for corners in rows:
        f = bm.faces.new(corners)
        if face_id is not None:
            f[face_id] = origin_id
    loose = [e for e in bm.edges if not e.link_faces]
    if loose:
        bmesh.ops.delete(bm, geom=loose, context='EDGES')
    for v in new_verts:
        if v.is_valid and not v.link_faces:
            bm.verts.remove(v)
    bm.normal_update()
    return sum(1 for v in new_verts if v.is_valid)


def main():
    x = adapter_io.load()
    if x.mode != 'window':
        raise ValueError('adapter_join_fillet runs in window mode only')
    adapter_io.require_args(
        x.args, ('radius_mm', 'plane_z_mm', 'band_width_mm', 'max_edge_mm', 'max_faces'))
    r = positive(x.args, 'radius_mm')
    band = positive(x.args, 'band_width_mm')
    h = positive(x.args, 'max_edge_mm')
    zp = x.args.get('plane_z_mm')
    if not isinstance(zp, (int, float)) or isinstance(zp, bool) or not math.isfinite(zp):
        raise ValueError('plane_z_mm must be finite')
    max_faces = x.args.get('max_faces')
    if not isinstance(max_faces, int) or isinstance(max_faces, bool) or max_faces < 1:
        raise ValueError('max_faces must be a positive integer')
    if band <= r:
        raise ValueError('band_width_mm must exceed radius_mm')

    mesh = adapter_io.build_mesh(x)
    bm = bmesh.new()
    bm.from_mesh(mesh)
    bm.verts.ensure_lookup_table()
    bm.faces.ensure_lookup_table()
    bm.normal_update()
    vid = bm.verts.layers.int.get(adapter_io.VERTEX_ID)
    pinned = {v for v in bm.verts if x.pinned[v.index]}
    faces_in = len(bm.faces)

    # Float32 resolution of the plane height: Blender holds coordinates as float32.
    z32 = float(np.float32(zp))
    tol = 4.0 * float(np.finfo(np.float32).eps) * max(1.0, abs(zp))

    def on_plane(f):
        return f.normal.z > 0.0 and all(abs(v.co.z - z32) <= tol for v in f.verts)

    plane = {f for f in bm.faces if on_plane(f)}
    wall = {f for f in bm.faces
            if f not in plane and min(v.co.z for v in f.verts) >= z32 - tol}
    if not plane or not wall:
        raise ValueError(f'window has {len(plane)} base-top faces and {len(wall)} wall faces at '
                         f'z={zp}; a join needs both')
    join = {}
    for e in bm.edges:
        lf = e.link_faces
        if len(lf) != 2:
            continue
        a, b = lf
        if (a in plane) == (b in plane):
            continue
        w = a if b in plane else b
        if w in wall:
            for v in e.verts:
                join.setdefault(v, set()).add(w)
    if not join:
        raise ValueError('no edge joins a base-top face to a wall face in the window')

    # Wall BVH over the original (unrefined) wall faces.
    wall_list = [f for f in bm.faces if f in wall]
    index = {}
    coords = []
    polys = []
    for f in wall_list:
        row = []
        for v in f.verts:
            if v not in index:
                index[v] = len(coords)
                coords.append(v.co.copy())
            row.append(index[v])
        polys.append(row)
    bvh = BVHTree.FromPolygons(coords, polys)

    down = Vector((0.0, 0.0, -1.0))
    skipped_vertical = 0
    uncovered = []

    def clear(origin, d):
        """March a ball resting on the plane from origin along d until it clears the wall."""
        def gap(t):
            c = Vector((origin.x + t * d.x, origin.y + t * d.y, z32 + r))
            hit, _normal, _face, dist = bvh.find_nearest(c)
            return (math.inf if hit is None else dist) - r, c, hit

        if gap(band)[0] < 0:
            return None
        g = gap(0.0)
        if g[0] >= 0:
            return g[1], g[2]
        lo, hi = 0.0, band
        for _ in range(48):
            mid = 0.5 * (lo + hi)
            if gap(mid)[0] < 0:
                lo = mid
            else:
                hi = mid
        g = gap(hi)
        return (g[1], g[2]) if g[2] is not None else None

    # March directions: area-weighted wall normals, averaged over the join within one radius so
    # a wrinkled generated wall does not scatter neighbouring balls.
    raw = {}
    for v, faces in join.items():
        n = Vector((0.0, 0.0, 0.0))
        for f in faces:
            n += f.normal * f.calc_area()
        raw[v] = Vector((n.x, n.y, 0.0))
    raw_kd = KDTree(len(join))
    raw_list = list(join)
    for k, v in enumerate(raw_list):
        raw_kd.insert(v.co, k)
    raw_kd.balance()
    direction = {}
    ball = {}
    for v in join:
        n = sum((raw[raw_list[k]] for _co, k, _d in raw_kd.find_range(v.co, r)),
                Vector((0.0, 0.0, 0.0)))
        d = Vector((n.x, n.y, 0.0))
        if d.length <= 1e-9 * max(1.0, n.length):
            skipped_vertical += 1
            continue
        d.normalize()
        direction[v] = d
        placed = clear(v.co, d)
        if placed is None:
            # A crevice narrower than the ball (or a band too narrow to clear the wall): no ball
            # rests here, so this part of the join keeps its sharp corner. Reported, not hidden.
            uncovered.append(tuple(round(c, 4) for c in v.co))
            continue
        ball[v] = placed[0]
    if not ball:
        raise ValueError('no spine ball could be placed at the join')
    # The spine follows the join: neighbouring join vertices along join edges.
    neighbours = {v: [] for v in join}
    for e in bm.edges:
        a, b = e.verts
        if a in join and b in join:
            lf = e.link_faces
            if len(lf) == 2 and (lf[0] in plane) != (lf[1] in plane):
                neighbours[a].append(b)
                neighbours[b].append(a)
    # Smooth the spine along the join, then clear every smoothed ball off the wall again, so
    # the fillet follows the join without the generated wall's wrinkles; it never cuts the wall.
    for _ in range(4):
        moved_centres = {}
        for v, c in ball.items():
            around = [ball[u] for u in neighbours[v] if u in ball]
            if len(around) == 2:
                moved_centres[v] = c * 0.5 + (around[0] + around[1]) * 0.25
        ball.update(moved_centres)
    spine = {}
    widest = 0.0
    for v, c in ball.items():
        placed = clear(c, direction[v])
        if placed is None:
            uncovered.append(tuple(round(x, 4) for x in v.co))
            continue
        spine[v] = (placed[0], placed[1], direction[v])
        widest = max(widest, (Vector((placed[0].x, placed[0].y, 0.0))
                              - Vector((v.co.x, v.co.y, 0.0))).length)
    if not spine:
        raise ValueError('no spine ball could be placed at the join')
    segments = []
    for v in spine:
        segments.append((v, v))
        for u in neighbours[v]:
            if u in spine and u.index < v.index:
                segments.append((u, v))
    seg_kd = KDTree(len(segments))
    for k, (a, b) in enumerate(segments):
        seg_kd.insert((spine[a][0] + spine[b][0]) * 0.5, k)
    seg_kd.balance()

    def nearest_on_spine(p):
        """Closest point of the spine polyline, with its interpolated contact and direction."""
        best = None
        for _co, k, _d in seg_kd.find_n(p, 8):
            a, b = segments[k]
            (ca, wa, da), (cb, wb, db) = spine[a], spine[b]
            ab = cb - ca
            length2 = ab.dot(ab)
            t = 0.0 if length2 == 0.0 else max(0.0, min(1.0, (p - ca).dot(ab) / length2))
            q = ca + ab * t
            dist = (p - q).length
            if best is None or dist < best[0]:
                d = da.lerp(db, t)
                if d.length > 0.0:
                    d.normalize()
                best = (dist, q, wa.lerp(wb, t), d)
        return best

    # Refinement inside the fillet's reach of the join, without touching the window boundary:
    # the wall is cut by horizontal contour planes max_edge_mm apart up to just above the
    # highest wall contact; the base top is re-triangulated below.
    reach = widest + r + h
    join_kd = KDTree(len(join))
    for i, v in enumerate(join):
        join_kd.insert(v.co, i)
    join_kd.balance()
    top = max(w.z for _c, w, _d in spine.values()) - z32 + h
    levels = int(math.ceil(top / h))
    boundary_before = sorted(
        tuple(sorted((tuple(v.co) for v in e.verts))) for e in bm.edges if len(e.link_faces) == 1)
    known = set(bm.verts)
    plane_now = set(plane)
    for k in range(1, levels + 1):
        z = z32 + k * h
        walls = [f for f in bm.faces if f not in plane_now]
        geom = set(walls)
        for f in walls:
            geom.update(f.edges)
            geom.update(f.verts)
        # A vertex within float32 resolution of the contour counts as on it, so a contour
        # through an existing ring of vertices adds nothing instead of zero-length pieces.
        bmesh.ops.bisect_plane(bm, geom=list(geom), dist=tol, plane_co=(0.0, 0.0, z),
                               plane_no=(0.0, 0.0, 1.0), clear_outer=False, clear_inner=False)
        for v in bm.verts:
            if v not in known:
                v[vid] = -1  # a new vertex has no parent; never an interpolated ID
                known.add(v)
    ngons = [f for f in bm.faces if len(f.verts) > 3]
    if ngons:
        bmesh.ops.triangulate(bm, faces=ngons, quad_method='BEAUTY', ngon_method='BEAUTY')
    boundary_after = sorted(
        tuple(sorted((tuple(v.co) for v in e.verts))) for e in bm.edges if len(e.link_faces) == 1)
    if boundary_after != boundary_before:
        raise ValueError('a wall contour would split the window boundary; widen band_width_mm')
    passes = levels

    # The base top inside the band is re-triangulated as a constrained Delaunay triangulation
    # with a grid of interior points at max_edge_mm spacing within reach of the join. Its
    # boundary (join edges, window boundary) is constrained and kept edge for edge.
    steiner = retriangulate_plane(bm, plane_now, join_kd, reach, h, z32, vid)

    # Projection onto the spine balls.
    moved = 0
    max_move = 0.0
    pinned_hits = 0
    pinned_worst = 0.0
    eps32 = 4.0 * float(np.finfo(np.float32).eps)
    targets = []
    for v in bm.verts:
        # The nearest ball centre gives the nearest point of the union of balls, which is never
        # inside another ball: projecting there follows the closing surface without folding
        # one ball's patch through its neighbour's.
        best = None
        dist, c, w, d = nearest_on_spine(v.co)
        b = w - c
        if b.length > 0.0 and dist > r:
            b.normalize()
            dv = v.co - c
            # The corner of the spine at its nearest point: below the higher of the centre and
            # the wall contact, on the wall side (against the march direction), and no farther
            # than where the two tangents meet. The nearest point of this continuous pipe of
            # balls is never inside another ball, so neighbouring patches cannot fold.
            ab = down.dot(b)
            corner = r / math.cos(0.5 * math.acos(max(-1.0, min(1.0, ab))))
            if (dv.z <= max(0.0, w.z - c.z) and dv.x * -d.x + dv.y * -d.y >= 0.0
                    and dist <= corner * (1.0 + 1e-6) + eps32 * max(1.0, dist)):
                best = (0.0, c + dv * (r / dist))
        if best is None:
            continue
        move = (best[1] - v.co).length
        if v in pinned:
            if move > eps32 * max(1.0, v.co.length):
                pinned_hits += 1
                pinned_worst = max(pinned_worst, move)
            continue
        targets.append((v, best[1], move))
    if pinned_hits:
        raise ValueError(
            f'{pinned_hits} pinned window-boundary vertices lie inside the fillet (worst would move '
            f'{pinned_worst:.4f} mm); widen band_width_mm or reduce radius_mm')
    original = {}
    for v, target, move in targets:
        original[v] = v.co.copy()
        v.co = target
    # Where neighbouring balls disagree (a crevice, an undercut, a wrinkled wall) the moved patch
    # can cross itself. Such spots go back to their original sharp corner, growing the reverted
    # region until the patch has no crossing triangles. Reported, never hidden; the modeller's
    # FM04 intersection check remains the gate.
    reverted = 0
    reverted_spots = []
    radius = 2.0 * r
    for _ in range(12):
        bm.faces.ensure_lookup_table()
        tree = BVHTree.FromBMesh(bm)
        crossing = set()
        for fi, fj in tree.overlap(tree):
            if fi == fj:
                continue
            a_face, b_face = bm.faces[fi], bm.faces[fj]
            if set(a_face.verts) & set(b_face.verts):
                continue
            crossing.add(a_face)
            crossing.add(b_face)
        if not crossing:
            break
        spots = KDTree(3 * len(crossing))
        for k, f in enumerate(crossing):
            for j, v in enumerate(f.verts):
                spots.insert(v.co, 3 * k + j)
        spots.balance()
        for f in crossing:
            spot = tuple(round(x) for x in f.calc_center_median())
            if spot not in reverted_spots:
                reverted_spots.append(spot)
        for v, co in list(original.items()):
            if spots.find(v.co)[2] <= radius or spots.find(co)[2] <= radius:
                v.co = co
                del original[v]
                reverted += 1
        radius *= 1.5
    else:
        raise ValueError('the fillet patch still crosses itself after reverting; nothing published')
    for v, co in original.items():
        moved += 1
        max_move = max(max_move, (v.co - co).length)
    if moved == 0:
        raise ValueError('no vertex lies in the join corner; nothing to blend')
    ngons = [f for f in bm.faces if len(f.verts) > 3]
    if ngons:
        bmesh.ops.triangulate(bm, faces=ngons)
    # The patch must be a manifold surface with exactly the window's boundary.
    nonmanifold = [e for e in bm.edges if len(e.link_faces) > 2]
    final_boundary = sorted(
        tuple(sorted((tuple(v.co) for v in e.verts))) for e in bm.edges if len(e.link_faces) == 1)
    if nonmanifold or final_boundary != boundary_before:
        extra = sorted(set(final_boundary) - set(boundary_before))[:4]
        raise ValueError(f'fillet patch is not closed against the window boundary: '
                         f'{len(nonmanifold)} non-manifold edges, open edges near {extra}')
    bm.to_mesh(mesh)
    faces_out = len(bm.faces)
    verts_new = sum(1 for v in bm.verts if v[vid] == -1)
    bm.free()
    adapter_io.write_result(x, mesh, {
        'operation': 'rolling_ball_fillet',
        'radius_mm': r, 'plane_z_mm': zp, 'band_width_mm': band, 'max_edge_mm': h,
        'plane_faces': len(plane), 'wall_faces': len(wall), 'join_vertices': len(join),
        'spine_balls': len(spine), 'spine_segments': len(segments), 'skipped_vertical_join_vertices': skipped_vertical,
        'widest_contact_offset_mm': widest, 'refinement_passes': passes,
        'faces_in': faces_in, 'faces_out': faces_out, 'new_vertices': verts_new,
        'moved_vertices': moved, 'max_vertex_move_mm': max_move,
        'pinned_vertices': len(pinned), 'plane_steiner_points': steiner,
        'uncovered_join_vertices': len(uncovered), 'uncovered_examples': uncovered[:16],
        'reverted_vertices': reverted, 'reverted_spot_count': len(reverted_spots),
        'reverted_spots_mm': reverted_spots[:32],
    })


main()
