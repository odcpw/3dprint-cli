"""External tool envelope primitives, millimetres, origin at nozzle contact plane.

This is a geometry library, not a print dispatcher or a G-code interpreter.
Radial bands are conservative in every XY yaw. Missing exterior components keep
assessments unchecked, even when the known surfaces clear. No internal parts are
needed. Capsule tests cover complete line segments, not just endpoints.
"""
import math


def validate(profile):
    if profile.get('schema') != '3dp/tool-envelope/1' or profile.get('units') != 'mm':
        raise ValueError('Unsupported envelope schema or units')
    if profile.get('frame', {}).get('origin') != 'nozzle_tip':
        raise ValueError('Envelope must be registered at nozzle_tip')
    if not profile.get('components'):
        raise ValueError('Empty envelope cannot establish clearance')
    for component in profile['components']:
        if component['status'] not in ('nominal_cad', 'photo_estimate', 'unresolved'):
            raise ValueError('Unknown component evidence status')
        for band in component.get('bands', []):
            if len(band) not in (4,6):
                raise ValueError('Bands have four solid or six annular coordinates')
            z0,z1,r0,r1=band[:4]
            i0,i1=band[4:] if len(band)==6 else (0.,0.)
            if not all(math.isfinite(x) for x in band) or not (0 <= z0 < z1 and 0 <= i0 <= r0 and 0 <= i1 <= r1):
                raise ValueError('Invalid axial envelope band')
        if component['status'] in ('nominal_cad','photo_estimate') and not component.get('bands'):
            raise ValueError('Resolved component must contain geometry')
    return profile


def radius_between(profile, low, high):
    """Largest occupied radial extent over an axial interval; None if empty."""
    best = None
    for component in profile['components']:
        for band in component.get('bands', []):
            z0,z1,r0,r1=band[:4]
            a,b=max(z0,low),min(z1,high)
            if a > b:
                continue
            at=lambda z:r0+(r1-r0)*(z-z0)/(z1-z0)
            r=max(at(a),at(b))
            if best is None or r > best[0]:
                best=(r,component['id'])
    return best


def point_segment(p,a,b):
    v=[b[i]-a[i] for i in range(2)];q=sum(x*x for x in v)
    t=max(0.,min(1.,sum((p[i]-a[i])*v[i] for i in range(2))/q)) if q else 0.
    return math.hypot(*(p[i]-a[i]-t*v[i] for i in range(2)))


def segment_distance(a,b,c,d):
    cross=lambda p,q,r:(q[0]-p[0])*(r[1]-p[1])-(q[1]-p[1])*(r[0]-p[0])
    boxes=all(max(min(a[i],b[i]),min(c[i],d[i])) <= min(max(a[i],b[i]),max(c[i],d[i])) for i in range(2))
    if boxes and cross(a,b,c)*cross(a,b,d)<=0 and cross(c,d,a)*cross(c,d,b)<=0:
        return 0.
    return min(point_segment(a,c,d),point_segment(b,c,d),point_segment(c,a,b),point_segment(d,a,b))


def sweep_against_bead(profile, start, end, bead, *, xy_margin=.2, z_margin=.05):
    """Conservative swept clearance to one ALREADY deposited capsule/slab.

    bead = {start:[x,y,z], end:[x,y,z], width, height}. Depositing bead is not
    passed as its own obstacle. Only strictly higher pre-existing material is
    forbidden here; surface contact below the tip belongs to extrusion physics.
    For sloped moves the axial interval is conservatively combined with the
    entire XY segment; this may overreject, never just sample past a collision.
    """
    validate(profile)
    if any(len(p)!=3 for p in (start,end,bead['start'],bead['end'])):
        raise ValueError('XYZ points required')
    values=[*start,*end,*bead['start'],*bead['end'],bead['width'],bead['height'],xy_margin,z_margin]
    if not all(math.isfinite(x) for x in values) or min(bead['width'],bead['height'])<=0 or min(xy_margin,z_margin)<0:
        raise ValueError('Nonfinite geometry, invalid bead or negative allowance')
    top=max(bead['start'][2],bead['end'][2]);bottom=min(bead['start'][2],bead['end'][2])-bead['height']
    if top <= min(start[2],end[2])+1e-8:
        return {'known_geometry_clear':True,'minimum_margin_mm':None,'limiting_component':None}
    low=max(0.,bottom-max(start[2],end[2])-z_margin)
    high=top-min(start[2],end[2])+z_margin
    nearest=segment_distance(start,end,bead['start'],bead['end'])
    farthest=max(math.dist(a[:2],b[:2]) for a in (start,end) for b in (bead['start'],bead['end']))
    allowance=bead['width']/2+xy_margin
    best=None
    for component in profile['components']:
        for band in component.get('bands',[]):
            z0,z1,r0,r1=band[:4];i0,i1=band[4:] if len(band)==6 else (0.,0.)
            a,b=max(z0,low),min(z1,high)
            if a>b:continue
            at=lambda u,v,z:u+(v-u)*(z-z0)/(z1-z0)
            outer=max(at(r0,r1,a),at(r0,r1,b))
            inner=min(at(i0,i1,a),at(i0,i1,b))
            # Outside the outer boundary OR wholly inside the aperture is clear.
            # Overapproximating the radial/Z intervals is conservative for slopes.
            margin=max(nearest-outer-allowance,inner-farthest-allowance)
            if best is None or margin<best[0]:best=(margin,component['id'])
    if best is None:
        return {'known_geometry_clear':True,'minimum_margin_mm':None,'limiting_component':None}
    margin,component=best
    return {'known_geometry_clear':margin>=0,'minimum_margin_mm':margin,'limiting_component':component}


def assessment(profile, checks):
    validate(profile)
    missing=[c['id'] for c in profile['components'] if c['status']=='unresolved']
    estimated=[c['id'] for c in profile['components'] if c['status']=='photo_estimate']
    collisions=[c for c in checks if not c['known_geometry_clear']]
    return {'status':'failed' if collisions else ('unchecked' if missing else ('conditional' if estimated else 'pass')),
            'complete':not missing,'missing_components':missing,'estimated_components':estimated,'collisions':collisions,
            'scope':'Conservative external geometry only; excludes flow, deflection and firmware macro internals.'}
