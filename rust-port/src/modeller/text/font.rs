//! Native TrueType (glyf) reader for exact attached text.
//!
//! Reads the tables a static TrueType font needs to lay out one line of text: `head`, `maxp`,
//! `hhea`, `hmtx`, `cmap` (formats 4 and 12), `loca`, `glyf` (simple and composite glyphs) and
//! the cap height from `OS/2` (version 2 and later). Quadratic outlines are flattened to a
//! declared chord tolerance. Kerning and shaping (GPOS/GSUB) are deliberately not applied:
//! glyphs are advanced by their `hmtx` widths plus an explicit letter spacing, so the layout is
//! a pure function of the font bytes, the string and the request.
//!
//! Provenance: written from the OpenType specification's table layouts (Microsoft
//! typography documentation: head, maxp, hhea, hmtx, cmap formats 4/12, loca, glyf flag bits
//! and composite argument flags, OS/2 sCapHeight). No font library code was consulted.
use std::collections::HashMap;

/// Flattened outlines of one font, in font units, plus the metrics layout needs.
#[derive(Debug)]
pub struct Font {
    pub units_per_em: u16,
    /// head.yMax - head.yMin: Blender's FONT objects scale glyphs by its inverse, which the
    /// adapter's FreeType cross-check uses.
    pub bbox_height_units: i32,
    pub cap_height_units: f64,
    pub cap_height_source: &'static str,
    pub num_glyphs: u16,
    cmap: Cmap,
    advances: Vec<u16>,
    loca: Vec<u32>,
    glyf: (usize, usize),
    name: Option<(usize, usize)>,
    data: Vec<u8>,
}

#[derive(Debug)]
enum Cmap {
    Format4 { offset: usize },
    Format12 { groups: Vec<(u32, u32, u32)> },
}

/// One flattened closed contour in font units (or millimetres after layout).
pub type Contour = Vec<[f64; 2]>;

#[derive(Debug, Clone)]
pub struct Glyph {
    pub id: u16,
    pub advance: u16,
    pub contours: Vec<Contour>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FontError(pub String);

fn bad(message: impl Into<String>) -> FontError {
    FontError(message.into())
}

struct Reader<'a> {
    data: &'a [u8],
}

impl Reader<'_> {
    fn u8(&self, at: usize) -> Result<u8, FontError> {
        self.data.get(at).copied().ok_or_else(|| bad(format!("read past the end at byte {at}")))
    }
    fn u16(&self, at: usize) -> Result<u16, FontError> {
        Ok(u16::from_be_bytes([self.u8(at)?, self.u8(at + 1)?]))
    }
    fn i16(&self, at: usize) -> Result<i16, FontError> {
        Ok(self.u16(at)? as i16)
    }
    fn u32(&self, at: usize) -> Result<u32, FontError> {
        Ok(u32::from_be_bytes([self.u8(at)?, self.u8(at + 1)?, self.u8(at + 2)?, self.u8(at + 3)?]))
    }
    fn f2dot14(&self, at: usize) -> Result<f64, FontError> {
        Ok(f64::from(self.i16(at)?) / 16384.0)
    }
}

const ON_CURVE: u8 = 0x01;
const X_SHORT: u8 = 0x02;
const Y_SHORT: u8 = 0x04;
const REPEAT: u8 = 0x08;
const X_SAME_OR_POSITIVE: u8 = 0x10;
const Y_SAME_OR_POSITIVE: u8 = 0x20;

const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const ARGS_ARE_XY_VALUES: u16 = 0x0002;
const WE_HAVE_A_SCALE: u16 = 0x0008;
const MORE_COMPONENTS: u16 = 0x0020;
const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;

const MAX_COMPOSITE_DEPTH: u32 = 8;
const MAX_POINTS_PER_GLYPH: usize = 65_535;

