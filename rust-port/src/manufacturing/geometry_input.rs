//! Small input checks for binding selectors/units, not mesh qualification.
use super::*;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};

pub(super) fn stl_triangles(geometry: &Geometry) -> Result<u64, ManufacturingFailure> {
    if geometry.artifact.path.extension().and_then(|s| s.to_str()) != Some("stl") {
        return Err(fail(
            "unsupported_selector",
            "Raw face indices currently require an STL artifact.",
            2,
            "Use an explicit spatial selector or retain unresolved mapping for container geometry.",
        ));
    }
    let mut file =
        crate::native_slice::resolver::open(&geometry.artifact.path).map_err(io_failure)?;
    let len = file.metadata().map_err(io_failure)?.len();
    let mut header = [0_u8; 84];
    if file.read_exact(&mut header).is_ok() {
        let count = u32::from_le_bytes(header[80..84].try_into().unwrap());
        if len == 84 + 50 * u64::from(count) && count > 0 {
            return Ok(u64::from(count));
        }
    }
    file.seek(SeekFrom::Start(0)).map_err(io_failure)?;
    let mut reader = BufReader::new(file);
    let mut count = 0_u64;
    let mut vertices = 0;
    let mut in_facet = false;
    let invalid = || {
        fail(
            "invalid_geometry",
            "Cannot establish the ASCII/binary STL triangle count.",
            2,
            "Reopen the accepted STL export; impossible selectors cannot be treated as mapped.",
        )
    };
    loop {
        let mut line = String::new();
        let n = Read::by_ref(&mut reader)
            .take(1025)
            .read_line(&mut line)
            .map_err(io_failure)?;
        if n == 0 {
            break;
        }
        if n > 1024 {
            return Err(invalid());
        }
        let words: Vec<_> = line.split_whitespace().collect();
        match words.first().copied() {
            Some("facet") if !in_facet => {
                in_facet = true;
                vertices = 0;
            }
            Some("vertex") if in_facet && words.len() == 4 => {
                if words[1..]
                    .iter()
                    .any(|s| s.parse::<f64>().ok().is_none_or(|n| !n.is_finite()))
                {
                    return Err(invalid());
                }
                vertices += 1;
            }
            Some("endfacet") if in_facet && vertices == 3 => {
                in_facet = false;
                count += 1;
            }
            Some("solid" | "endsolid" | "outer" | "endloop") | None => {}
            _ => return Err(invalid()),
        }
    }
    if in_facet || count == 0 {
        return Err(invalid());
    }
    Ok(count)
}

pub(super) fn units(
    geometry: &Geometry,
    resources: &ResourceBudget,
) -> Result<(), ManufacturingFailure> {
    let path = &geometry.artifact.path;
    match path.extension().and_then(|s| s.to_str()) {
        Some("stl") => Ok(()), // STL has no unit metadata; the explicit mm declaration remains a declaration.
        Some("3mf") => {
            let file = crate::native_slice::resolver::open(path).map_err(io_failure)?;
            // Zip's directory and entry descriptors are source-derived storage too.
            validation_reads::reserve(file.metadata().map_err(io_failure)?.len())
                .map_err(io_failure)?;
            let mut zip = zip::ZipArchive::new(file).map_err(|e| {
                fail(
                    "invalid_geometry",
                    e.to_string(),
                    2,
                    "Use a readable 3MF export.",
                )
            })?;
            let mut found = false;
            let mut remaining = resources.max_input_bytes.min(resources.memory_bytes);
            for index in 0..zip.len() {
                let mut entry = zip.by_index(index).map_err(|e| {
                    fail(
                        "invalid_geometry",
                        e.to_string(),
                        2,
                        "Use a readable 3MF export.",
                    )
                })?;
                if !entry.name().ends_with(".model") {
                    continue;
                }
                found = true;
                let limit = remaining.min(MAX_GEOMETRY_BYTES);
                if entry.size() > limit {
                    return Err(fail(
                        "resource_budget",
                        "3MF XML exceeds the declared read budget.",
                        1,
                        "Increase the explicit budget or choose a smaller source.",
                    ));
                }
                let capacity = entry.size().checked_add(1).ok_or_else(|| {
                    fail(
                        "resource_budget",
                        "3MF expansion size overflow.",
                        1,
                        "Use bounded source geometry.",
                    )
                })?;
                validation_reads::reserve(capacity).map_err(io_failure)?;
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(usize::try_from(capacity).map_err(|_| {
                        io_failure(std::io::Error::other("3MF expansion exceeds address range"))
                    })?)
                    .map_err(|_| {
                        fail(
                            "resource_budget",
                            "3MF expansion allocation failed.",
                            1,
                            "Use bounded source geometry.",
                        )
                    })?;
                Read::by_ref(&mut entry)
                    .take(capacity)
                    .read_to_end(&mut bytes)
                    .map_err(io_failure)?;
                if bytes.len() as u64 != capacity - 1 {
                    return Err(fail(
                        "resource_budget",
                        "Expanded 3MF XML exceeded its read budget.",
                        1,
                        "Use a bounded source export.",
                    ));
                }
                remaining -= bytes.len() as u64;
                let mut reader = quick_xml::Reader::from_reader(bytes.as_slice());
                let mut model = false;
                loop {
                    match reader.read_event() {
                        Ok(
                            quick_xml::events::Event::Start(e) | quick_xml::events::Event::Empty(e),
                        ) if e.local_name().as_ref() == b"model" => {
                            model = true;
                            for attribute in e.attributes() {
                                let attribute = attribute.map_err(|e| {
                                    fail(
                                        "invalid_geometry",
                                        e.to_string(),
                                        2,
                                        "Repair the malformed 3MF XML.",
                                    )
                                })?;
                                if attribute.key.as_ref() == b"unit"
                                    && attribute.value.as_ref() != b"millimeter"
                                {
                                    return Err(fail(
                                        "unit_mismatch",
                                        "3MF model unit disagrees with the declared millimetre frame.",
                                        2,
                                        "Convert in the authoring route and bind a new export; do not relabel inches as mm.",
                                    ));
                                }
                            }
                        }
                        Ok(quick_xml::events::Event::Eof) => break,
                        Err(e) => {
                            return Err(fail(
                                "invalid_geometry",
                                e.to_string(),
                                2,
                                "Use valid 3MF model XML.",
                            ));
                        }
                        _ => {}
                    }
                }
                if !model {
                    return Err(fail(
                        "invalid_geometry",
                        "3MF part lacks its model element.",
                        2,
                        "Use the accepted 3MF export.",
                    ));
                }
            }
            if !found {
                return Err(fail(
                    "invalid_geometry",
                    "3MF archive has no model part.",
                    2,
                    "Use the accepted 3MF export.",
                ));
            }
            Ok(())
        }
        _ => Err(fail(
            "unsupported_geometry",
            "The initial manufacturing request binds STL or 3MF geometry.",
            2,
            "Supply an explicit accepted mesh export, preserving the editable source record.",
        )),
    }
}
