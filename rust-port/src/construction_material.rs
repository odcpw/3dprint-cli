//! Independent reopened 3MF provenance check for Blender construction output.
use crate::evidence::digest;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct MaterialFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}
fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> MaterialFailure {
    MaterialFailure {
        code,
        message: message.into(),
        exit_code,
    }
}
fn artifact(value: &Value) -> Result<PathBuf, MaterialFailure> {
    let path = value["path"]
        .as_str()
        .ok_or_else(|| fail("material_manifest", "Artifact path missing.", 2))?;
    let sha = value["sha256"]
        .as_str()
        .ok_or_else(|| fail("material_manifest", "Artifact hash missing.", 2))?;
    let actual = digest(Path::new(path)).map_err(|e| fail("artifact_changed", e.to_string(), 5))?;
    if actual != sha {
        return Err(fail(
            "artifact_changed",
            format!("Artifact changed: {path}"),
            5,
        ));
    }
    Ok(PathBuf::from(path))
}
fn attribute(event: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<String> {
    event
        .attributes()
        .flatten()
        .find(|a| a.key.as_ref() == key)
        .and_then(|a| std::str::from_utf8(&a.value).ok().map(str::to_owned))
}
fn read_archive_member(
    archive: &mut zip::ZipArchive<File>,
    name: &str,
    limit: u64,
) -> Result<String, MaterialFailure> {
    let mut member = archive
        .by_name(name)
        .map_err(|e| fail("material_archive", e.to_string(), 1))?;
    if member.size() > limit {
        return Err(fail(
            "material_archive",
            format!("{name} exceeds audit budget"),
            2,
        ));
    }
    let mut text = String::new();
    member
        .read_to_string(&mut text)
        .map_err(|e| fail("material_archive", e.to_string(), 1))?;
    Ok(text)
}
pub fn verify(manifest: &Value) -> Result<Value, MaterialFailure> {
    if manifest["schema"] != "3dp/construction-material/1"
        || manifest["semantics"] != "surface-shell"
    {
        return Err(fail(
            "material_manifest",
            "Expected surface-shell construction manifest.",
            2,
        ));
    }
    let source = artifact(&manifest["source_blend"])?;
    let derivative = artifact(&manifest["derivative_blend"])?;
    let archive_path = artifact(&manifest["export_3mf"])?;
    for (path, extension) in [
        (&source, "blend"),
        (&derivative, "blend"),
        (&archive_path, "3mf"),
    ] {
        if path.extension().and_then(|v| v.to_str()) != Some(extension) {
            return Err(fail(
                "material_manifest",
                format!("Expected .{extension} artifact"),
                2,
            ));
        }
    }
    let registry = if manifest["registry"].get("path").is_some() {
        serde_json::from_slice::<Value>(
            &fs::read(artifact(&manifest["registry"])?)
                .map_err(|e| fail("material_manifest", e.to_string(), 2))?,
        )
        .map_err(|e| fail("material_manifest", e.to_string(), 2))?
    } else {
        manifest["registry"].clone()
    };
    if registry["schema"] != "3dp/regions/1"
        || registry["precedence"] != "ordered-last-assignment-wins"
    {
        return Err(fail("material_manifest", "Invalid region registry.", 2));
    }
    let materials = registry["materials"]
        .as_array()
        .ok_or_else(|| fail("material_manifest", "Missing materials.", 2))?;
    let regions = registry["regions"]
        .as_array()
        .ok_or_else(|| fail("material_manifest", "Missing regions.", 2))?;
    let index = registry["storage_index"]
        .as_array()
        .ok_or_else(|| fail("material_manifest", "Missing storage index.", 2))?;
    let mapping = registry["filament_mapping"]
        .as_object()
        .ok_or_else(|| fail("material_manifest", "Missing filament mapping.", 2))?;
    let spools = manifest["expected_spool_mapping"]
        .as_object()
        .ok_or_else(|| fail("material_manifest", "Missing expected spool mapping.", 2))?;
    if mapping != spools || index.len() != regions.len() || index.len() != mapping.len() {
        return Err(fail(
            "material_manifest",
            "Region and spool mappings differ.",
            2,
        ));
    }
    let mut region_material = HashMap::new();
    for region in regions {
        let id = region["id"]
            .as_str()
            .ok_or_else(|| fail("material_manifest", "Invalid region ID.", 2))?;
        let material = region["material"]
            .as_str()
            .ok_or_else(|| fail("material_manifest", "Invalid region material.", 2))?;
        if region_material
            .insert(id.to_owned(), material.to_owned())
            .is_some()
        {
            return Err(fail("material_manifest", "Duplicate region ID.", 2));
        }
    }
    let material_ids: HashSet<_> = materials.iter().filter_map(|m| m["id"].as_str()).collect();
    if material_ids.len() != materials.len()
        || region_material
            .values()
            .any(|m| !material_ids.contains(m.as_str()))
    {
        return Err(fail("material_manifest", "Invalid material identities.", 2));
    }
    let mut names = HashSet::new();
    for item in index {
        let id = item
            .as_str()
            .ok_or_else(|| fail("material_manifest", "Invalid storage index.", 2))?;
        if !names.insert(id) || !region_material.contains_key(id) || !mapping.contains_key(id) {
            return Err(fail("material_manifest", "Invalid storage index.", 2));
        }
    }
    let required = manifest["required_materials"]
        .as_array()
        .ok_or_else(|| fail("material_manifest", "Missing required materials.", 2))?;
    let required_regions = manifest["required_regions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if required.is_empty()
        || required
            .iter()
            .any(|v| !v.as_str().is_some_and(|id| material_ids.contains(id)))
        || required_regions
            .iter()
            .any(|v| !v.as_str().is_some_and(|id| names.contains(id)))
    {
        return Err(fail(
            "material_manifest",
            "Required identities are not declared.",
            2,
        ));
    }
    let file = File::open(&archive_path).map_err(|e| fail("material_archive", e.to_string(), 1))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| fail("material_archive", e.to_string(), 1))?;
    let expected: HashSet<String> = [
        "[Content_Types].xml",
        "_rels/.rels",
        "3D/3dmodel.model",
        "Metadata/3dp-regions.json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let actual: HashSet<_> = (0..archive.len())
        .map(|i| archive.by_index(i).map(|f| f.name().to_owned()))
        .collect::<Result<_, _>>()
        .map_err(|e| fail("material_archive", e.to_string(), 1))?;
    if actual != expected || archive.len() != 4 {
        return Err(fail(
            "material_archive",
            "Expected one simple painted 3MF with one metadata record.",
            1,
        ));
    }
    let saved: Value = serde_json::from_str(&read_archive_member(
        &mut archive,
        "Metadata/3dp-regions.json",
        16 * 1024 * 1024,
    )?)
    .map_err(|e| fail("material_archive", e.to_string(), 1))?;
    if saved["schema"] != "3dp/3mf-regions/1"
        || saved["registry"] != registry
        || saved["geometry_key"] != registry["geometry_key"]
        || saved["coordinates"]
            != "world millimetres; transform baked into vertices; identity build transform"
    {
        return Err(fail(
            "material_provenance",
            "Exported region registry or coordinate frame changed.",
            1,
        ));
    }
    let palette = saved["palette"]
        .as_array()
        .ok_or_else(|| fail("material_archive", "Missing palette.", 1))?;
    let region_indices = saved["triangle_regions"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| fail("material_archive", "Missing triangle provenance.", 1))?;
    let intended: Vec<Value> = index
        .iter()
        .filter_map(|id| mapping.get(id.as_str()?))
        .fold(Vec::new(), |mut out, item| {
            if !out.contains(item) {
                out.push(item.clone());
            }
            out
        });
    if palette != &intended || palette.len() > 4 {
        return Err(fail(
            "material_mapping",
            "3MF spool order disagrees with named mapping.",
            1,
        ));
    }
    let xml = read_archive_member(&mut archive, "3D/3dmodel.model", 256 * 1024 * 1024)?;
    let mut reader = Reader::from_str(&xml);
    let mut vertex_count = 0usize;
    let mut triangle_count = 0usize;
    let mut object_count = 0usize;
    let mut build_count = 0usize;
    let mut low = [f64::INFINITY; 3];
    let mut high = [f64::NEG_INFINITY; 3];
    let mut counts: HashMap<String, usize> = HashMap::new();
    loop {
        match reader
            .read_event()
            .map_err(|e| fail("material_archive", e.to_string(), 1))?
        {
            Event::Start(e) | Event::Empty(e) => {
                let tag = e.local_name();
                match tag.as_ref() {
                    b"model" => {
                        if attribute(&e, b"unit").as_deref() != Some("millimeter")
                            || attribute(&e, b"xmlns").as_deref()
                                != Some("http://schemas.microsoft.com/3dmanufacturing/core/2015/02")
                        {
                            return Err(fail(
                                "material_archive",
                                "Invalid 3MF units or namespace.",
                                1,
                            ));
                        }
                    }
                    b"vertex" => {
                        for (axis, key) in [b"x".as_slice(), b"y", b"z"].into_iter().enumerate() {
                            let value = attribute(&e, key)
                                .and_then(|v| v.parse::<f64>().ok())
                                .filter(|v| v.is_finite())
                                .ok_or_else(|| {
                                    fail("material_archive", "Invalid 3MF vertex.", 1)
                                })?;
                            low[axis] = low[axis].min(value);
                            high[axis] = high[axis].max(value);
                        }
                        vertex_count += 1;
                    }
                    b"triangle" => {
                        let vertices = [b"v1".as_slice(), b"v2", b"v3"]
                            .map(|key| attribute(&e, key).and_then(|v| v.parse::<usize>().ok()));
                        if vertices.iter().any(|v| v.is_none_or(|n| n >= vertex_count))
                            || vertices[0] == vertices[1]
                            || vertices[0] == vertices[2]
                            || vertices[1] == vertices[2]
                        {
                            return Err(fail(
                                "material_archive",
                                "Invalid 3MF triangle indices.",
                                1,
                            ));
                        }
                        let region_index = region_indices
                            .get(triangle_count)
                            .and_then(Value::as_u64)
                            .filter(|i| (*i as usize) < index.len())
                            .ok_or_else(|| {
                                fail("material_archive", "Triangle provenance mismatch.", 1)
                            })? as usize;
                        let region = index[region_index].as_str().unwrap();
                        let filament = &mapping[region];
                        let slot = palette
                            .iter()
                            .position(|value| value == filament)
                            .ok_or_else(|| fail("material_mapping", "Unknown spool.", 1))?;
                        let paint = ["4", "8", "0C", "1C", "2C", "3C", "4C", "5C"][slot];
                        if attribute(&e, b"paint_color").as_deref() != Some(paint) {
                            return Err(fail(
                                "material_archive",
                                "Triangle paint disagrees with named spool.",
                                1,
                            ));
                        }
                        *counts.entry(region.to_owned()).or_default() += 1;
                        triangle_count += 1;
                    }
                    b"object" => {
                        object_count += 1;
                        if attribute(&e, b"id").as_deref() != Some("1")
                            || attribute(&e, b"type").as_deref() != Some("model")
                        {
                            return Err(fail("material_archive", "Unexpected 3MF object.", 1));
                        }
                    }
                    b"item" => {
                        build_count += 1;
                        if attribute(&e, b"objectid").as_deref() != Some("1") {
                            return Err(fail("material_archive", "Unexpected 3MF build item.", 1));
                        }
                    }
                    b"components" => {
                        return Err(fail(
                            "material_archive",
                            "Unexpected component geometry.",
                            1,
                        ));
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if object_count != 1
        || build_count != 1
        || vertex_count == 0
        || triangle_count != region_indices.len()
    {
        return Err(fail(
            "material_archive",
            "3MF object, build or triangle count changed.",
            1,
        ));
    }
    artifact(&manifest["export_3mf"])?;
    let mut by_material = serde_json::Map::new();
    let mut by_region = serde_json::Map::new();
    let mut by_spool = serde_json::Map::new();
    for id in index {
        let id = id.as_str().unwrap();
        let count = *counts.get(id).unwrap_or(&0);
        by_region.insert(id.to_owned(), json!(count));
    }
    for id in &material_ids {
        let count = region_material
            .iter()
            .filter(|(_, material)| material.as_str() == *id)
            .map(|(region, _)| counts.get(region).copied().unwrap_or(0))
            .sum::<usize>();
        by_material.insert((*id).to_owned(), json!(count));
    }
    for spool in palette {
        let spool = spool.as_str().unwrap_or("");
        let count = mapping
            .iter()
            .filter(|(_, value)| value.as_str() == Some(spool))
            .map(|(region, _)| counts.get(region).copied().unwrap_or(0))
            .sum::<usize>();
        by_spool.insert(spool.to_owned(), json!(count));
    }
    if required
        .iter()
        .any(|id| by_material[id.as_str().unwrap()].as_u64() == Some(0))
        || required_regions
            .iter()
            .any(|id| by_region[id.as_str().unwrap()].as_u64() == Some(0))
    {
        return Err(fail(
            "material_lost",
            "A required material or region has no exported surface triangles.",
            1,
        ));
    }
    Ok(
        json!({"schema":"3dp/construction-material-check/1","source_blend":manifest["source_blend"],
        "derivative_blend":manifest["derivative_blend"],"export_3mf":manifest["export_3mf"],
        "semantics":"surface-shell","surface_region_triangles":by_region,
        "display_material_triangles":by_material,"filament_triangles":by_spool,
        "spool_order":palette,"vertices":vertex_count,"triangles":triangle_count,
        "bounds_mm":[low,high],"reopened":true,"internal_material_volumes_verified":false}),
    )
}

/// Pack independently reopened closed volumes into one registered QIDI project.
/// The template contributes printer settings; every geometry byte comes from the
/// hash-bound construction manifest.
pub fn package_volumes(
    manifest: &Value,
    template: &Path,
    output: &Path,
    filament_order: &[String],
) -> Result<Value, MaterialFailure> {
    if manifest["schema"] != "3dp/material-volume-handoff/1" {
        return Err(fail(
            "material_volume",
            "Expected material-volume construction manifest.",
            2,
        ));
    }
    for key in ["source", "derivative", "construction_report"] {
        artifact(&manifest[key])?;
    }
    let parts = manifest["parts"]
        .as_array()
        .filter(|v| (2..=4).contains(&v.len()))
        .ok_or_else(|| fail("material_volume", "Declare 2–4 closed material parts.", 2))?;
    if filament_order.len() != parts.len()
        || filament_order.iter().collect::<HashSet<_>>().len() != parts.len()
        || parts
            .iter()
            .filter_map(|v| v["filament"].as_str())
            .collect::<HashSet<_>>()
            != filament_order.iter().map(String::as_str).collect()
    {
        return Err(fail(
            "material_volume",
            "filament_order must name every part spool exactly once.",
            2,
        ));
    }
    crate::qidi_kernel::preflight_multipart(template, true)
        .map_err(|e| fail("material_volume", e.message, e.exit_code))?;
    let file = File::open(template).map_err(|e| fail("material_volume", e.to_string(), 2))?;
    let mut template_zip =
        zip::ZipArchive::new(file).map_err(|e| fail("material_volume", e.to_string(), 2))?;
    let settings_text = read_archive_member(
        &mut template_zip,
        "Metadata/project_settings.config",
        16 * 1024 * 1024,
    )?;
    let settings: Value = serde_json::from_str(&settings_text)
        .map_err(|e| fail("material_volume", e.to_string(), 2))?;
    let template_model =
        read_archive_member(&mut template_zip, "3D/3dmodel.model", 16 * 1024 * 1024)?;
    let application = regex::Regex::new(r#"<metadata\s+name="Application">([^<]+)</metadata>"#)
        .unwrap()
        .captures(&template_model)
        .and_then(|v| v.get(1))
        .map(|v| v.as_str())
        .filter(|v| v.starts_with("QIDIStudio-"))
        .ok_or_else(|| {
            fail(
                "material_volume",
                "Template needs a QIDIStudio application identity.",
                2,
            )
        })?;
    if settings["filament_colour"]
        .as_array()
        .is_none_or(|v| v.len() < parts.len())
    {
        return Err(fail(
            "material_volume",
            "Template has too few filament slots.",
            2,
        ));
    }
    if output.exists() {
        return Err(fail(
            "output_exists",
            format!("Output exists: {}", output.display()),
            5,
        ));
    }
    let root_id = parts.len() + 1;
    let header = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\" xmlns:QIDIStudio=\"http://schemas.qiditech.com/package/2021\" xmlns:p=\"http://schemas.microsoft.com/3dmanufacturing/production/2015/06\" requiredextensions=\"p\"><metadata name=\"Application\">{application}</metadata><metadata name=\"QIDIStudio:3mfVersion\">1</metadata>"
    );
    let mut root =
        format!("{header}<resources><object id=\"{root_id}\" type=\"model\"><components>");
    let mut config = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><config><object id=\"{root_id}\"><metadata key=\"name\" value=\"3dp registered material volumes\"/><metadata key=\"extruder\" value=\"1\"/>"
    );
    let mut relations="<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">".to_owned();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut witnesses = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        artifact(&part["model"])?;
        let archive_path = artifact(&part["archive_3mf"])?;
        let file =
            File::open(&archive_path).map_err(|e| fail("material_volume", e.to_string(), 1))?;
        let mut source =
            zip::ZipArchive::new(file).map_err(|e| fail("material_volume", e.to_string(), 1))?;
        let xml = read_archive_member(&mut source, "3D/3dmodel.model", 256 * 1024 * 1024)?;
        let mut reader = Reader::from_str(&xml);
        let mut vertices = Vec::new();
        let mut triangles = Vec::new();
        let mut unit = false;
        loop {
            match reader
                .read_event()
                .map_err(|e| fail("material_volume", e.to_string(), 1))?
            {
                Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                    b"model" => unit = attribute(&e, b"unit").as_deref() == Some("millimeter"),
                    b"vertex" => {
                        let point = [b"x".as_slice(), b"y", b"z"]
                            .map(|key| attribute(&e, key).and_then(|v| v.parse::<f64>().ok()));
                        if point.iter().any(|v| v.is_none_or(|n| !n.is_finite())) {
                            return Err(fail(
                                "material_volume",
                                "Invalid source volume coordinate.",
                                1,
                            ));
                        }
                        vertices.push([point[0].unwrap(), point[1].unwrap(), point[2].unwrap()]);
                    }
                    b"triangle" => {
                        let face = [b"v1".as_slice(), b"v2", b"v3"]
                            .map(|key| attribute(&e, key).and_then(|v| v.parse::<usize>().ok()));
                        if attribute(&e, b"paint_color").as_deref() != Some("4")
                            || face.iter().any(|v| v.is_none_or(|n| n >= vertices.len()))
                            || face[0] == face[1]
                            || face[0] == face[2]
                            || face[1] == face[2]
                        {
                            return Err(fail(
                                "material_volume",
                                "Source volume is not valid mono-colour geometry.",
                                1,
                            ));
                        }
                        triangles.push([face[0].unwrap(), face[1].unwrap(), face[2].unwrap()]);
                    }
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
        }
        if !unit || vertices.is_empty() || triangles.is_empty() {
            return Err(fail(
                "material_volume",
                "Source volume lacks closed mono-colour 3MF geometry.",
                1,
            ));
        }
        let material = part["material"]
            .as_str()
            .ok_or_else(|| fail("material_volume", "Part material missing.", 2))?;
        let filament = part["filament"].as_str().unwrap();
        let slot = filament_order.iter().position(|v| v == filament).unwrap() + 1;
        let number = index + 1;
        let name = format!("3D/Objects/object_{number}.model");
        let mut part_xml =
            format!("{header}<resources><object id=\"{number}\" type=\"model\"><mesh><vertices>");
        for [x, y, z] in &vertices {
            part_xml.push_str(&format!("<vertex x=\"{x}\" y=\"{y}\" z=\"{z}\"/>"));
        }
        part_xml.push_str("</vertices><triangles>");
        for [a, b, c] in &triangles {
            part_xml.push_str(&format!("<triangle v1=\"{a}\" v2=\"{b}\" v3=\"{c}\"/>"));
        }
        part_xml.push_str("</triangles></mesh></object></resources></model>");
        entries.push((name.clone(), part_xml));
        root.push_str(&format!("<component p:path=\"/{name}\" objectid=\"{number}\" transform=\"1 0 0 0 1 0 0 0 1 0 0 0\"/>"));
        relations.push_str(&format!("<Relationship Target=\"/{name}\" Id=\"rel-{number}\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/>"));
        config.push_str(&format!("<part id=\"{number}\" subtype=\"normal_part\"><metadata key=\"name\" value=\"{material}\"/><metadata key=\"extruder\" value=\"{slot}\"/><mesh_stat face_count=\"{}\" edges_fixed=\"0\" degenerate_facets=\"0\" facets_removed=\"0\" facets_reversed=\"0\" backwards_edges=\"0\"/></part>",triangles.len()));
        witnesses.push(json!({"material":material,"filament":filament,"extruder":slot,"vertices":vertices.len(),
            "triangles":triangles.len(),"source_3mf_sha256":part["archive_3mf"]["sha256"]}));
    }
    root.push_str(&format!("</components></object></resources><build><item objectid=\"{root_id}\" transform=\"1 0 0 0 1 0 0 0 1 0 0 0\" printable=\"1\"/></build></model>"));
    config.push_str(&format!("</object><plate><metadata key=\"plater_id\" value=\"1\"/><model_instance><metadata key=\"object_id\" value=\"{root_id}\"/><metadata key=\"instance_id\" value=\"0\"/></model_instance></plate><assemble></assemble></config>"));
    relations.push_str("</Relationships>");
    entries.extend([
        ("3D/3dmodel.model".into(),root),
        ("3D/_rels/3dmodel.model.rels".into(),relations),
        ("Metadata/model_settings.config".into(),config),
        ("Metadata/project_settings.config".into(),settings_text),
        ("_rels/.rels".into(),"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Target=\"/3D/3dmodel.model\" Id=\"rel-1\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/></Relationships>".into()),
        ("[Content_Types].xml".into(),"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/></Types>".into())
    ]);
    let file = File::create(output).map_err(|e| fail("material_volume", e.to_string(), 4))?;
    let mut archive = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, content) in entries {
        archive
            .start_file(&name, options)
            .map_err(|e| fail("material_volume", e.to_string(), 4))?;
        archive
            .write_all(content.as_bytes())
            .map_err(|e| fail("material_volume", e.to_string(), 4))?;
    }
    archive
        .finish()
        .map_err(|e| fail("material_volume", e.to_string(), 4))?;
    let mut reopened = zip::ZipArchive::new(
        File::open(output).map_err(|e| fail("material_volume", e.to_string(), 4))?,
    )
    .map_err(|e| fail("material_volume", e.to_string(), 4))?;
    let saved_config = read_archive_member(
        &mut reopened,
        "Metadata/model_settings.config",
        16 * 1024 * 1024,
    )?;
    let extruder_pattern =
        regex::Regex::new(r#"<metadata key="extruder" value="([0-9]+)"/>"#).unwrap();
    let actual_slots: Vec<usize> = extruder_pattern
        .captures_iter(&saved_config)
        .filter_map(|item| item[1].parse().ok())
        .collect();
    let expected_slots: Vec<usize> = std::iter::once(1)
        .chain(
            witnesses
                .iter()
                .map(|v| v["extruder"].as_u64().unwrap() as usize),
        )
        .collect();
    if actual_slots != expected_slots {
        return Err(fail(
            "material_volume",
            "Reopened project lost a per-part extruder.",
            1,
        ));
    }
    for (index, witness) in witnesses.iter().enumerate() {
        let xml = read_archive_member(
            &mut reopened,
            &format!("3D/Objects/object_{}.model", index + 1),
            256 * 1024 * 1024,
        )?;
        let mut reader = Reader::from_str(&xml);
        let mut vertices = 0;
        let mut triangles = 0;
        let mut unit = false;
        loop {
            match reader
                .read_event()
                .map_err(|e| fail("material_volume", e.to_string(), 1))?
            {
                Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                    b"model" => unit = attribute(&e, b"unit").as_deref() == Some("millimeter"),
                    b"vertex" => vertices += 1,
                    b"triangle" => triangles += 1,
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
        }
        if !unit
            || vertices != witness["vertices"].as_u64().unwrap() as usize
            || triangles != witness["triangles"].as_u64().unwrap() as usize
        {
            return Err(fail(
                "material_volume",
                "Reopened project changed a material-volume mesh.",
                1,
            ));
        }
    }
    crate::qidi_kernel::preflight_multipart(output, false)
        .map_err(|e| fail("material_volume", e.message, e.exit_code))?;
    let project = json!({"path":output,"sha256":digest(output).map_err(|e|fail("material_volume",e.to_string(),4))?});
    let template_art = json!({"path":template,"sha256":digest(template).map_err(|e|fail("material_volume",e.to_string(),4))?});
    Ok(
        json!({"schema":"3dp/material-volume-project/1","project":project,
        "template":template_art,"filament_order":filament_order,
        "bed_translation_mm":manifest["bed_translation_mm"],"parts":witnesses,
        "semantics":"closed volumes in one object; per-part extruders verified in archive; sliced deposition pending"}),
    )
}

fn spatial_handoff(
    gcode: &Path,
    spool_tools: &Value,
    zones: &Value,
    project: Option<&Path>,
) -> Result<Value, MaterialFailure> {
    let mapping = spool_tools.as_object().ok_or_else(|| {
        fail(
            "material_handoff",
            "Map each spool to one zero-based slicer tool.",
            2,
        )
    })?;
    if mapping.is_empty()
        || mapping.values().any(|v| v.as_u64().is_none_or(|n| n > 3))
        || mapping
            .values()
            .filter_map(Value::as_u64)
            .collect::<HashSet<_>>()
            .len()
            != mapping.len()
    {
        return Err(fail(
            "material_handoff",
            "Spool tools must be distinct integers in [0,3].",
            2,
        ));
    }
    let zones = zones.as_array().filter(|v| !v.is_empty()).ok_or_else(|| {
        fail(
            "material_handoff",
            "At least one named spatial witness is required.",
            2,
        )
    })?;
    let expected: HashSet<_> = mapping.values().filter_map(Value::as_u64).collect();
    if zones
        .iter()
        .filter_map(|v| v["tool"].as_u64())
        .collect::<HashSet<_>>()
        != expected
        || zones
            .iter()
            .any(|v| v["tool"].as_u64().is_none_or(|n| !expected.contains(&n)))
    {
        return Err(fail(
            "material_handoff",
            "Every spool needs a named spatial witness.",
            2,
        ));
    }
    let implementation = crate::repository::root()
        .map_err(|e| fail(e.code, e.message, e.exit_code))?
        .join("rust-port/src/spatial.rs");
    let expectations = json!({"schema":"3dp/toolpath-expectations/1","zones":zones});
    let paths = crate::spatial::analyze(
        gcode,
        Some(&expectations),
        project,
        5_000_000,
        15_000_000,
        &implementation,
    )
    .map_err(|e| fail("material_handoff", e, 1))?;
    if paths["spatially_verified"] != true {
        return Err(fail(
            "material_handoff",
            "Actual model extrusion failed in a declared spatial zone.",
            1,
        ));
    }
    let actual: HashSet<_> = paths["model_by_tool"]
        .as_object()
        .ok_or_else(|| fail("material_handoff", "No model toolpaths.", 1))?
        .keys()
        .filter_map(|v| v.parse::<u64>().ok())
        .collect();
    if actual != expected {
        return Err(fail(
            "material_handoff",
            "Actual model tool set differs from declared spools.",
            1,
        ));
    }
    Ok(paths)
}

pub fn verify_surface_handoff(
    manifest: &Value,
    gcode: &Path,
    spool_tools: &Value,
    zones: &Value,
    project: Option<&Path>,
) -> Result<Value, MaterialFailure> {
    let painted = verify(manifest)?;
    let actual_spools: HashSet<_> = painted["filament_triangles"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, count)| count.as_u64().unwrap_or(0) > 0)
        .map(|(name, _)| name.as_str())
        .collect();
    let mapping = spool_tools
        .as_object()
        .ok_or_else(|| fail("material_handoff", "Spool-to-tool mapping is required.", 2))?;
    if mapping.keys().map(String::as_str).collect::<HashSet<_>>() != actual_spools {
        return Err(fail(
            "material_handoff",
            "Map every painted spool to one slicer tool.",
            2,
        ));
    }
    let paths = spatial_handoff(gcode, spool_tools, zones, project)?;
    Ok(
        json!({"schema":"3dp/construction-handoff/1","material":painted,
        "gcode":paths["gcode"],"project":paths["project"],"spool_tools":spool_tools,
        "spatial_paths":paths,"spatially_verified":true,"print_ready":false,
        "scope":"Actual slicer-commanded model extrusion in declared surface zones; internal volume, manual change and physical print unverified."}),
    )
}

pub fn verify_volume_handoff(
    manifest: &Value,
    project_report: &Value,
    gcode: &Path,
    spool_tools: &Value,
    zones: &Value,
    project: Option<&Path>,
) -> Result<Value, MaterialFailure> {
    if manifest["schema"] != "3dp/material-volume-handoff/1"
        || project_report["schema"] != "3dp/material-volume-project/1"
    {
        return Err(fail(
            "material_handoff",
            "Expected volume and QIDI project reports.",
            2,
        ));
    }
    for key in ["source", "derivative", "construction_report"] {
        artifact(&manifest[key])?;
    }
    for key in ["project", "template"] {
        artifact(&project_report[key])?;
    }
    let construction: Value = serde_json::from_slice(
        &fs::read(artifact(&manifest["construction_report"])?)
            .map_err(|e| fail("material_handoff", e.to_string(), 1))?,
    )
    .map_err(|e| fail("material_handoff", e.to_string(), 1))?;
    let parts = manifest["parts"]
        .as_array()
        .ok_or_else(|| fail("material_handoff", "Missing construction parts.", 1))?;
    let project_parts = project_report["parts"]
        .as_array()
        .ok_or_else(|| fail("material_handoff", "Missing project parts.", 1))?;
    if construction["geometry_gate_passed"] != true
        || construction["material_volumes"]["schema"] != "3dp/material-volumes/1"
        || construction["material_volumes"]["semantics"]
            != "closed non-overlapping volumes; first priority owns overlap"
        || construction["material_volumes"]["parts"]
            .as_array()
            .is_none_or(|v| v.len() != parts.len())
    {
        return Err(fail(
            "material_handoff",
            "Construction did not qualify the declared bulk volumes.",
            1,
        ));
    }
    if parts.len() != project_parts.len()
        || manifest["bed_translation_mm"] != project_report["bed_translation_mm"]
    {
        return Err(fail(
            "material_handoff",
            "Project part count or bed transform changed.",
            1,
        ));
    }
    let mut source_parts = HashSet::new();
    for part in parts {
        artifact(&part["model"])?;
        artifact(&part["archive_3mf"])?;
        source_parts.insert((
            part["material"].as_str().unwrap_or("").to_owned(),
            part["filament"].as_str().unwrap_or("").to_owned(),
            part["archive_3mf"]["sha256"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
        ));
    }
    let project_parts_set: HashSet<_> = project_parts
        .iter()
        .map(|part| {
            (
                part["material"].as_str().unwrap_or("").to_owned(),
                part["filament"].as_str().unwrap_or("").to_owned(),
                part["source_3mf_sha256"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    if source_parts.len() != parts.len() || source_parts != project_parts_set {
        return Err(fail(
            "material_handoff",
            "Project parts lost or swapped volume material provenance.",
            1,
        ));
    }
    let mapping = spool_tools
        .as_object()
        .ok_or_else(|| fail("material_handoff", "Spool mapping required.", 2))?;
    if mapping.keys().map(String::as_str).collect::<HashSet<_>>()
        != parts
            .iter()
            .filter_map(|p| p["filament"].as_str())
            .collect()
        || project_parts.iter().any(|part| {
            let spool = part["filament"].as_str().unwrap_or("");
            mapping.get(spool).and_then(Value::as_u64)
                != part["extruder"].as_u64().and_then(|n| n.checked_sub(1))
        })
    {
        return Err(fail(
            "material_handoff",
            "Part extruders or spool tools changed.",
            1,
        ));
    }
    let paths = spatial_handoff(gcode, spool_tools, zones, project)?;
    Ok(
        json!({"schema":"3dp/material-volume-handoff-check/1","project_3mf":project_report["project"],
        "gcode":paths["gcode"],"spool_tools":spool_tools,"spatial_paths":paths,
        "internal_material_volumes_verified":true,"spatially_verified":true,"print_ready":false,
        "scope":"Closed non-overlapping volume partition and actual offline model extrusion; manual filament changes, fit and physical print remain separate."}),
    )
}