impl Font {
    pub fn parse(data: Vec<u8>) -> Result<Self, FontError> {
        let r = Reader { data: &data };
        let version = r.u32(0)?;
        match version {
            0x0001_0000 | 0x7472_7565 => {}
            0x4F54_544F => return Err(bad("CFF (OTTO) outlines are not supported; use a TrueType (glyf) font")),
            0x7474_6366 => return Err(bad("font collections (ttcf) are not supported; give one .ttf file")),
            other => return Err(bad(format!("not a TrueType font (sfnt version {other:#010x})"))),
        }
        let num_tables = r.u16(4)? as usize;
        let mut tables: HashMap<[u8; 4], (usize, usize)> = HashMap::new();
        for i in 0..num_tables {
            let at = 12 + 16 * i;
            let tag = [r.u8(at)?, r.u8(at + 1)?, r.u8(at + 2)?, r.u8(at + 3)?];
            let offset = r.u32(at + 8)? as usize;
            let length = r.u32(at + 12)? as usize;
            if offset.checked_add(length).is_none_or(|end| end > data.len()) {
                return Err(bad(format!("table {} lies outside the file", String::from_utf8_lossy(&tag))));
            }
            tables.insert(tag, (offset, length));
        }
        let table = |tag: &[u8; 4]| {
            tables
                .get(tag)
                .copied()
                .ok_or_else(|| bad(format!("missing required table {}", String::from_utf8_lossy(tag))))
        };
        if tables.contains_key(b"fvar") {
            return Err(bad("variable fonts (fvar) are not supported; use a static instance"));
        }
        let (head, _) = table(b"head")?;
        let units_per_em = r.u16(head + 18)?;
        if !(16..=16384).contains(&units_per_em) {
            return Err(bad(format!("unitsPerEm {units_per_em} is outside 16..=16384")));
        }
        let y_min = i32::from(r.i16(head + 38)?);
        let y_max = i32::from(r.i16(head + 42)?);
        let long_loca = match r.i16(head + 50)? {
            0 => false,
            1 => true,
            other => return Err(bad(format!("indexToLocFormat {other} is invalid"))),
        };
        let (maxp, _) = table(b"maxp")?;
        let num_glyphs = r.u16(maxp + 4)?;
        let (hhea, _) = table(b"hhea")?;
        let metrics = r.u16(hhea + 34)? as usize;
        if metrics == 0 || metrics > num_glyphs as usize {
            return Err(bad("hhea.numberOfHMetrics is invalid"));
        }
        let (hmtx, _) = table(b"hmtx")?;
        let mut advances = Vec::with_capacity(num_glyphs as usize);
        for g in 0..num_glyphs as usize {
            advances.push(r.u16(hmtx + 4 * g.min(metrics - 1))?);
        }
        let (loca_at, _) = table(b"loca")?;
        let mut loca = Vec::with_capacity(num_glyphs as usize + 1);
        for g in 0..=num_glyphs as usize {
            loca.push(if long_loca { r.u32(loca_at + 4 * g)? } else { u32::from(r.u16(loca_at + 2 * g)?) * 2 });
        }
        if loca.windows(2).any(|w| w[1] < w[0]) {
            return Err(bad("loca offsets decrease"));
        }
        let glyf = table(b"glyf")?;
        if *loca.last().unwrap_or(&0) as usize > glyf.1 {
            return Err(bad("loca points past the glyf table"));
        }
        let cmap = Self::read_cmap(&r, table(b"cmap")?.0)?;
        let mut font = Self {
            units_per_em,
            bbox_height_units: y_max - y_min,
            cap_height_units: 0.0,
            cap_height_source: "",
            num_glyphs,
            cmap,
            advances,
            loca,
            glyf,
            name: tables.get(b"name").copied(),
            data: Vec::new(),
        };
        let os2_cap = match tables.get(b"OS/2") {
            Some(&(os2, len)) if len >= 90 && r.u16(os2)? >= 2 => Some(f64::from(r.i16(os2 + 88)?)),
            _ => None,
        };
        font.data = data;
        match os2_cap {
            Some(cap) if cap > 0.0 => {
                font.cap_height_units = cap;
                font.cap_height_source = "OS/2.sCapHeight";
            }
            _ => {
                // Fallback: the top of the flattened 'H' outline.
                let h = font.glyph_id('H').ok_or_else(|| bad("no OS/2 cap height and no glyph for 'H'"))?;
                let glyph = font.glyph(h, 1.0)?;
                let top = glyph.contours.iter().flatten().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
                if !(top.is_finite() && top > 0.0) {
                    return Err(bad("no OS/2 cap height and the 'H' outline is empty"));
                }
                font.cap_height_units = top;
                font.cap_height_source = "yMax of the 'H' outline";
            }
        }
        if font.bbox_height_units <= 0 {
            return Err(bad("head bounding box has no height"));
        }
        Ok(font)
    }

