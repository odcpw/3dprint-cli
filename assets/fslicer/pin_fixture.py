#!/usr/bin/env python3
"""Deterministic, explicit software fixture: two closed meshes, no donor algorithms.

The fixture declaration binds intended model/pin identities independently of emitted
G-code roles. This is geometry for an offline oracle, never physical validation.
"""
import json
from pathlib import Path
import xml.etree.ElementTree as ET
import zipfile

NS = 'http://schemas.microsoft.com/3dmanufacturing/core/2015/02'


def extrude_y(polygon, triangles, y0, y1):
    n = len(polygon)
    vertices = [(x, y, z) for y in (y0, y1) for x, z in polygon]
    faces = list(triangles) + [(a+n, c+n, b+n) for a, b, c in triangles]
    for i in range(n):
        j = (i+1) % n
        faces.extend([(i, i+n, j+n), (i, j+n, j)])
    return vertices, faces


def meshes():
    # Counterclockwise in X/Z, whose normal points -Y. No overlapping solid boxes.
    model = extrude_y([(100, 0), (104, 0), (104, 6.04), (116, 6.04),
                       (116, 8.04), (100, 8.04)],
                      [(0, 1, 2), (0, 2, 5), (2, 3, 4), (2, 4, 5)], 100, 108)
    pins = extrude_y([(112, 0), (114, 0), (114, 5.8), (112, 5.8)],
                     [(0, 1, 2), (0, 2, 3)], 102, 106)
    return [('model', *model), ('designed_pins', *pins)]


def write_fixture(destination):
    ET.register_namespace('', NS)
    tag = lambda name: '{' + NS + '}' + name
    model = ET.Element(tag('model'), unit='millimeter')
    resources = ET.SubElement(model, tag('resources'))
    build = ET.SubElement(model, tag('build'))
    for oid, (name, vertices, faces) in enumerate(meshes(), 1):
        obj = ET.SubElement(resources, tag('object'), id=str(oid), name=name, type='model')
        mesh = ET.SubElement(obj, tag('mesh'))
        verts = ET.SubElement(mesh, tag('vertices'))
        for x, y, z in vertices:
            ET.SubElement(verts, tag('vertex'), x=str(x), y=str(y), z=str(z))
        tris = ET.SubElement(mesh, tag('triangles'))
        for a, b, c in faces:
            ET.SubElement(tris, tag('triangle'), v1=str(a), v2=str(b), v3=str(c))
        ET.SubElement(build, tag('item'), objectid=str(oid))
    members = {
        '3D/3dmodel.model': ET.tostring(model, encoding='utf-8', xml_declaration=True),
        '[Content_Types].xml': b'<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/></Types>',
        '_rels/.rels': b'<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>'}
    with zipfile.ZipFile(destination, 'x', zipfile.ZIP_DEFLATED) as archive:
        for name, data in members.items():
            info = zipfile.ZipInfo(name, (2026, 9, 26, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, data)


if __name__ == '__main__':
    import sys
    write_fixture(Path(sys.argv[1]))
