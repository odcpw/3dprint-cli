//! ASCII/binary STL ingestion without welding, repair or normal recomputation.
use super::{
    DecodedBudget, allocation_error, budget_error, check_source_size, input_error, validate_asset,
};
use crate::modeller::mesh::{IDENTITY, ImportOptions, Mesh, ModelAsset, ModelObject, ModelResult};
use std::mem::size_of;

#[derive(Clone, Copy)]
struct Facet {
    normal: [f64; 3],
    positions: [[f64; 3]; 3],
}

struct SolidPlan<'a> {
    name: &'a str,
    triangles: usize,
}

struct Plan<'a> {
    solids: Vec<SolidPlan<'a>>,
    triangles: usize,
    budget: DecodedBudget,
}

impl<'a> Plan<'a> {
    fn new(options: &ImportOptions) -> ModelResult<Self> {
        let mut budget = DecodedBudget::new(&options.limits);
        budget.add(1, size_of::<ModelAsset>(), "STL asset")?;
        Ok(Self {
            solids: Vec::new(),
            triangles: 0,
            budget,
        })
    }

    fn solid(&mut self, name: &'a str, options: &ImportOptions) -> ModelResult<()> {
        let index = self.solids.len();
        if index >= options.limits.max_objects {
            return Err(budget_error(format!(
                "STL solid {index} exceeds max_objects {}",
                options.limits.max_objects
            )));
        }
        self.budget.add(
            1,
            size_of::<Mesh>() + size_of::<ModelObject>() + size_of::<SolidPlan<'_>>(),
            "STL solid tables and parse plan",
        )?;
        self.budget.add(name.len(), 1, "STL solid name")?;
        self.budget.add(
            format!("stl-mesh-{index}").len() + format!("stl-object-{index}").len(),
            1,
            "STL IDs",
        )?;
        self.solids
            .try_reserve_exact(1)
            .map_err(|_| allocation_error("STL solid plan"))?;
        self.solids.push(SolidPlan { name, triangles: 0 });
        Ok(())
    }

    fn faces(&mut self, count: usize, options: &ImportOptions) -> ModelResult<()> {
        let triangles = self
            .triangles
            .checked_add(count)
            .ok_or_else(|| budget_error("STL triangle count overflow"))?;
        let vertices = triangles
            .checked_mul(3)
            .ok_or_else(|| budget_error("STL vertex count overflow"))?;
        if triangles > options.limits.max_triangles || vertices > options.limits.max_vertices {
            return Err(budget_error(format!(
                "STL needs {vertices} independent vertices / {triangles} triangles; limits are {} / {}",
                options.limits.max_vertices, options.limits.max_triangles
            )));
        }
        let solid = self
            .solids
            .last_mut()
            .expect("a facet follows a solid header");
        let local_faces = solid
            .triangles
            .checked_add(count)
            .ok_or_else(|| budget_error("STL solid face count overflow"))?;
        let local_vertices = local_faces
            .checked_mul(3)
            .ok_or_else(|| budget_error("STL solid vertex count overflow"))?;
        if local_vertices as u64 > u32::MAX as u64 + 1 {
            return Err(budget_error("STL solid exceeds the u32 index space"));
        }
        // Independent positions, three retained facet normals, indices and material slots.
        self.budget.add(
            count,
            6 * size_of::<[f64; 3]>() + size_of::<[u32; 3]>() + size_of::<Option<u32>>(),
            "STL triangle buffers",
        )?;
        self.triangles = triangles;
        solid.triangles = local_faces;
        Ok(())
    }