    fn read_cmap(r: &Reader<'_>, cmap: usize) -> Result<Cmap, FontError> {
        let count = r.u16(cmap + 2)? as usize;
        let mut format4 = None;
        let mut format12 = None;
        for i in 0..count {
            let at = cmap + 4 + 8 * i;
            let platform = r.u16(at)?;
            let encoding = r.u16(at + 2)?;
            let sub = cmap + r.u32(at + 4)? as usize;
            let unicode = platform == 0 || (platform == 3 && (encoding == 1 || encoding == 10));
            if !unicode {
                continue;
            }
            match r.u16(sub)? {
                4 if format4.is_none() => format4 = Some(sub),
                12 if format12.is_none() => format12 = Some(sub),
                _ => {}
            }
        }
        if let Some(sub) = format12 {
            let n = r.u32(sub + 12)? as usize;
            if n > 1_000_000 {
                return Err(bad("cmap format 12 has too many groups"));
            }
            let mut groups = Vec::with_capacity(n);
            for g in 0..n {
                let at = sub + 16 + 12 * g;
                groups.push((r.u32(at)?, r.u32(at + 4)?, r.u32(at + 8)?));
            }
            return Ok(Cmap::Format12 { groups });
        }
        format4
            .map(|offset| Cmap::Format4 { offset })
            .ok_or_else(|| bad("no Unicode cmap subtable of format 4 or 12"))
    }

    /// The full font name (name ID 4), Windows Unicode record first, then Macintosh Roman.
    pub fn full_name(&self) -> Option<String> {
        let (at, len) = self.name?;
        let r = self.reader();
        let count = r.u16(at + 2).ok()? as usize;
        let strings = at + r.u16(at + 4).ok()? as usize;
        let mut mac = None;
        for i in 0..count {
            let rec = at + 6 + 12 * i;
            if rec + 12 > at + len {
                break;
            }
            let (platform, id) = (r.u16(rec).ok()?, r.u16(rec + 6).ok()?);
            if id != 4 {
                continue;
            }
            let length = r.u16(rec + 8).ok()? as usize;
            let start = strings + r.u16(rec + 10).ok()? as usize;
            let bytes = self.data.get(start..start + length)?;
            match platform {
                0 | 3 => {
                    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                    return String::from_utf16(&units).ok();
                }
                1 if mac.is_none() => mac = Some(bytes.iter().map(|&b| b as char).collect::<String>()),
                _ => {}
            }
        }
        mac
    }

