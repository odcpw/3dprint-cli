//! Validation of the engineered design brief and its CAD-readiness gates.

use crate::docs_cad::{Context, DocError, choice, name, number, object, sequence, text};
use crate::docs_input;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const FIT: &[&str] = &[
    "press",
    "transition",
    "sliding",
    "free",
    "moving",
    "component",
    "port",
];
const KINDS: &[&str] = &[
    "pcb", "screw", "insert", "cable", "port", "battery", "display", "hinge", "magnet", "snap",
    "rail", "surface", "other",
];
const CONTACTS: &[&str] = &[
    "locates",
    "clamps",
    "slides",
    "seals",
    "passes-through",
    "supports",
];
const MEASURERS: &[&str] = &[
    "vendor-drawing",
    "the operator-calipers",
    "derived-from-image",
    "file-derived",
];
const ROUTES: &[&str] = &["parametric", "organic", "hybrid", "buy"];

pub struct ValidatedBrief {
    pub source: PathBuf,
    pub data: Value,
    pub gates: Vec<Value>,
    pub unresolved: Vec<String>,
}

fn boolean(value: &Value, path: &str) -> Result<bool, DocError> {
    value
        .as_bool()
        .ok_or_else(|| DocError::document(path, "Expected true or false"))
}

fn mapping<'a>(
    value: &'a Value,
    path: &str,
    min: usize,
    max: usize,
) -> Result<&'a serde_json::Map<String, Value>, DocError> {
    value
        .as_object()
        .filter(|map| (min..=max).contains(&map.len()))
        .ok_or_else(|| DocError::document(path, format!("Expected {min}..{max} named entries")))
}

fn dimension(ctx: &mut Context, value: &Value, path: &str) -> Result<(), DocError> {
    let map = object(
        value,
        path,
        &["value", "unit", "confidence", "derivation"],
        &["tolerance_mm", "readback"],
    )?;
    choice(&map["unit"], &format!("{path}.unit"), &["mm"])?;
    let confidence = choice(
        &map["confidence"],
        &format!("{path}.confidence"),
        &["measured", "derived", "assumed", "unknown"],
    )?;
    if confidence == "unknown" {
        if !map["value"].is_null() {
            return Err(DocError::document(
                format!("{path}.value"),
                "An unknown dimension carries null, not a guess",
            ));
        }
    } else {
        number(&map["value"], &format!("{path}.value"), -1e6, 1e6, false)?;
    }
    text(&map["derivation"], &format!("{path}.derivation"), 1, 500)?;
    if let Some(value) = map.get("tolerance_mm") {
        number(value, &format!("{path}.tolerance_mm"), 0.0, 1e3, false)?;
    }
    if let Some(readback) = map.get("readback") {
        object(
            readback,
            &format!("{path}.readback"),
            &["path", "sha256", "confirmed_utc"],
            &[],
        )?;
        crate::docs_cad::utc(
            &readback["confirmed_utc"],
            &format!("{path}.readback.confirmed_utc"),
        )?;
        ctx.artifact(
            &json!({"path": readback["path"], "sha256":readback["sha256"]}),
            &format!("{path}.readback"),
        )?;
    }
    if confidence == "derived" && !map.contains_key("tolerance_mm") {
        ctx.gate(
            "derived_carries_tolerance",
            false,
            format!("{path}: a derived dimension must carry tolerance_mm through the arithmetic"),
        );
    }
    Ok(())
}

fn walk_dimensions(value: &Value, path: &str, out: &mut Vec<(String, String)>) {
    if let Some(map) = value.as_object() {
        if map.contains_key("value")
            && map.contains_key("unit")
            && map.contains_key("confidence")
            && map.contains_key("derivation")
            && map["unit"] == "mm"
        {
            out.push((
                path.to_owned(),
                map["confidence"].as_str().unwrap_or("").to_owned(),
            ));
            return;
        }
        for (key, item) in map {
            walk_dimensions(item, &format!("{path}.{key}"), out);
        }
    } else if let Some(list) = value.as_array() {
        for (index, item) in list.iter().enumerate() {
            walk_dimensions(item, &format!("{path}[{index}]"), out);
        }
    }
}

