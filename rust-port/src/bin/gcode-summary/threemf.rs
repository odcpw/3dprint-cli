//! Build-space bounds, with packed mesh data rather than an XML object tree.
use super::{Bounds, MeshStats, Result};
use quick_xml::{
    events::{BytesStart, Event},
    name::ResolveResult,
    reader::NsReader,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

const CORE: &[u8] = b"http://schemas.microsoft.com/3dmanufacturing/core/2015/02";
const PRODUCTION: &[u8] = b"http://schemas.microsoft.com/3dmanufacturing/production/2015/06";
const RELS: &[u8] = b"http://schemas.openxmlformats.org/package/2006/relationships";
type Transform = [f64; 12];
const IDENTITY: Transform = [1., 0., 0., 0., 1., 0., 0., 0., 1., 0., 0., 0.];

#[derive(Default)]
struct Object {
    vertices: Vec<[f64; 3]>,
    used: Vec<bool>,
    children: Vec<Instance>,
    mesh: bool,
}
struct Model {
    unit: f64,
    objects: BTreeMap<u32, Object>,
    build: Vec<Instance>,
}
struct Instance {
    part: String,
    object: u32,
    transform: Transform,
}

fn bound(ns: ResolveResult<'_>, expected: &[u8]) -> bool {
    matches!(ns, ResolveResult::Bound(value) if value.as_ref() == expected)
}
fn number(text: &str) -> Result<f64> {
    text.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("non-finite or invalid 3MF number: {text}"))
}
fn part_path(text: &str) -> Result<String> {
    let path = text.trim_start_matches('/');
    if path.is_empty()
        || path.contains(['\\', ':', '?', '#'])
        || path.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return Err(format!("invalid 3MF part path: {text}"));
    }
    Ok(path.to_owned())
}
fn attributes<R: BufRead>(
    tag: &BytesStart<'_>,
    reader: &NsReader<R>,
) -> Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    for attr in tag.attributes() {
        let attr = attr.map_err(|e| e.to_string())?;
        let (ns, name) = reader.resolve_attribute(attr.key);
        if matches!(ns, ResolveResult::Unbound)
            || (name.as_ref() == b"path" && bound(ns, PRODUCTION))
        {
            result.insert(
                String::from_utf8_lossy(name.as_ref()).into_owned(),
                attr.decode_and_unescape_value(reader.decoder())
                    .map_err(|e| e.to_string())?
                    .into_owned(),
            );
        }
    }
    Ok(result)
}
fn required<'a>(attrs: &'a BTreeMap<String, String>, name: &str) -> Result<&'a str> {
    attrs
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| format!("missing 3MF {name}"))
}
fn instance(attrs: &BTreeMap<String, String>, part: &str) -> Result<Instance> {
    let mut transform = IDENTITY;
    if let Some(text) = attrs.get("transform") {
        let values: Vec<_> = text.split_whitespace().map(number).collect::<Result<_>>()?;
        transform = values
            .try_into()
            .map_err(|_| "3MF transform must contain twelve finite numbers")?;
    }
    Ok(Instance {
        part: attrs
            .get("path")
            .map_or_else(|| Ok(part.to_owned()), |p| part_path(p))?,
        object: required(attrs, "objectid")?
            .parse::<u32>()
            .map_err(|e| e.to_string())?,
        transform,
    })
}
fn root_part(archive: &mut zip::ZipArchive<File>) -> Result<String> {
    let member = archive
        .by_name("_rels/.rels")
        .map_err(|e| format!("3MF StartPart relationship: {e}"))?;
    let mut reader = NsReader::from_reader(BufReader::new(member));
    let mut buffer = Vec::new();
    let mut root = None;
    loop {
        match reader
            .read_event_into(&mut buffer)
            .map_err(|e| e.to_string())?
        {
            Event::Start(tag) | Event::Empty(tag)
                if tag.local_name().as_ref() == b"Relationship"
                    && bound(reader.resolve_element(tag.name()).0, RELS) =>
            {
                let attrs = attributes(&tag, &reader)?;
                if attrs.get("Type").is_some_and(|v| {
                    v == "http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"
                }) {
                    if attrs.get("TargetMode").is_some_and(|v| v != "Internal") || root.is_some() {
                        return Err("3MF requires one internal StartPart".into());
                    }
                    root = Some(part_path(required(&attrs, "Target")?)?);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    root.ok_or_else(|| "3MF has no StartPart relationship".into())
}

fn at(stack: &[Vec<u8>], path: &[&[u8]]) -> bool {
    stack.iter().map(Vec::as_slice).eq(path.iter().copied())
}

fn read_model<R: BufRead>(source: R, part: &str, stats: &mut MeshStats) -> Result<Model> {
    let mut model = Model {
        unit: 1.,
        objects: BTreeMap::new(),
        build: Vec::new(),
    };
    let mut reader = NsReader::from_reader(source);
    let mut buffer = Vec::new();
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut current = None;
    let mut seen_model = false;
    loop {
        let event = reader
            .read_event_into(&mut buffer)
            .map_err(|e| e.to_string())?;
        match event {
            Event::Start(ref tag) | Event::Empty(ref tag) => {
                let core = bound(reader.resolve_element(tag.name()).0, CORE);
                let local = tag.local_name();
                let name = if core { local.as_ref() } else { b"" };
                if stack.is_empty() && (name != b"model" || seen_model) {
                    return Err("3MF must have one core model root".into());
                }
                let parent = stack.last().map(Vec::as_slice).unwrap_or(b"");
                match (name, parent) {
                    (b"model", b"") if stack.is_empty() && !seen_model => {
                        seen_model = true;
                        let attrs = attributes(tag, &reader)?;
                        model.unit = match attrs
                            .get("unit")
                            .map(String::as_str)
                            .unwrap_or("millimeter")
                        {
                            "micron" => 0.001,
                            "millimeter" => 1.,
                            "centimeter" => 10.,
                            "inch" => 25.4,
                            "foot" => 304.8,
                            "meter" => 1000.,
                            other => return Err(format!("unknown 3MF unit: {other}")),
                        };
                        if let Some(required) = attrs.get("requiredextensions") {
                            // Only the production extension is interpreted here. Never claim
                            // exact geometry from a required extension we cannot interpret.
                            for prefix in required.split_whitespace() {
                                let qualified = format!("{prefix}:x");
                                if !bound(
                                    reader
                                        .resolve_element(quick_xml::name::QName(
                                            qualified.as_bytes(),
                                        ))
                                        .0,
                                    PRODUCTION,
                                ) {
                                    return Err(format!(
                                        "unsupported required 3MF extension: {prefix}"
                                    ));
                                }
                            }
                        }
                    }
                    (b"object", b"resources") if at(&stack, &[b"model", b"resources"]) => {
                        let attrs = attributes(tag, &reader)?;
                        let id = required(&attrs, "id")?
                            .parse::<u32>()
                            .map_err(|e| e.to_string())?;
                        if id == 0 || model.objects.insert(id, Object::default()).is_some() {
                            return Err("duplicate or zero 3MF object id".into());
                        }
                        current = Some(id);
                    }
                    (b"mesh", b"object") if at(&stack, &[b"model", b"resources", b"object"]) => {
                        let object = model
                            .objects
                            .get_mut(&current.ok_or("3MF mesh outside object")?)
                            .unwrap();
                        if object.mesh || !object.children.is_empty() {
                            return Err("3MF object has multiple geometry definitions".into());
                        }
                        object.mesh = true;
                    }
                    (b"vertex", b"vertices")
                        if at(
                            &stack,
                            &[b"model", b"resources", b"object", b"mesh", b"vertices"],
                        ) =>
                    {
                        let mut point = [None; 3];
                        for attr in tag.attributes() {
                            let attr = attr.map_err(|e| e.to_string())?;
                            let axis = match attr.key.as_ref() {
                                b"x" => 0,
                                b"y" => 1,
                                b"z" => 2,
                                _ => continue,
                            };
                            point[axis] = Some(number(
                                &attr
                                    .decode_and_unescape_value(reader.decoder())
                                    .map_err(|e| e.to_string())?,
                            )?);
                        }
                        let [x, y, z] = point;
                        let object = model
                            .objects
                            .get_mut(&current.ok_or("3MF vertex outside object")?)
                            .unwrap();
                        object.vertices.push([
                            x.ok_or("missing 3MF vertex x")?,
                            y.ok_or("missing 3MF vertex y")?,
                            z.ok_or("missing 3MF vertex z")?,
                        ]);
                        object.used.push(false);
                    }
                    (b"triangle", b"triangles")
                        if at(
                            &stack,
                            &[b"model", b"resources", b"object", b"mesh", b"triangles"],
                        ) =>
                    {
                        let object = model
                            .objects
                            .get_mut(&current.ok_or("3MF triangle outside object")?)
                            .unwrap();
                        let mut indices = [None; 3];
                        let mut painted = false;
                        for attr in tag.attributes() {
                            let attr = attr.map_err(|e| e.to_string())?;
                            let axis = match attr.key.as_ref() {
                                b"v1" => Some(0),
                                b"v2" => Some(1),
                                b"v3" => Some(2),
                                _ => None,
                            };
                            if let Some(axis) = axis {
                                indices[axis] = Some(
                                    attr.decode_and_unescape_value(reader.decoder())
                                        .map_err(|e| e.to_string())?
                                        .parse::<usize>()
                                        .map_err(|e| e.to_string())?,
                                );
                            }
                            painted |= attr.key.local_name().as_ref() == b"paint_color";
                        }
                        for index in indices {
                            let index = index.ok_or("missing 3MF triangle index")?;
                            *object
                                .used
                                .get_mut(index)
                                .ok_or("3MF triangle index outside vertex array")? = true;
                        }
                        stats.triangles += 1;
                        stats.painted += u64::from(painted);
                    }
                    (b"component", b"components")
                        if at(&stack, &[b"model", b"resources", b"object", b"components"]) =>
                    {
                        let object = model
                            .objects
                            .get_mut(&current.ok_or("3MF component outside object")?)
                            .unwrap();
                        if object.mesh {
                            return Err("3MF object mixes mesh and components".into());
                        }
                        object
                            .children
                            .push(instance(&attributes(tag, &reader)?, part)?);
                    }
                    (b"item", b"build") if at(&stack, &[b"model", b"build"]) => {
                        let attrs = attributes(tag, &reader)?;
                        match attrs.get("printable").map(String::as_str).unwrap_or("true") {
                            "true" | "1" => model.build.push(instance(&attrs, part)?),
                            "false" | "0" => {}
                            _ => return Err("invalid 3MF printable flag".into()),
                        }
                    }
                    _ => {}
                }
                if matches!(event, Event::Start(_)) {
                    stack.push(name.to_vec());
                }
            }
            Event::End(_) => {
                stack.pop();
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    if !seen_model || !stack.is_empty() {
        return Err("missing or incomplete 3MF core model".into());
    }
    Ok(model)
}
fn transform(point: [f64; 3], matrix: &Transform) -> [f64; 3] {
    std::array::from_fn(|i| {
        point[0] * matrix[i] + point[1] * matrix[i + 3] + point[2] * matrix[i + 6] + matrix[i + 9]
    })
}
// Stack traversal is bounded by graph size via active-path cycle detection;
// repeated instances remain distinct placements, with no approximation of rotations.
fn include_instance(
    instance: &Instance,
    models: &BTreeMap<String, Model>,
    chain: &mut Vec<Transform>,
    active: &mut BTreeSet<(String, u32)>,
    parent_unit: f64,
    bounds: &mut Bounds,
) -> Result<()> {
    let model = models
        .get(&instance.part)
        .ok_or_else(|| format!("missing 3MF model part: {}", instance.part))?;
    let object = model.objects.get(&instance.object).ok_or_else(|| {
        format!(
            "missing 3MF object {} in {}",
            instance.object, instance.part
        )
    })?;
    let key = (instance.part.clone(), instance.object);
    if active.len() >= 256 || !active.insert(key.clone()) {
        return Err("cyclic or excessively deep 3MF components".into());
    }
    if model.unit != parent_unit {
        return Err("3MF references parts with different units; export a flattened millimetre 3MF so the preflight and slicer share verified coordinates".into());
    }
    chain.push(instance.transform);
    for (point, used) in object.vertices.iter().zip(&object.used) {
        if !used {
            continue;
        }
        let mut point = *point;
        for matrix in chain.iter().rev() {
            point = transform(point, matrix);
        }
        if !point.iter().all(|v| v.is_finite()) {
            return Err("3MF transformed vertex is not finite".into());
        }
        bounds.include(point.map(Some));
    }
    for child in &object.children {
        include_instance(child, models, chain, active, model.unit, bounds)?;
    }
    if !object.mesh && object.children.is_empty() {
        return Err("built 3MF object has no geometry".into());
    }
    chain.pop();
    active.remove(&key);
    Ok(())
}

pub(super) fn stats(path: &Path) -> Result<MeshStats> {
    let mut archive = zip::ZipArchive::new(File::open(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let root = root_part(&mut archive)?;
    let mut stats = MeshStats::empty();
    let mut models = BTreeMap::new();
    for index in 0..archive.len() {
        let member = archive.by_index(index).map_err(|e| e.to_string())?;
        if !member.name().ends_with(".model") {
            continue;
        }
        let name = part_path(member.name())?;
        let model = read_model(BufReader::new(member), &name, &mut stats)?;
        if models.insert(name, model).is_some() {
            return Err("duplicate 3MF model part".into());
        }
    }
    for (part, model) in &models {
        if part != &root
            && model
                .objects
                .values()
                .flat_map(|o| &o.children)
                .any(|child| child.part != *part)
        {
            return Err("3MF child parts may only reference their own objects".into());
        }
    }
    let model = models.get(&root).ok_or("missing 3MF StartPart")?;
    for item in &model.build {
        // Put root units in an outer transform so build translations scale too.
        let scale = [
            model.unit, 0., 0., 0., model.unit, 0., 0., 0., model.unit, 0., 0., 0.,
        ];
        include_instance(
            item,
            &models,
            &mut vec![scale],
            &mut BTreeSet::new(),
            model.unit,
            &mut stats.bounds,
        )?;
    }
    if stats.bounds.low[0].is_none() {
        return Err("3MF build has no printable triangle geometry".into());
    }
    Ok(stats)
}