    fn reader(&self) -> Reader<'_> {
        Reader { data: &self.data }
    }

    /// The glyph of one character, or None when the font maps it to .notdef.
    pub fn glyph_id(&self, c: char) -> Option<u16> {
        let code = c as u32;
        let r = self.reader();
        let id = match &self.cmap {
            Cmap::Format12 { groups } => groups
                .iter()
                .find(|&&(start, end, _)| (start..=end).contains(&code))
                .map(|&(start, _, glyph)| glyph + (code - start)),
            Cmap::Format4 { offset } => {
                if code > 0xFFFF {
                    return None;
                }
                let sub = *offset;
                let seg_x2 = r.u16(sub + 6).ok()? as usize;
                let ends = sub + 14;
                let starts = ends + seg_x2 + 2;
                let deltas = starts + seg_x2;
                let ranges = deltas + seg_x2;
                let mut found = None;
                for s in 0..seg_x2 / 2 {
                    let end = u32::from(r.u16(ends + 2 * s).ok()?);
                    if code > end {
                        continue;
                    }
                    let start = u32::from(r.u16(starts + 2 * s).ok()?);
                    if code < start {
                        break;
                    }
                    let delta = u32::from(r.u16(deltas + 2 * s).ok()?);
                    let range_at = ranges + 2 * s;
                    let range = r.u16(range_at).ok()? as usize;
                    found = if range == 0 {
                        Some((code + delta) & 0xFFFF)
                    } else {
                        let at = range_at + range + 2 * (code - start) as usize;
                        let g = u32::from(r.u16(at).ok()?);
                        (g != 0).then_some((g + delta) & 0xFFFF)
                    };
                    break;
                }
                found
            }
        }?;
        (id != 0 && id < u32::from(self.num_glyphs)).then_some(id as u16)
    }

    pub fn advance(&self, id: u16) -> u16 {
        self.advances[id as usize]
    }

    /// Flattened contours of one glyph in font units; `tolerance_units` bounds the chord error.
    pub fn glyph(&self, id: u16, tolerance_units: f64) -> Result<Glyph, FontError> {
        let mut contours = Vec::new();
        self.collect(id, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], tolerance_units, 0, &mut contours)?;
        Ok(Glyph {
            id,
            advance: self.advance(id),
            contours,
        })
    }

    fn collect(
        &self,
        id: u16,
        m: [f64; 6],
        tol: f64,
        depth: u32,
        out: &mut Vec<Contour>,
    ) -> Result<(), FontError> {
        if depth > MAX_COMPOSITE_DEPTH {
            return Err(bad(format!("composite glyph nesting exceeds {MAX_COMPOSITE_DEPTH}")));
        }
        if id >= self.num_glyphs {
            return Err(bad(format!("glyph {id} is out of range")));
        }
        let start = self.loca[id as usize] as usize;
        let end = self.loca[id as usize + 1] as usize;
        if end == start {
            return Ok(()); // no outline (space)
        }
        let r = self.reader();
        let g = self.glyf.0 + start;
        let contours = r.i16(g)?;
        if contours >= 0 {
            let n = contours as usize;
            let mut ends = Vec::with_capacity(n);
            for i in 0..n {
                ends.push(r.u16(g + 10 + 2 * i)? as usize);
            }
            if ends.windows(2).any(|w| w[1] <= w[0]) {
                return Err(bad(format!("glyph {id}: contour end points do not increase")));
            }
            let points = ends.last().map_or(0, |&e| e + 1);
            if points > MAX_POINTS_PER_GLYPH {
                return Err(bad(format!("glyph {id} has too many points")));
            }
            let instructions = r.u16(g + 10 + 2 * n)? as usize;
            let mut at = g + 12 + 2 * n + instructions;
            let mut flags = Vec::with_capacity(points);
            while flags.len() < points {
                let flag = r.u8(at)?;
                at += 1;
                flags.push(flag);
                if flag & REPEAT != 0 {
                    let count = r.u8(at)?;
                    at += 1;
                    for _ in 0..count {
                        flags.push(flag);
                    }
                }
            }
            flags.truncate(points);
            let mut xs = Vec::with_capacity(points);
            let mut value = 0i32;
            for &flag in &flags {
                if flag & X_SHORT != 0 {
                    let d = i32::from(r.u8(at)?);
                    at += 1;
                    value += if flag & X_SAME_OR_POSITIVE != 0 { d } else { -d };
                } else if flag & X_SAME_OR_POSITIVE == 0 {
                    value += i32::from(r.i16(at)?);
                    at += 2;
                }
                xs.push(value);
            }
            let mut ys = Vec::with_capacity(points);
            value = 0;
            for &flag in &flags {
                if flag & Y_SHORT != 0 {
                    let d = i32::from(r.u8(at)?);
                    at += 1;
                    value += if flag & Y_SAME_OR_POSITIVE != 0 { d } else { -d };
                } else if flag & Y_SAME_OR_POSITIVE == 0 {
                    value += i32::from(r.i16(at)?);
                    at += 2;
                }
                ys.push(value);
            }
            if at > self.glyf.0 + end {
                return Err(bad(format!("glyph {id}: point data runs past its loca entry")));
            }
            let mut first = 0;
            for &last in &ends {
                let pts: Vec<([f64; 2], bool)> = (first..=last)
                    .map(|k| {
                        let (x, y) = (f64::from(xs[k]), f64::from(ys[k]));
                        ([m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]], flags[k] & ON_CURVE != 0)
                    })
                    .collect();
                first = last + 1;
                let contour = flatten(&pts, tol);
                if contour.len() >= 3 {
                    out.push(contour);
                }
            }
            return Ok(());
        }
        // Composite glyph.
        let mut at = g + 10;
        loop {
            let flags = r.u16(at)?;
            let component = r.u16(at + 2)?;
            at += 4;
            if flags & ARGS_ARE_XY_VALUES == 0 {
                return Err(bad(format!("glyph {id}: point-matched composite components are not supported")));
            }
            let (dx, dy) = if flags & ARG_1_AND_2_ARE_WORDS != 0 {
                let v = (f64::from(r.i16(at)?), f64::from(r.i16(at + 2)?));
                at += 4;
                v
            } else {
                let v = (f64::from(r.u8(at)? as i8), f64::from(r.u8(at + 1)? as i8));
                at += 2;
                v
            };
            let (a, b, c, d) = if flags & WE_HAVE_A_SCALE != 0 {
                let s = r.f2dot14(at)?;
                at += 2;
                (s, 0.0, 0.0, s)
            } else if flags & WE_HAVE_AN_X_AND_Y_SCALE != 0 {
                let v = (r.f2dot14(at)?, 0.0, 0.0, r.f2dot14(at + 2)?);
                at += 4;
                v
            } else if flags & WE_HAVE_A_TWO_BY_TWO != 0 {
                let v = (r.f2dot14(at)?, r.f2dot14(at + 2)?, r.f2dot14(at + 4)?, r.f2dot14(at + 6)?);
                at += 8;
                v
            } else {
                (1.0, 0.0, 0.0, 1.0)
            };
            // Component transform, then the parent's: child point p -> m * (C p + t).
            let child = [
                m[0] * a + m[2] * b,
                m[1] * a + m[3] * b,
                m[0] * c + m[2] * d,
                m[1] * c + m[3] * d,
                m[0] * dx + m[2] * dy + m[4],
                m[1] * dx + m[3] * dy + m[5],
            ];
            self.collect(component, child, tol, depth + 1, out)?;
            if flags & MORE_COMPONENTS == 0 {
                break;
            }
        }
        Ok(())
    }
}