    fn allocate(&self, unit: f64) -> ModelResult<ModelAsset> {
        let mut meshes = reserved(self.solids.len(), "STL meshes")?;
        let mut objects = reserved(self.solids.len(), "STL objects")?;
        for (index, solid) in self.solids.iter().enumerate() {
            let corners = solid
                .triangles
                .checked_mul(3)
                .ok_or_else(|| budget_error("STL corner count overflow"))?;
            meshes.push(Mesh {
                id: format!("stl-mesh-{index}"),
                positions: reserved(corners, "STL positions")?,
                triangles: reserved(solid.triangles, "STL indices")?,
                corner_normals: Some(reserved(corners, "STL corner normals")?),
                corner_uv0: None,
                corner_colours: None,
                face_materials: reserved(solid.triangles, "STL material slots")?,
            });
            let mut name = String::new();
            name.try_reserve_exact(solid.name.len())
                .map_err(|_| allocation_error("STL solid name"))?;
            name.push_str(solid.name);
            objects.push(ModelObject {
                id: format!("stl-object-{index}"),
                name,
                mesh: index,
                transform: IDENTITY,
            });
        }
        let mut conversion = IDENTITY;
        for axis in 0..3 {
            conversion[axis][axis] = unit;
        }
        Ok(ModelAsset {
            meshes,
            objects,
            materials: Vec::new(),
            textures: Vec::new(),
            source_to_mm_z_up: conversion,
            normalization: IDENTITY,
            diagnostics: Vec::new(),
        })
    }
}

fn reserved<T>(length: usize, context: &str) -> ModelResult<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| allocation_error(context))?;
    Ok(values)
}

fn append(mesh: &mut Mesh, facet: Facet) {
    // The entire per-solid index range and every allocation were preflighted.
    let base = mesh.positions.len() as u32;
    mesh.positions.extend_from_slice(&facet.positions);
    mesh.triangles.push([base, base + 1, base + 2]);
    mesh.corner_normals
        .as_mut()
        .expect("STL retains facet normals")
        .extend_from_slice(&[facet.normal; 3]);
    mesh.face_materials.push(None);
}

/// Parse STL into canonical Z-up millimetres. `height_mm` is intentionally unused;
/// only `load_source` performs optional height normalization after format conversion.
pub fn parse_stl(bytes: &[u8], options: &ImportOptions) -> ModelResult<ModelAsset> {
    check_source_size(bytes.len() as u64, options.limits.max_source_bytes)?;
    let unit = options.stl_unit_mm.ok_or_else(|| {
        input_error(
            "missing_stl_units",
            "STL has no declared physical unit; provide stl_unit_mm explicitly",
            "stl_unit_mm",
        )
    })?;
    if !unit.is_finite() || unit <= 0.0 {
        return Err(input_error(
            "invalid_stl_units",
            "stl_unit_mm must be finite and positive",
            "stl_unit_mm",
        ));
    }
    // A binary STL may legally begin with `solid`. Exact declared binary framing
    // wins over that prefix; malformed binary is never accepted as partial ASCII.
    let binary_size = if bytes.len() >= 84 {
        let count = u32::from_le_bytes(bytes[80..84].try_into().expect("four bytes"));
        Some((count, 84_u64 + 50_u64 * u64::from(count)))
    } else {
        None
    };
    let exact_binary = binary_size.is_some_and(|(_, size)| size == bytes.len() as u64);
    let ascii = !exact_binary
        && bytes
            .iter()
            .all(|b| b.is_ascii_graphic() || b.is_ascii_whitespace())
        && bytes
            .split(|b| b.is_ascii_whitespace())
            .find(|token| !token.is_empty())
            == Some(b"solid".as_slice());
    let asset = if ascii {
        // The ASCII test above guarantees UTF-8; borrowed tokens allocate nothing.
        parse_ascii(
            std::str::from_utf8(bytes).expect("ASCII is UTF-8"),
            options,
            unit,
        )?
    } else {
        parse_binary(bytes, binary_size, options, unit)?
    };
    validate_asset(&asset, &options.limits)?;
    Ok(asset)
}

