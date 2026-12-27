//! A plain core 3MF whose model part is larger than 16 MiB freezes through the
//! FS01 route; the geometry member is bounded by the request's declared input
//! bytes (up to 512 MiB, as an STL is), not by the 16 MiB JSON document limit.
use std::{fmt::Write as _, fs, io::Write as _};
use threedp_rs::manufacturing as m;

#[path = "fixtures/analytical_spacer.rs"]
mod spacer;

/// A closed box whose six faces are each subdivided into `n` x `n` quads,
/// written as plain core 3MF XML in millimetres.
fn subdivided_box_model(extent: [f64; 3], n: usize) -> String {
    let mut vertices = String::new();
    let mut triangles = String::new();
    let mut count = 0usize;
    // Every face gets its own vertex grid; the mesh stays closed because
    // welding by coordinate happens at load, and freezing only reads units.
    let faces: [(usize, usize, usize, f64, bool); 6] = [
        (0, 1, 2, 0., true),
        (0, 1, 2, extent[2], false),
        (0, 2, 1, 0., false),
        (0, 2, 1, extent[1], true),
        (1, 2, 0, 0., true),
        (1, 2, 0, extent[0], false),
    ];
    for (u, v, w, level, flip) in faces {
        let base = count;
        for i in 0..=n {
            for j in 0..=n {
                let mut p = [0f64; 3];
                p[u] = extent[u] * i as f64 / n as f64;
                p[v] = extent[v] * j as f64 / n as f64;
                p[w] = level;
                writeln!(
                    vertices,
                    "<vertex x=\"{:.4}\" y=\"{:.4}\" z=\"{:.4}\"/>",
                    p[0], p[1], p[2]
                )
                .unwrap();
                count += 1;
            }
        }
        for i in 0..n {
            for j in 0..n {
                let a = base + i * (n + 1) + j;
                let b = a + 1;
                let c = a + n + 1;
                let d = c + 1;
                let (t1, t2) = if flip {
                    ([a, c, b], [b, c, d])
                } else {
                    ([a, b, c], [b, d, c])
                };
                for t in [t1, t2] {
                    writeln!(
                        triangles,
                        "<triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>",
                        t[0], t[1], t[2]
                    )
                    .unwrap();
                }
            }
        }
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">\n<resources>\n<object id=\"1\" name=\"model\" type=\"model\">\n<mesh>\n<vertices>\n{vertices}</vertices>\n<triangles>\n{triangles}</triangles>\n</mesh>\n</object>\n</resources>\n<build>\n<item objectid=\"1\"/>\n</build>\n</model>\n"
    )
}

fn write_plain_3mf(path: &std::path::Path, model: &str) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("[Content_Types].xml", options).unwrap();
    zip.write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/></Types>").unwrap();
    zip.start_file("_rels/.rels", options).unwrap();
    zip.write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Target=\"/3D/3dmodel.model\" Id=\"rel0\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/></Relationships>").unwrap();
    zip.start_file("3D/3dmodel.model", options).unwrap();
    zip.write_all(model.as_bytes()).unwrap();
    zip.finish().unwrap();
}

#[test]
fn plain_3mf_model_part_above_16_mib_freezes_under_the_declared_input_bound() {
    let temp = spacer::Temp::new("fs01-3mf-bound");
    fs::create_dir_all(temp.0.join("cad")).unwrap();
    let extent = [8., 4., 0.36];
    let model = subdivided_box_model(extent, 180);
    let model_bytes = model.len() as u64;
    assert!(
        model_bytes > 16 * 1024 * 1024,
        "the model part must exceed the old 16 MiB constant: {model_bytes} bytes"
    );
    let mesh = temp.0.join("cad/spacer.3mf");
    write_plain_3mf(&mesh, &model);
    // The archive is deflated; the bound applies to the expanded model part.
    let archive = zip::ZipArchive::new(fs::File::open(&mesh).unwrap()).unwrap();
    assert_eq!(
        archive
            .file_names()
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>(),
        ["3D/3dmodel.model", "[Content_Types].xml", "_rels/.rels"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    drop(archive);

    let mut request = spacer::spacer_request(&temp, "spacer.3mf", extent);
    request.resources.max_input_bytes = 64 * 1024 * 1024;
    let frozen = m::freeze(&temp.0, request.clone()).unwrap();
    frozen.verify().unwrap();
    assert!(
        frozen
            .request()
            .declaration()
            .objects[0]
            .geometry
            .artifact
            .path
            .ends_with("spacer.3mf")
    );

    // The declared input bound is what bounds the member now: below the
    // expanded model part it still refuses as a typed resource refusal.
    request.resources.max_input_bytes = 8 * 1024 * 1024;
    let refused = m::freeze(&temp.0, request).unwrap_err();
    assert_eq!(refused.code, "resource_budget", "{refused:?}");
}