fn electronics(ctx: &mut Context, value: &Value) -> Result<(), DocError> {
    let p = "$.electronics";
    let e = object(
        value,
        p,
        &["required"],
        &[
            "subsystems",
            "power",
            "board_estimate_mm",
            "mechanical",
            "connectors",
        ],
    )?;
    if !boolean(&e["required"], "$.electronics.required")? {
        if e.len() != 1 {
            return Err(DocError::document(
                p,
                "When electronics.required is false, carry no other field",
            ));
        }
        return Ok(());
    }
    if let Some(rows) = e.get("subsystems") {
        for (i, item) in sequence(rows, "$.electronics.subsystems", 0, 32)?
            .iter()
            .enumerate()
        {
            text(item, &format!("{p}.subsystems[{i}]"), 1, 200)?;
        }
    }
    if let Some(power) = e.get("power") {
        text(power, "$.electronics.power", 1, 300)?;
    }
    if let Some(estimate) = e.get("board_estimate_mm") {
        object(
            estimate,
            "$.electronics.board_estimate_mm",
            &["x_mm", "y_mm"],
            &[],
        )?;
        for axis in ["x_mm", "y_mm"] {
            dimension(
                ctx,
                &estimate[axis],
                &format!("{p}.board_estimate_mm.{axis}"),
            )?;
        }
    }
    let Some(mech) = e.get("mechanical").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let mp = "$.electronics.mechanical";
    object(
        mech,
        mp,
        &[],
        &[
            "outline_dxf_path",
            "board_width_mm",
            "board_height_mm",
            "mount_holes",
            "connector_placement",
            "max_height_mm",
            "enclosure_step_path",
            "notes",
        ],
    )?;
    for field in ["board_width_mm", "board_height_mm"] {
        if let Some(v) = mech.get(field) {
            number(v, &format!("{mp}.{field}"), 0.0, 1000.0, true)?;
        }
    }
    if let Some(v) = mech.get("max_height_mm") {
        number(v, &format!("{mp}.max_height_mm"), 0.0, 200.0, true)?;
    }
    for field in ["outline_dxf_path", "enclosure_step_path"] {
        if let Some(v) = mech.get(field) {
            text(v, &format!("{mp}.{field}"), 1, 300)?;
        }
    }
    if let Some(v) = mech.get("notes") {
        text(v, &format!("{mp}.notes"), 1, 500)?;
    }
    if let Some(rows) = mech.get("mount_holes") {
        for (i, row) in sequence(rows, &format!("{mp}.mount_holes"), 0, 20)?
            .iter()
            .enumerate()
        {
            let hp = format!("{mp}.mount_holes[{i}]");
            object(row, &hp, &["x_mm", "y_mm"], &["diameter_mm", "label"])?;
            for axis in ["x_mm", "y_mm"] {
                number(&row[axis], &format!("{hp}.{axis}"), -1000.0, 1000.0, false)?;
            }
            if let Some(v) = row.get("diameter_mm") {
                number(v, &format!("{hp}.diameter_mm"), 0.0, 50.0, true)?;
            }
            if let Some(v) = row.get("label") {
                text(v, &format!("{hp}.label"), 1, 64)?;
            }
        }
    }
    if let Some(rows) = mech.get("connector_placement") {
        for (i, row) in sequence(rows, &format!("{mp}.connector_placement"), 0, 50)?
            .iter()
            .enumerate()
        {
            let cp = format!("{mp}.connector_placement[{i}]");
            object(row, &cp, &["ref", "edge"], &["margin_mm"])?;
            text(&row["ref"], &format!("{cp}.ref"), 1, 32)?;
            choice(
                &row["edge"],
                &format!("{cp}.edge"),
                &["top", "bottom", "left", "right"],
            )?;
            if let Some(v) = row.get("margin_mm") {
                number(v, &format!("{cp}.margin_mm"), 0.0, 100.0, false)?;
            }
        }
    }
    Ok(())
}