fn parse_binary(
    bytes: &[u8],
    framing: Option<(u32, u64)>,
    options: &ImportOptions,
    unit: f64,
) -> ModelResult<ModelAsset> {
    let (count, expected) = framing.ok_or_else(|| {
        input_error(
            "invalid_stl",
            format!(
                "Binary STL header/count is truncated: {} bytes; need at least 84",
                bytes.len()
            ),
            "source",
        )
    })?;
    if expected != bytes.len() as u64 {
        return Err(input_error(
            "invalid_stl",
            format!(
                "Binary STL declares {count} triangles requiring {expected} bytes, but source has {} bytes (truncation or trailing data)",
                bytes.len()
            ),
            "source",
        ));
    }
    if bytes[..80].windows(6).any(|s| s == b"COLOR=")
        || bytes[..80].windows(9).any(|s| s == b"MATERIAL=")
    {
        return Err(input_error(
            "unsupported_stl_attributes",
            "Binary STL header declares colour/material data; import a GLB with explicit materials instead",
            "stl.header",
        ));
    }
    let count = usize::try_from(count)
        .map_err(|_| budget_error("STL triangle count does not fit in address space"))?;
    let mut plan = Plan::new(options)?;
    plan.solid("STL", options)?;
    plan.faces(count, options)?;
    // Validate values/attributes before allocating output buffers, including late
    // malformed facets. Neither declared counts nor partial records drive indexing.
    for (index, record) in bytes[84..].chunks_exact(50).enumerate() {
        binary_facet(record, index, unit)?;
    }
    let mut asset = plan.allocate(unit)?;
    for (index, record) in bytes[84..].chunks_exact(50).enumerate() {
        append(&mut asset.meshes[0], binary_facet(record, index, unit)?);
    }
    Ok(asset)
}

fn binary_facet(record: &[u8], index: usize, unit: f64) -> ModelResult<Facet> {
    let attribute = u16::from_le_bytes([record[48], record[49]]);
    if attribute != 0 {
        return Err(input_error(
            "unsupported_stl_attributes",
            format!(
                "STL facet {index} (byte {}) has unsupported attribute bytes 0x{attribute:04x}; colour/material extensions must not be discarded",
                84 + index * 50 + 48
            ),
            "stl.attributes",
        ));
    }
    let mut values = [0.0; 12];
    for (component, value) in values.iter_mut().enumerate() {
        let offset = component * 4;
        let native =
            f32::from_le_bytes(record[offset..offset + 4].try_into().expect("four bytes")) as f64;
        let scale = if component < 3 { 1.0 } else { unit };
        *value = convert(native, scale, || {
            format!(
                "STL facet {index} component {component} at byte {}",
                84 + index * 50 + offset
            )
        })?;
    }
    Ok(Facet {
        normal: [values[0], values[1], values[2]],
        positions: [
            [values[3], values[4], values[5]],
            [values[6], values[7], values[8]],
            [values[9], values[10], values[11]],
        ],
    })
}

fn convert(value: f64, unit: f64, context: impl FnOnce() -> String) -> ModelResult<f64> {
    let converted = value * unit;
    if !value.is_finite() || !converted.is_finite() {
        return Err(input_error(
            "nonfinite_value",
            format!(
                "{} is nonfinite or overflows after unit conversion",
                context()
            ),
            "stl",
        ));
    }
    if value != 0.0 && converted == 0.0 {
        return Err(input_error(
            "invalid_stl_units",
            format!("{} underflows to zero after unit conversion", context()),
            "stl_unit_mm",
        ));
    }
    Ok(converted)
}

enum Event<'a> {
    Solid(&'a str),
    Facet(Facet),
}

struct Tokens<'a> {
    text: &'a str,
    offset: usize,
}

fn token_preview(token: Option<&str>) -> String {
    // All tokens are ASCII. Error construction must not duplicate an attacker-sized token.
    format!("{:?}", token.map(|text| &text[..text.len().min(64)]))
}