/// Flatten one TrueType contour of on/off-curve points into a closed polyline. Consecutive
/// off-curve points imply an on-curve midpoint. Each quadratic is cut into
/// ceil(sqrt(|p0 - 2 p1 + p2| / (8 tol))) chords, which bounds the chord error by `tol`.
fn flatten(points: &[([f64; 2], bool)], tol: f64) -> Contour {
    let n = points.len();
    if n == 0 {
        return Vec::new();
    }
    let mid = |a: [f64; 2], b: [f64; 2]| [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
    // Start at an on-curve point, or at the implied midpoint of the first two off points.
    let (start, offset) = match points.iter().position(|p| p.1) {
        Some(i) => (points[i].0, i + 1),
        None => (mid(points[0].0, points[1 % n].0), 1),
    };
    let mut out = vec![start];
    let mut control: Option<[f64; 2]> = None;
    let mut current = start;
    let quad = |out: &mut Contour, p0: [f64; 2], p1: [f64; 2], p2: [f64; 2]| {
        let dd = [p0[0] - 2.0 * p1[0] + p2[0], p0[1] - 2.0 * p1[1] + p2[1]];
        let len = (dd[0] * dd[0] + dd[1] * dd[1]).sqrt();
        let segments = ((len / (8.0 * tol)).sqrt().ceil() as usize).clamp(1, 256);
        for k in 1..=segments {
            let t = k as f64 / segments as f64;
            let u = 1.0 - t;
            out.push([
                u * u * p0[0] + 2.0 * u * t * p1[0] + t * t * p2[0],
                u * u * p0[1] + 2.0 * u * t * p1[1] + t * t * p2[1],
            ]);
        }
    };
    for k in 0..n {
        let (p, on) = points[(offset + k) % n];
        match (on, control) {
            (true, None) => {
                out.push(p);
                current = p;
            }
            (true, Some(c)) => {
                quad(&mut out, current, c, p);
                current = p;
                control = None;
            }
            (false, None) => control = Some(p),
            (false, Some(c)) => {
                let m = mid(c, p);
                quad(&mut out, current, c, m);
                current = m;
                control = Some(p);
            }
        }
    }
    if let Some(c) = control {
        quad(&mut out, current, c, start);
    }
    // Closed polyline without the repeated start and without zero-length steps.
    out.pop();
    out.dedup();
    while out.len() > 1 && out.first() == out.last() {
        out.pop();
    }
    out
}

/// Signed shoelace area of one contour.
pub fn signed_area(contour: &[[f64; 2]]) -> f64 {
    let n = contour.len();
    (0..n)
        .map(|i| {
            let (a, b) = (contour[i], contour[(i + 1) % n]);
            a[0] * b[1] - a[1] * b[0]
        })
        .sum::<f64>()
        / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Liberation Sans Bold as installed on the reference host; the reference areas were computed with
    /// fontTools' AreaPen (exact quadratic areas), independently of this reader.
    #[test]
    fn liberation_sans_bold_glyphs_match_independent_areas() {
        let bytes = std::fs::read("/usr/share/fonts/liberation/LiberationSans-Bold.ttf")
            .expect("system font LiberationSans-Bold.ttf");
        let font = Font::parse(bytes).unwrap();
        assert_eq!(font.units_per_em, 2048);
        assert_eq!(font.cap_height_units, 1409.0);
        assert_eq!(font.bbox_height_units, 2887);
        assert_eq!(font.full_name().as_deref(), Some("Liberation Sans Bold"));
        for (c, advance, area) in [('P', 1366, 878_269.17), ('U', 1479, 908_376.92), ('0', 1139, 821_998.83)] {
            let id = font.glyph_id(c).unwrap();
            let glyph = font.glyph(id, 0.005).unwrap();
            assert_eq!(glyph.advance, advance, "{c}");
            // TrueType outer contours are clockwise: the signed sum is minus the filled area.
            let signed: f64 = glyph.contours.iter().map(|k| signed_area(k)).sum();
            assert!((-signed - area).abs() < 1e-4 * area, "{c}: {signed} vs {area}");
        }
        assert!(font.glyph_id('\u{E000}').is_none());
        // A planted contrast: a different glyph does not match P's area.
        let u = font.glyph(font.glyph_id('U').unwrap(), 0.05).unwrap();
        let signed: f64 = u.contours.iter().map(|k| signed_area(k)).sum();
        assert!((-signed - 878_269.17).abs() > 0.01 * 878_269.17);
    }

    #[test]
    fn flatten_square_of_on_points_is_exact() {
        let pts = [([0.0, 0.0], true), ([0.0, 10.0], true), ([10.0, 10.0], true), ([10.0, 0.0], true)];
        let c = flatten(&pts, 0.01);
        assert_eq!(c.len(), 4);
        assert_eq!(signed_area(&c), -100.0);
    }

    #[test]
    fn flatten_circle_of_off_points_bounds_the_chord_error() {
        // Eight off-curve points on a regular octagon of circumradius R / cos(pi/8) give a
        // quadratic approximation of a circle; every flattened point lies within the
        // quadratic's own deviation plus the chord tolerance.
        let r = 1000.0_f64;
        let k = r / (std::f64::consts::PI / 8.0).cos();
        let pts: Vec<([f64; 2], bool)> = (0..8)
            .map(|i| {
                let a = std::f64::consts::PI / 4.0 * i as f64;
                ([k * a.cos(), k * a.sin()], false)
            })
            .collect();
        let c = flatten(&pts, 0.5);
        assert!(c.len() > 8);
        for p in &c {
            let d = (p[0] * p[0] + p[1] * p[1]).sqrt();
            assert!((d - r).abs() < 0.03 * r, "{d}");
        }
        // Coarser tolerance -> fewer points.
        assert!(flatten(&pts, 50.0).len() < c.len());
    }
}