pub fn validate(path: &Path, require_artifacts: bool) -> Result<ValidatedBrief, DocError> {
    let (source, data) = docs_input::read_one(path)?;
    if data["schema"] != "3dp/brief/1" {
        return Err(DocError::input(
            "$.schema",
            "Expected 3dp/brief/1",
            "unknown_schema",
        ));
    }
    let mut ctx = Context {
        base: source.parent().unwrap().to_path_buf(),
        require_artifacts,
        gates: Vec::new(),
        unresolved: Vec::new(),
    };
    object(
        &data,
        "$",
        &[
            "schema",
            "name",
            "intent",
            "references",
            "interfaces",
            "envelope",
            "tolerances",
            "material",
            "print",
            "route",
            "acceptance",
            "assumptions",
        ],
        &[
            "use",
            "requirements",
            "electronics",
            "open_questions",
            "budgets",
        ],
    )?;
    name(&data["name"], "$.name")?;
    text(&data["intent"], "$.intent", 1, 2000)?;
    let mut references = BTreeSet::new();
    for (i, row) in sequence(&data["references"], "$.references", 0, 8)?
        .iter()
        .enumerate()
    {
        let p = format!("$.references[{i}]");
        object(row, &p, &["name", "direction", "image", "kind"], &[])?;
        name(&row["name"], &format!("{p}.name"))?;
        if !references.insert(row["name"].as_str().unwrap().to_owned()) {
            return Err(DocError::document(
                format!("{p}.name"),
                "Duplicate reference name",
            ));
        }
        let kind = choice(
            &row["kind"],
            &format!("{p}.kind"),
            &[
                "photo",
                "sketch",
                "screenshot",
                "datasheet",
                "render",
                "file",
            ],
        )?;
        let direction = choice(
            &row["direction"],
            &format!("{p}.direction"),
            &["+X", "-X", "+Y", "-Y", "+Z", "-Z", "none"],
        )?;
        if direction == "none" && kind != "file" {
            return Err(DocError::document(
                format!("{p}.direction"),
                format!(
                    "Direction 'none' says the input is not a view, which only kind 'file' can be; a {kind} was taken or drawn from somewhere, so name the direction it was taken from"
                ),
            ));
        }
        ctx.artifact(&row["image"], &format!("{p}.image"))?;
    }
    let mut interfaces = BTreeMap::new();
    for (i, row) in sequence(&data["interfaces"], "$.interfaces", 0, 32)?
        .iter()
        .enumerate()
    {
        let p = format!("$.interfaces[{i}]");
        object(
            row,
            &p,
            &[
                "id",
                "mates_with",
                "kind",
                "contact",
                "dims",
                "fit_class",
                "who_measures",
                "fails_if",
            ],
            &["datum", "notes"],
        )?;
        name(&row["id"], &format!("{p}.id"))?;
        let id = row["id"].as_str().unwrap().to_owned();
        if interfaces.contains_key(&id) {
            return Err(DocError::document(
                format!("{p}.id"),
                "Duplicate interface id",
            ));
        }
        text(&row["mates_with"], &format!("{p}.mates_with"), 1, 200)?;
        let kind = choice(&row["kind"], &format!("{p}.kind"), KINDS)?;
        choice(&row["contact"], &format!("{p}.contact"), CONTACTS)?;
        if row["fit_class"].is_null() {
            if kind != "screw" && kind != "insert" {
                return Err(DocError::document(
                    format!("{p}.fit_class"),
                    "Only a screw or insert row may carry a null fit_class, because only those have a catalogue hole size instead of a clearance class",
                ));
            }
        } else {
            choice(&row["fit_class"], &format!("{p}.fit_class"), FIT)?;
        }
        choice(
            &row["who_measures"],
            &format!("{p}.who_measures"),
            MEASURERS,
        )?;
        text(&row["fails_if"], &format!("{p}.fails_if"), 1, 500)?;
        for (key, value) in mapping(&row["dims"], &format!("{p}.dims"), 1, 16)? {
            name(&json!(key), &format!("{p}.dims.{key}"))?;
            dimension(&mut ctx, value, &format!("{p}.dims.{key}"))?;
        }
        interfaces.insert(id, row);
    }
    object(
        &data["envelope"],
        "$.envelope",
        &["x_mm", "y_mm", "z_mm", "hard"],
        &[],
    )?;
    for axis in ["x_mm", "y_mm", "z_mm"] {
        dimension(
            &mut ctx,
            &data["envelope"][axis],
            &format!("$.envelope.{axis}"),
        )?;
    }
    boolean(&data["envelope"]["hard"], "$.envelope.hard")?;
    object(
        &data["tolerances"],
        "$.tolerances",
        &["default_class"],
        &["per_interface"],
    )?;
    choice(
        &data["tolerances"]["default_class"],
        "$.tolerances.default_class",
        FIT,
    )?;
    if let Some(per) = data["tolerances"].get("per_interface") {
        for (key, value) in mapping(per, "$.tolerances.per_interface", 0, 32)? {
            if !interfaces.contains_key(key) {
                return Err(DocError::document(
                    format!("$.tolerances.per_interface.{key}"),
                    "No interface has this id",
                ));
            }
            choice(value, &format!("$.tolerances.per_interface.{key}"), FIT)?;
        }
    }
    object(
        &data["material"],
        "$.material",
        &["family"],
        &[
            "colour",
            "finish",
            "temperature_c_max",
            "uv",
            "food_contact",
            "palette",
        ],
    )?;
    text(&data["material"]["family"], "$.material.family", 1, 64)?;
    object(
        &data["print"],
        "$.print",
        &["orientation", "supports", "min_wall_mm", "nozzle_mm"],
        &["seam", "first_layer_face", "construction", "max_bbox_mm"],
    )?;
    text(&data["print"]["orientation"], "$.print.orientation", 1, 200)?;
    choice(
        &data["print"]["supports"],
        "$.print.supports",
        &["none", "allowed", "tree"],
    )?;
    number(
        &data["print"]["min_wall_mm"],
        "$.print.min_wall_mm",
        0.0,
        100.0,
        true,
    )?;
    number(
        &data["print"]["nozzle_mm"],
        "$.print.nozzle_mm",
        0.0,
        5.0,
        true,
    )?;
    if let Some(v) = data["print"].get("construction") {
        choice(
            v,
            "$.print.construction",
            &["solid", "hollow", "openwork", "multipart"],
        )?;
    }
    object(
        &data["route"],
        "$.route",
        &["choice", "rationale"],
        &["fallback"],
    )?;
    choice(&data["route"]["choice"], "$.route.choice", ROUTES)?;
    text(&data["route"]["rationale"], "$.route.rationale", 1, 1000)?;
    if let Some(v) = data["route"].get("fallback").filter(|v| !v.is_null()) {
        choice(v, "$.route.fallback", ROUTES)?;
    }
    let mut accepted = BTreeSet::new();
    for (i, row) in sequence(&data["acceptance"], "$.acceptance", 0, 64)?
        .iter()
        .enumerate()
    {
        let p = format!("$.acceptance[{i}]");
        object(
            row,
            &p,
            &["id", "check", "instrument", "pass"],
            &["interface"],
        )?;
        name(&row["id"], &format!("{p}.id"))?;
        text(&row["check"], &format!("{p}.check"), 1, 500)?;
        text(&row["instrument"], &format!("{p}.instrument"), 1, 100)?;
        text(&row["pass"], &format!("{p}.pass"), 1, 200)?;
        if let Some(v) = row.get("interface") {
            let id = v.as_str().unwrap_or("");
            if !interfaces.contains_key(id) {
                return Err(DocError::document(
                    format!("{p}.interface"),
                    "No interface has this id",
                ));
            }
            accepted.insert(id.to_owned());
        }
    }
    let mut assumed = BTreeSet::new();
    for (i, row) in sequence(&data["assumptions"], "$.assumptions", 0, 64)?
        .iter()
        .enumerate()
    {
        let p = format!("$.assumptions[{i}]");
        object(row, &p, &["field", "value", "why", "how_to_kill"], &[])?;
        for (field, max) in [("field", 200), ("why", 500), ("how_to_kill", 500)] {
            text(&row[field], &format!("{p}.{field}"), 1, max)?;
        }
        assumed.insert(row["field"].as_str().unwrap().to_owned());
    }
    if let Some(rows) = data.get("open_questions") {
        for (i, q) in sequence(rows, "$.open_questions", 0, 32)?
            .iter()
            .enumerate()
        {
            text(q, &format!("$.open_questions[{i}]"), 1, 500)?;
        }
    }
    if let Some(rows) = data.get("requirements") {
        for (i, row) in sequence(rows, "$.requirements", 0, 64)?.iter().enumerate() {
            let p = format!("$.requirements[{i}]");
            object(row, &p, &["id", "text", "kind", "verify"], &[])?;
            name(&row["id"], &format!("{p}.id"))?;
            text(&row["text"], &format!("{p}.text"), 1, 500)?;
            choice(
                &row["kind"],
                &format!("{p}.kind"),
                &["functional", "dimensional", "aesthetic", "regulatory"],
            )?;
            text(&row["verify"], &format!("{p}.verify"), 1, 300)?;
        }
    }
    if let Some(u) = data.get("use") {
        object(
            u,
            "$.use",
            &["who", "where", "frequency", "consequence_of_failure"],
            &[],
        )?;
        for (key, value) in u.as_object().unwrap() {
            text(value, &format!("$.use.{key}"), 1, 300)?;
        }
    }
    if let Some(b) = data.get("budgets") {
        object(b, "$.budgets", &["max_iterations", "timeout_s"], &[])?;
        for (key, max) in [("max_iterations", 100), ("timeout_s", 3600)] {
            if !b[key].is_i64() && !b[key].is_u64() {
                return Err(DocError::document(
                    format!("$.budgets.{key}"),
                    "Expected a finite integer",
                ));
            }
            number(
                &b[key],
                &format!("$.budgets.{key}"),
                1.0,
                f64::from(max),
                false,
            )?;
        }
    }
    if let Some(e) = data.get("electronics").filter(|v| !v.is_null()) {
        electronics(&mut ctx, e)?;
    }

    ctx.gate(
        "references_present",
        !data["references"].as_array().unwrap().is_empty(),
        "A brief with no reference image must justify itself in intent".to_owned(),
    );
    let unresolved_dims: Vec<_> = interfaces
        .iter()
        .flat_map(|(id, row)| {
            row["dims"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(_, v)| v["confidence"] != "measured" && v["confidence"] != "derived")
                .map(move |(key, v)| {
                    format!(
                        "interfaces[{id}].dims.{key}={}",
                        v["confidence"].as_str().unwrap()
                    )
                })
        })
        .collect();
    ctx.gate(
        "mating_dimensions_resolved",
        unresolved_dims.is_empty(),
        format!(
            "Every dimension on an interface row must be measured or derived; unresolved: {}",
            if unresolved_dims.is_empty() {
                "none".to_owned()
            } else {
                unresolved_dims.join(", ")
            }
        ),
    );
    let sizes: Vec<_> = ["x_mm", "y_mm", "z_mm"]
        .iter()
        .map(|axis| data["envelope"][axis]["value"].as_f64())
        .collect();
    let split = data["print"]["construction"] == "multipart";
    let fits = sizes
        .iter()
        .zip([270.0, 270.0, 256.0])
        .all(|(v, limit)| v.is_some_and(|v| v <= limit));
    let size_repr = format!(
        "{{'x_mm': {}, 'y_mm': {}, 'z_mm': {}}}",
        python_number(&data["envelope"]["x_mm"]["value"]),
        python_number(&data["envelope"]["y_mm"]["value"]),
        python_number(&data["envelope"]["z_mm"]["value"])
    );
    ctx.gate("envelope_within_build_volume", fits || split, format!("Envelope {size_repr} against 270.0x270.0x256.0 mm; print.construction=multipart declares a split"));
    let missing: Vec<_> = interfaces
        .iter()
        .filter(|(id, row)| {
            ["pcb", "screw", "insert", "port"].contains(&row["kind"].as_str().unwrap())
                && !accepted.contains(*id)
        })
        .map(|(id, _)| id.clone())
        .collect();
    ctx.gate(
        "acceptance_covers_interfaces",
        missing.is_empty(),
        format!(
            "Each pcb/screw/insert/port interface needs an acceptance row naming it; missing: {}",
            if missing.is_empty() {
                "none".to_owned()
            } else {
                missing.join(", ")
            }
        ),
    );
    let mut dims = Vec::new();
    walk_dimensions(&data, "$", &mut dims);
    let unlisted: Vec<_> = dims
        .iter()
        .filter(|(path, c)| c == "assumed" && !assumed.contains(path))
        .map(|(path, _)| path.clone())
        .collect();
    ctx.gate("assumptions_listed", unlisted.is_empty(), format!("Every assumed dimension needs an assumptions[] row whose field is its exact path; unlisted: {}", if unlisted.is_empty() { "none".to_owned() } else { unlisted.join(", ") }));
    let unknowns: Vec<_> = dims
        .iter()
        .filter(|(_, c)| c == "unknown")
        .map(|(path, _)| path.clone())
        .collect();
    ctx.gate(
        "no_unknown_dimensions",
        unknowns.is_empty(),
        format!(
            "unknown blocks everything that touches it: {}",
            if unknowns.is_empty() {
                "none".to_owned()
            } else {
                unknowns.join(", ")
            }
        ),
    );
    let wall = data["print"]["min_wall_mm"].as_f64().unwrap();
    let nozzle = data["print"]["nozzle_mm"].as_f64().unwrap();
    ctx.gate(
        "min_wall_above_nozzle",
        wall >= 2.0 * nozzle,
        format!(
            "min_wall_mm {} against 2x nozzle {}",
            python_number(&data["print"]["min_wall_mm"]),
            python_float(2.0 * nozzle)
        ),
    );
    let measured: Vec<_> = interfaces
        .iter()
        .filter(|(_, row)| {
            ["vendor-drawing", "the operator-calipers", "file-derived"]
                .contains(&row["who_measures"].as_str().unwrap())
        })
        .map(|(id, _)| id.clone())
        .collect();
    ctx.gate(
        "route_matches_interfaces",
        measured.is_empty() || data["route"]["choice"] != "organic",
        format!(
            "A measured interface cannot be held by a generated mesh (image-to-brief 7 rule 1): {}",
            if measured.is_empty() {
                "none".to_owned()
            } else {
                measured.join(", ")
            }
        ),
    );
    let unread: Vec<_> = interfaces
        .iter()
        .flat_map(|(id, row)| {
            row["dims"]
                .as_object()
                .unwrap()
                .iter()
                .filter(|(_, v)| {
                    row["who_measures"] == "the operator-calipers"
                        && v["confidence"] == "measured"
                        && v.get("readback").is_none()
                })
                .map(move |(key, _)| format!("interfaces[{id}].dims.{key}"))
        })
        .collect();
    ctx.gate("readback_confirmed", unread.is_empty(), format!("Every caliper-measured dimension carries readback {{path, sha256, confirmed_utc}} pointing at the intake table the operator confirmed; derived dimensions on the same row are computed and need none; without one: {}", if unread.is_empty() { "none".to_owned() } else { unread.join(", ") }));
    let project = ctx
        .base
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| *s == "brief")
        .and_then(|_| ctx.base.parent())
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str());
    let project_repr = project.map_or("None".to_owned(), |s| format!("'{s}'"));
    ctx.gate(
        "name_matches_project_directory",
        project.is_none_or(|p| p == data["name"].as_str().unwrap()),
        format!(
            "brief.name {} against project directory {project_repr}",
            data["name"].as_str().unwrap()
        ),
    );
    Ok(ValidatedBrief {
        source,
        data,
        gates: ctx.gates,
        unresolved: ctx.unresolved,
    })
}

fn python_float(value: f64) -> String {
    let s = value.to_string();
    if s.contains('.') { s } else { format!("{s}.0") }
}
fn python_number(value: &Value) -> String {
    if value.is_null() {
        "None".to_owned()
    } else if let Some(v) = value.as_f64() {
        if value.is_i64() || value.is_u64() {
            v.to_string()
        } else {
            python_float(v)
        }
    } else {
        value.to_string()
    }
}