impl<'a> Tokens<'a> {
    fn next(&mut self) -> Option<&'a str> {
        let bytes = self.text.as_bytes();
        while self.offset < bytes.len() && bytes[self.offset].is_ascii_whitespace() {
            self.offset += 1;
        }
        let start = self.offset;
        while self.offset < bytes.len() && !bytes[self.offset].is_ascii_whitespace() {
            self.offset += 1;
        }
        (start < self.offset).then(|| &self.text[start..self.offset])
    }

    fn expect(&mut self, expected: &str) -> ModelResult<()> {
        let offset = self.offset;
        let actual = self.next();
        if actual != Some(expected) {
            return Err(input_error(
                "invalid_stl",
                format!(
                    "ASCII STL near byte {offset}: expected {expected:?}, found {}",
                    token_preview(actual)
                ),
                "source",
            ));
        }
        Ok(())
    }

    fn name(&mut self) -> &'a str {
        let start = self.offset;
        let bytes = self.text.as_bytes();
        while self.offset < bytes.len() && !matches!(bytes[self.offset], b'\r' | b'\n') {
            self.offset += 1;
        }
        self.text[start..self.offset].trim()
    }

    fn vector(&mut self, unit: f64) -> ModelResult<[f64; 3]> {
        let mut values = [0.0; 3];
        for value in &mut values {
            let offset = self.offset;
            let token = self.next().ok_or_else(|| {
                input_error(
                    "invalid_stl",
                    format!("ASCII STL truncated in vector near byte {offset}"),
                    "source",
                )
            })?;
            let number = token.parse::<f64>().map_err(|_| {
                input_error(
                    "invalid_stl",
                    format!(
                        "Invalid ASCII STL number near byte {offset}: {:?}",
                        &token[..token.len().min(64)]
                    ),
                    "source",
                )
            })?;
            *value = convert(number, unit, || {
                format!("ASCII STL number near byte {offset}")
            })?;
        }
        Ok(values)
    }
}

fn scan_ascii<'a>(
    text: &'a str,
    unit: f64,
    mut visit: impl FnMut(Event<'a>) -> ModelResult<()>,
) -> ModelResult<()> {
    let mut tokens = Tokens { text, offset: 0 };
    let mut next = tokens.next();
    while next.is_some() {
        if next != Some("solid") {
            return Err(input_error(
                "invalid_stl",
                format!(
                    "ASCII STL near byte {}: expected a solid header, found {}",
                    tokens.offset,
                    token_preview(next)
                ),
                "source",
            ));
        }
        let name = tokens.name();
        visit(Event::Solid(name))?;
        loop {
            match tokens.next() {
                Some("facet") => {
                    tokens.expect("normal")?;
                    let normal = tokens.vector(1.0)?;
                    tokens.expect("outer")?;
                    tokens.expect("loop")?;
                    let mut positions = [[0.0; 3]; 3];
                    for point in &mut positions {
                        tokens.expect("vertex")?;
                        *point = tokens.vector(unit)?;
                    }
                    tokens.expect("endloop")?;
                    tokens.expect("endfacet")?;
                    visit(Event::Facet(Facet { normal, positions }))?;
                }
                Some("endsolid") => {
                    let closing = tokens.name();
                    if !closing.is_empty() && closing != name {
                        return Err(input_error(
                            "invalid_stl",
                            format!(
                                "ASCII STL endsolid name at byte {} differs from its solid header",
                                tokens.offset
                            ),
                            "source",
                        ));
                    }
                    break;
                }
                token => {
                    return Err(input_error(
                        "invalid_stl",
                        format!(
                            "ASCII STL near byte {}: expected facet or endsolid, found {}",
                            tokens.offset,
                            token_preview(token)
                        ),
                        "source",
                    ));
                }
            }
        }
        next = tokens.next();
    }
    Ok(())
}

