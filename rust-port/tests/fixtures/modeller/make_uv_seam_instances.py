#!/usr/bin/env python3
"""Regenerate uv-seam-instances.glb: a synthetic, analytically defined FM00 fixture.

Not a production asset. Standard library only; independent of the Rust test helpers.

Geometry (glTF: metres, +Y up): one axis-aligned cube [0, S]^3 with S = 0.0625 m,
24 vertices (4 per face, so every cube corner is split across three faces with
distinct normals and UVs: hard edges and UV seams), 12 triangles, u16 indices.
Face k (order +X, -X, +Y, -Y, +Z, -Z) occupies UV columns u in [k/8, (k+1)/8],
v in [0, 1]; corners c0..c3 map to (u0,0), (u1,0), (u1,1), (u0,1).
One material "checker-material" uses baseColorTexture 0 -> image 0 "checker",
a 2x2 RGBA PNG: (0,0)=red, (1,0)=green, (0,1)=blue, (1,1)=white alpha 128.
Two instances of mesh 0:
  node 0 "cube-origin"    no transform;
  node 1 "cube-stretched" column-major matrix: scale Y by 2, translate X by 0.125 m.
Canonical (Z-up mm) world bounds: min [0, -62.5, 0], max [187.5, 0, 125].
"""
import hashlib
import json
import pathlib
import struct
import zlib

S = 0.0625
OUT = pathlib.Path(__file__).with_name("uv-seam-instances.glb")

FACES = [  # outward normal, four corners counter-clockwise seen from outside
    ((1, 0, 0), [(S, 0, 0), (S, S, 0), (S, S, S), (S, 0, S)]),
    ((-1, 0, 0), [(0, 0, 0), (0, 0, S), (0, S, S), (0, S, 0)]),
    ((0, 1, 0), [(0, S, 0), (0, S, S), (S, S, S), (S, S, 0)]),
    ((0, -1, 0), [(0, 0, 0), (S, 0, 0), (S, 0, S), (0, 0, S)]),
    ((0, 0, 1), [(0, 0, S), (S, 0, S), (S, S, S), (0, S, S)]),
    ((0, 0, -1), [(0, 0, 0), (0, S, 0), (S, S, 0), (S, 0, 0)]),
]


def sub(a, b):
    return tuple(x - y for x, y in zip(a, b))


def cross(a, b):
    return (a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0])


def png_rgba(width, height, rows):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    raw = b"".join(b"\x00" + bytes(v for px in row for v in px) for row in rows)
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9))
            + chunk(b"IEND", b""))


def main():
    positions, normals, uvs, indices = [], [], [], []
    for k, (normal, corners) in enumerate(FACES):
        # Generator self-check: triangle winding agrees with the declared outward normal.
        for tri in ((0, 1, 2), (0, 2, 3)):
            n = cross(sub(corners[tri[1]], corners[tri[0]]), sub(corners[tri[2]], corners[tri[0]]))
            assert sum(a * b for a, b in zip(n, normal)) > 0, (k, tri)
        base = len(positions)
        u0, u1 = k / 8, (k + 1) / 8
        for corner, uv in zip(corners, [(u0, 0), (u1, 0), (u1, 1), (u0, 1)]):
            positions.append(corner)
            normals.append(normal)
            uvs.append(uv)
        indices += [base, base + 1, base + 2, base, base + 2, base + 3]

    png = png_rgba(2, 2, [[(255, 0, 0, 255), (0, 255, 0, 255)], [(0, 0, 255, 255), (255, 255, 255, 128)]])

    bin_ = bytearray()
    views = []

    def view(data, target=None):
        while len(bin_) % 4:
            bin_.append(0)
        v = {"buffer": 0, "byteOffset": len(bin_), "byteLength": len(data)}
        if target:
            v["target"] = target
        bin_.extend(data)
        views.append(v)
        return len(views) - 1

    pos_view = view(b"".join(struct.pack("<3f", *p) for p in positions), 34962)
    nrm_view = view(b"".join(struct.pack("<3f", *n) for n in normals), 34962)
    uv_view = view(b"".join(struct.pack("<2f", *t) for t in uvs), 34962)
    idx_view = view(struct.pack(f"<{len(indices)}H", *indices), 34963)
    img_view = view(png)

    doc = {
        "asset": {"version": "2.0", "generator": "make_uv_seam_instances.py"},
        "scene": 0,
        "scenes": [{"nodes": [0, 1]}],
        "nodes": [
            {"name": "cube-origin", "mesh": 0},
            {"name": "cube-stretched", "mesh": 0,
             "matrix": [1, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1, 0, 0.125, 0, 0, 1]},
        ],
        "meshes": [{"name": "seam-cube", "primitives": [{
            "attributes": {"POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2},
            "indices": 3, "material": 0, "mode": 4}]}],
        "materials": [{"name": "checker-material",
                       "pbrMetallicRoughness": {"baseColorTexture": {"index": 0},
                                                "metallicFactor": 0.0, "roughnessFactor": 1.0}}],
        "textures": [{"source": 0, "sampler": 0}],
        "samplers": [{"magFilter": 9728, "minFilter": 9728, "wrapS": 33071, "wrapT": 33071}],
        "images": [{"name": "checker", "mimeType": "image/png", "bufferView": img_view}],
        "accessors": [
            {"bufferView": pos_view, "componentType": 5126, "count": len(positions), "type": "VEC3",
             "min": [0, 0, 0], "max": [S, S, S]},
            {"bufferView": nrm_view, "componentType": 5126, "count": len(normals), "type": "VEC3"},
            {"bufferView": uv_view, "componentType": 5126, "count": len(uvs), "type": "VEC2"},
            {"bufferView": idx_view, "componentType": 5123, "count": len(indices), "type": "SCALAR"},
        ],
        "bufferViews": views,
        "buffers": [{"byteLength": len(bin_)}],
    }
    body = json.dumps(doc, separators=(",", ":")).encode()
    body += b" " * (-len(body) % 4)
    bin_padded = bytes(bin_) + b"\x00" * (-len(bin_) % 4)
    total = 12 + 8 + len(body) + 8 + len(bin_padded)
    glb = (struct.pack("<III", 0x46546C67, 2, total)
           + struct.pack("<II", len(body), 0x4E4F534A) + body
           + struct.pack("<II", len(bin_padded), 0x004E4942) + bin_padded)
    OUT.write_bytes(glb)
    print(json.dumps({"path": OUT.name, "bytes": len(glb), "sha256": hashlib.sha256(glb).hexdigest(),
                      "png_bytes": len(png), "png_sha256": hashlib.sha256(png).hexdigest()}))


if __name__ == "__main__":
    main()
