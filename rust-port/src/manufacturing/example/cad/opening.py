# Software test geometry: a square ring, 10 mm outside, 4 mm opening, 2 mm high.
# This is a declared target, not a CAD-validation or physical-print record.
from pathlib import Path
outer = [(-5,-5),(5,-5),(5,5),(-5,5)]
inner = [(-2,-2),(2,-2),(2,2),(-2,2)]
quads = []
for i in range(4):
    j=(i+1)%4
    a,b,c,d=outer[i],outer[j],inner[j],inner[i]
    quads += [[(*a,2),(*b,2),(*c,2),(*d,2)], [(*d,0),(*c,0),(*b,0),(*a,0)],
              [(*a,0),(*b,0),(*b,2),(*a,2)], [(*c,0),(*d,0),(*d,2),(*c,2)]]
lines=['solid opening']
for q in quads:
    for tri in [(q[0],q[1],q[2]),(q[0],q[2],q[3])]:
        lines += ['facet normal 0 0 0','outer loop']
        lines += ['vertex %s %s %s' % v for v in tri]
        lines += ['endloop','endfacet']
lines += ['endsolid opening']
Path(__file__).with_suffix('.stl').write_text('\n'.join(lines)+'\n')