fn parse_ascii(text: &str, options: &ImportOptions, unit: f64) -> ModelResult<ModelAsset> {
    let mut plan = Plan::new(options)?;
    scan_ascii(text, unit, |event| match event {
        Event::Solid(name) => plan.solid(name, options),
        Event::Facet(_) => plan.faces(1, options),
    })?;
    let mut asset = plan.allocate(unit)?;
    let mut solid = 0;
    scan_ascii(text, unit, |event| {
        match event {
            Event::Solid(_) => solid += 1,
            Event::Facet(facet) => append(&mut asset.meshes[solid - 1], facet),
        }
        Ok(())
    })?;
    Ok(asset)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Deliberately authored open triangle, with a non-unit supplied normal.
    const ASCII: &str = "solid test\nfacet normal 0 0 -2\nouter loop\nvertex 0 0 1\nvertex 2 0 1\nvertex 0 3 4\nendloop\nendfacet\nendsolid test\n";

    fn options() -> ImportOptions {
        ImportOptions {
            stl_unit_mm: Some(1.0),
            ..ImportOptions::default()
        }
    }

    fn binary(header: &[u8], facets: &[([f32; 3], [[f32; 3]; 3], u16)]) -> Vec<u8> {
        let mut bytes = vec![0; 80];
        bytes[..header.len()].copy_from_slice(header);
        bytes.extend_from_slice(&(facets.len() as u32).to_le_bytes());
        for (normal, positions, attributes) in facets {
            for value in normal.iter().chain(positions.iter().flatten()) {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            bytes.extend_from_slice(&attributes.to_le_bytes());
        }
        bytes
    }

    fn one_binary() -> Vec<u8> {
        binary(
            b"solid binary, despite this prefix",
            &[(
                [0.0, 0.0, -2.0],
                [[0.0, 0.0, 1.0], [2.0, 0.0, 1.0], [0.0, 3.0, 4.0]],
                0,
            )],
        )
    }

    #[test]
    fn imports_repository_engineered_stl_with_explicit_units() {
        let bytes = include_bytes!("../../manufacturing/example/cad/opening.stl");
        let mut opts = options();
        opts.stl_unit_mm = Some(25.4);
        let asset = parse_stl(bytes, &opts).unwrap();
        let mesh = &asset.meshes[0];
        assert_eq!(mesh.triangles.len(), 32);
        assert_eq!(mesh.positions.len(), 96);
        let mut low = [f64::INFINITY; 3];
        let mut high = [f64::NEG_INFINITY; 3];
        for point in &mesh.positions {
            for axis in 0..3 {
                low[axis] = low[axis].min(point[axis]);
                high[axis] = high[axis].max(point[axis]);
            }
        }
        assert_eq!(low, [-127.0, -127.0, 0.0]);
        assert_eq!(high, [127.0, 127.0, 50.8]);
        assert_eq!(asset.objects[0].name, "opening");
        assert_eq!(asset.objects[0].transform, IDENTITY);
        assert_eq!(asset.source_to_mm_z_up[0][0], 25.4);
        assert_eq!(asset.normalization, IDENTITY);
    }

    #[test]
    fn binary_solid_prefix_matches_ascii_geometry_and_keeps_normals() {
        let mut opts = options();
        opts.stl_unit_mm = Some(10.0);
        opts.height_mm = Some(999.0); // Parser must leave height to the common loader.
        let ascii = parse_stl(ASCII.as_bytes(), &opts).unwrap();
        let binary = parse_stl(&one_binary(), &opts).unwrap();
        assert_eq!(binary.meshes[0], ascii.meshes[0]);
        assert_eq!(
            binary.meshes[0].positions,
            [[0.0, 0.0, 10.0], [20.0, 0.0, 10.0], [0.0, 30.0, 40.0]]
        );
        assert_eq!(
            binary.meshes[0].corner_normals.as_deref(),
            Some([[0.0, 0.0, -2.0]; 3].as_slice())
        );
        assert_eq!(binary.meshes[0].triangles, [[0, 1, 2]]);
        assert_eq!(binary.meshes[0].face_materials, [None]);
        assert_eq!(binary.normalization, IDENTITY);
    }

    #[test]
    fn finite_damaged_soup_retains_degeneracy_duplicates_and_winding() {
        let triangles = [
            ([0.0, 0.0, 0.0], [[0.0; 3]; 3], 0),
            (
                [0.0, 0.0, 1.0],
                [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                0,
            ),
            (
                [0.0, 0.0, -1.0],
                [[0.0; 3], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
                0,
            ),
            (
                [0.0, 0.0, 1.0],
                [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                0,
            ),
        ];
        let asset = parse_stl(&binary(b"broken finite input", &triangles), &options()).unwrap();
        let mesh = &asset.meshes[0];
        assert_eq!(
            mesh.triangles,
            [[0, 1, 2], [3, 4, 5], [6, 7, 8], [9, 10, 11]]
        );
        assert_eq!(mesh.positions.len(), 12);
        for (i, (normal, points, _)) in triangles.iter().enumerate() {
            for corner in 0..3 {
                assert_eq!(
                    mesh.positions[i * 3 + corner],
                    points[corner].map(f64::from)
                );
                assert_eq!(
                    mesh.corner_normals.as_ref().unwrap()[i * 3 + corner],
                    normal.map(f64::from)
                );
            }
        }
    }

    #[test]
    fn ascii_multiple_solids_keep_names_geometry_and_line_endings() {
        let input = format!(
            " \t\r\n{}{}",
            ASCII.replace('\n', "\r\n"),
            ASCII
                .replace("test", "second named part")
                .replace("vertex 2", "vertex +2.0e0")
        );
        let asset = parse_stl(input.as_bytes(), &options()).unwrap();
        assert_eq!(asset.meshes.len(), 2);
        assert_eq!(asset.objects.len(), 2);
        assert_eq!(asset.objects[1].mesh, 1);
        assert_eq!(asset.objects[1].name, "second named part");
        assert_eq!(asset.meshes[0].positions, asset.meshes[1].positions);
        assert_ne!(asset.objects[0].id, asset.objects[1].id);
        assert_ne!(asset.meshes[0].id, asset.meshes[1].id);
    }

    #[test]
    fn ascii_finite_degenerate_facet_is_not_removed_or_reoriented() {
        let text = ASCII
            .replace("vertex 2 0 1", "vertex 0 0 1")
            .replace("vertex 0 3 4", "vertex 0 0 1");
        let asset = parse_stl(text.as_bytes(), &options()).unwrap();
        assert_eq!(asset.meshes[0].positions, [[0.0, 0.0, 1.0]; 3]);
        assert_eq!(asset.meshes[0].triangles, [[0, 1, 2]]);
        assert_eq!(
            asset.meshes[0].corner_normals.as_ref().unwrap(),
            &[[0.0, 0.0, -2.0]; 3]
        );
    }

    #[test]
    fn units_are_mandatory_and_positive_finite() {
        assert_eq!(
            parse_stl(ASCII.as_bytes(), &ImportOptions::default())
                .unwrap_err()
                .code,
            "missing_stl_units"
        );
        for unit in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let opts = ImportOptions {
                stl_unit_mm: Some(unit),
                ..options()
            };
            assert_eq!(
                parse_stl(ASCII.as_bytes(), &opts).unwrap_err().code,
                "invalid_stl_units"
            );
        }
    }

    #[test]
    fn binary_truncation_and_trailing_bytes_never_accept_a_partial_mesh() {
        let full = one_binary();
        for end in 0..full.len() {
            let error = parse_stl(&full[..end], &options()).unwrap_err();
            assert_eq!(error.code, "invalid_stl", "prefix length {end}: {error}");
        }
        let mut extra = full;
        extra.push(0);
        let error = parse_stl(&extra, &options()).unwrap_err();
        assert_eq!(error.code, "invalid_stl");
        assert!(error.message.contains("trailing data"));
    }

    #[test]
    fn declared_maximum_count_does_not_wrap_or_allocate() {
        let mut bytes = vec![0; 80];
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        let error = parse_stl(&bytes, &options()).unwrap_err();
        assert_eq!(error.code, "invalid_stl");
        assert!(error.message.contains("214748364834"));
        assert!(error.message.contains("4294967295 triangles"));
    }

    #[test]
    fn preflight_rejects_index_space_and_count_arithmetic_overflow() {
        let mut opts = options();
        opts.limits.max_vertices = usize::MAX;
        opts.limits.max_triangles = usize::MAX;
        opts.limits.max_decoded_bytes = u64::MAX;
        let mut plan = Plan::new(&opts).unwrap();
        plan.solid("no triangle allocation", &opts).unwrap();
        assert_eq!(
            plan.faces(u32::MAX as usize / 3 + 1, &opts)
                .unwrap_err()
                .code,
            "import_budget_exceeded"
        );
        assert_eq!(
            plan.faces(usize::MAX, &opts).unwrap_err().code,
            "import_budget_exceeded"
        );
        assert_eq!(plan.triangles, 0);
        assert_eq!(plan.solids[0].triangles, 0);
    }

    #[test]
    fn binary_nonfinite_normals_and_vertices_report_location() {
        for offset in [84, 96, 128] {
            for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let mut bytes = one_binary();
                bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                let error = parse_stl(&bytes, &options()).unwrap_err();
                assert_eq!(error.code, "nonfinite_value");
                assert!(error.message.contains(&format!("byte {offset}")));
            }
        }
    }

    #[test]
    fn ascii_nonfinite_and_unrepresentable_unit_conversion_fail() {
        for token in ["NaN", "inf", "-inf", "1e999"] {
            for old in ["normal 0", "vertex 2"] {
                let prefix = old.split_whitespace().next().unwrap();
                let text = ASCII.replacen(old, &format!("{prefix} {token}"), 1);
                let error = parse_stl(text.as_bytes(), &options()).unwrap_err();
                assert_eq!(error.code, "nonfinite_value");
                assert!(error.message.contains("byte"));
            }
        }
        let opts = ImportOptions {
            stl_unit_mm: Some(f64::MAX),
            ..options()
        };
        assert_eq!(
            parse_stl(ASCII.as_bytes(), &opts).unwrap_err().code,
            "nonfinite_value"
        );
        let tiny = ASCII.replace("vertex 2", "vertex 0.1");
        let opts = ImportOptions {
            stl_unit_mm: Some(f64::from_bits(1)),
            ..options()
        };
        assert_eq!(
            parse_stl(tiny.as_bytes(), &opts).unwrap_err().code,
            "invalid_stl_units"
        );
    }

    #[test]
    fn binary_material_attribute_words_and_header_extensions_are_not_discarded() {
        for word in [1_u16, 0x8000, u16::MAX] {
            let mut bytes = one_binary();
            bytes[132..134].copy_from_slice(&word.to_le_bytes());
            let error = parse_stl(&bytes, &options()).unwrap_err();
            assert_eq!(error.code, "unsupported_stl_attributes");
            assert!(error.message.contains("facet 0"));
            assert!(error.message.contains("132"));
        }
        for marker in [b"COLOR=".as_slice(), b"MATERIAL=".as_slice()] {
            let mut bytes = one_binary();
            bytes[..marker.len()].copy_from_slice(marker);
            assert_eq!(
                parse_stl(&bytes, &options()).unwrap_err().code,
                "unsupported_stl_attributes"
            );
        }
    }

    #[test]
    fn malformed_ascii_grammar_is_rejected_instead_of_skipping_records() {
        for text in [
            ASCII.replace("endfacet", ""),
            ASCII.replace("endsolid test", ""),
            ASCII.replace("outer loop", "outer ring"),
            ASCII.replace("vertex 2", "vertex nope"),
            ASCII.replace("endloop", "vertex 9 9 9\nendloop"),
            ASCII.replace("endsolid test", "endsolid other"),
            format!("{ASCII}unexpected trailing data"),
        ] {
            let error = parse_stl(text.as_bytes(), &options()).unwrap_err();
            assert_eq!(error.code, "invalid_stl", "{error}");
            assert!(error.message.contains("byte"));
        }
    }

    #[test]
    fn all_stl_budgets_are_enforced_on_ascii_and_binary() {
        for bytes in [ASCII.as_bytes().to_vec(), one_binary()] {
            for which in 0..5 {
                let mut opts = options();
                match which {
                    0 => opts.limits.max_source_bytes = bytes.len() as u64 - 1,
                    1 => opts.limits.max_decoded_bytes = 0,
                    2 => opts.limits.max_vertices = 2,
                    3 => opts.limits.max_triangles = 0,
                    4 => opts.limits.max_objects = 0,
                    _ => unreachable!(),
                }
                assert_eq!(
                    parse_stl(&bytes, &opts).unwrap_err().code,
                    "import_budget_exceeded",
                    "budget {which}"
                );
            }
        }
        let input = format!("{ASCII}{ASCII}");
        let mut opts = options();
        opts.limits.max_triangles = 1;
        assert_eq!(
            parse_stl(input.as_bytes(), &opts).unwrap_err().code,
            "import_budget_exceeded"
        );
        opts.limits.max_triangles = 2;
        opts.limits.max_objects = 1;
        assert_eq!(
            parse_stl(input.as_bytes(), &opts).unwrap_err().code,
            "import_budget_exceeded"
        );
    }
}
