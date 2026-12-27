//! Read-only discovery. Clap owns flags and command paths; workflows only group them.
use clap::{Command, CommandFactory};
use serde_json::{Map, Value, json};
use threedp_rs::{
    machine::{MachineContext, is_executable},
    repository,
};

const WORKFLOWS: &[(&str, &[&str])] = &[
    (
        "slicing",
        &[
            "triage",
            "slice",
            "assess",
            "print-intel",
            "path-view",
            "compare",
            "slice-select",
            "gate",
        ],
    ),
    (
        "engineered",
        &[
            "triage",
            "brief",
            "board",
            "reference",
            "cad",
            "assess",
            "slice",
        ],
    ),
    (
        "artwork",
        &[
            "guide", "import", "inspect", "status", "scene", "model", "repair", "review",
            "colours", "regions", "accept", "slice", "package",
        ],
    ),
    (
        "inspection",
        &[
            "triage",
            "guide",
            "assess",
            "print-intel",
            "path-view",
            "compare",
            "cost",
            "doc",
            "review",
        ],
    ),
    ("qa", &["qa", "capability", "doc", "capture", "assess"]),
    (
        "printer",
        &["operating-status", "triage", "gate", "doc", "capture"],
    ),
    ("setup", &["doctor", "skill", "robot-docs", "capabilities"]),
];

pub fn workflow_names() -> impl Iterator<Item = &'static str> {
    WORKFLOWS.iter().map(|&(name, _)| name)
}

pub fn commands(workflow: Option<&str>) -> Vec<Command> {
    let mut tree = super::Cli::command();
    tree.build();
    match workflow {
        None => tree.get_subcommands().cloned().collect(),
        Some(name) => WORKFLOWS
            .iter()
            .find(|(key, _)| *key == name)
            .into_iter()
            .flat_map(|(_, verbs)| verbs.iter())
            .filter_map(|verb| tree.find_subcommand(*verb).cloned())
            .collect(),
    }
}

/// Read the configured executable locations, without invoking tools or contacting hardware.
pub fn availability() -> Value {
    let Ok(root) = repository::root() else {
        return json!({"error":"Set THREEDP_ROOT to the checkout."});
    };
    let machine = MachineContext::from_process(&root);
    let profile = match machine.load(None) {
        Ok(_) => json!({"ok":true}),
        Err(error) => json!({"ok":false,"code":error.code,"hint":error.hint}),
    };
    let mut report = json!({
        "profile":profile, "engines":{}, "interpreters":{},
        "scope":"Configured executable paths only. No process, Python module, runtime or printer checks."
    });
    report["fmodeller"] = threedp_rs::modeller::prepare::availability();
    for (kind, names) in [
        (
            "engines",
            &[
                "prusa_slicer",
                "qidi_studio",
                "blender",
                "solidcraft",
                "freecad",
                "kicad_cli",
            ][..],
        ),
        ("interpreters", &["cad", "mesh", "pcb", "reference"][..]),
    ] {
        for name in names {
            let legacy = match *name {
                "prusa_slicer" => machine.environment.get("PRUSA_SLICER"),
                "qidi_studio" => machine.environment.get("QIDI_STUDIO"),
                _ => None,
            };
            let path = match legacy.filter(|value| !value.is_empty()) {
                Some(value) => machine.present(value),
                None => machine.resolve(kind, name, None, false).ok().flatten(),
            };
            report[kind][*name] = json!(path.as_deref().is_some_and(is_executable));
        }
    }
    report
}

pub fn examples(path: &str) -> &'static [&'static str] {
    match path {
        "triage" => &["triage --project PROJECT", "triage JOB"],
        "brief" | "brief init" => &["brief init --name case --intent enclosure"],
        "cad" | "cad record" => &[
            "cad record --project PROJECT --part base --from EXPORT_DIR --brief brief/brief.md --printability EXPORT_DIR/printability.json --toolchain-json @versions.json --validate-passed --dry-run",
        ],
        "model import" => &[
            "model import --source part.stl --stl-unit-mm 1 --document DOC",
            "model import --source statue.glb --height-mm 80 --document DOC",
        ],
        "model observe" => &[
            "model observe --document DOC --output VIEWS",
            "model observe --document DOC --request cameras.json --output CUSTOM_VIEWS",
        ],
        "model pick" => &["model pick --document DOC --request pick.json"],
        "model" | "model prepare" => &[
            "model prepare --document DOC --height-mm 80 --base-mm 2 --plan-only",
            "model prepare --document DOC --request prepare.json --output NEW_RUN",
        ],
        "slice" => &[
            "slice --project PROJECT --model PART.stl --label example --route prusa --config prusa/q2-0.4-pla.ini",
            "slice --project PROJECT --model PART.stl --label example --route qidi --process process-0.16-optimal.json --filaments filament-generic-pla.json",
            "slice JOB",
        ],
        "assess" => &[
            "assess slice ATTEMPT_DIR",
            "assess cad CAD_PART.json",
            "assess support FILE.gcode",
        ],
        "compare" => &["compare BEFORE_ATTEMPT_DIR AFTER_ATTEMPT_DIR"],
        "print-intel" => &["print-intel FILE.gcode"],
        "path-view" => &["path-view FILE.gcode --output NEW.html"],
        "doc" | "doc example" => &["doc example 3dp/measurement/1"],
        "doc validate" => &["doc validate RECORD.json --strict --require-artifacts"],
        "gate" | "gate render" => &["gate render FILE.gcode --rehearsal --out-dir EMPTY_DIR"],
        "gate machine-render" => &["gate machine-render REQUEST.json --out-dir NEW_DIR"],
        "qa" | "qa history" => &["qa history --project PROJECT"],
        "qa fit" => &["qa fit MEASUREMENT.json --physical-evidence"],
        "capability" | "capability assess" => &["capability assess PROFILE.json REQUIREMENTS.json"],
        "doctor" => &["doctor --quick --only machine --no-artifacts"],
        "capabilities" => &[
            "capabilities --compact",
            "capabilities --workflow slicing --available",
        ],
        "guide" => &["guide JOB"],
        "operating-status" => &["operating-status --project PROJECT"],
        _ => &[],
    }
}

pub fn describe(payload: &mut Map<String, Value>, commands: &[Command], workflow: Option<&str>) {
    let mut summaries = Map::new();
    let mut examples = Vec::new();
    for command in commands {
        summaries.insert(
            command.get_name().into(),
            json!(command.get_about().map(ToString::to_string)),
        );
        if workflow.is_some() {
            examples.extend_from_slice(self::examples(command.get_name()));
        }
    }
    payload.insert("summaries".into(), Value::Object(summaries));
    if let Some(name) = workflow {
        payload.insert("workflow".into(), json!(name));
        payload.insert("examples".into(), json!(examples));
    }
}

// A help suggestion must never run the mistyped action, upload or contact a printer.
pub fn recovery(bin: &str, argv: &[String]) -> Vec<super::RecoveryAction> {
    let tree = super::Cli::command();
    let mut node = &tree;
    let mut path = vec![bin.to_owned(), "help".to_owned()];
    let mut words = argv.iter().filter(|s| s.as_str() != "--json").peekable();
    if words.peek().is_some_and(|s| s.as_str() == "help") {
        words.next();
    }
    for word in words {
        let Some(next) = node.find_subcommand(word) else {
            break;
        };
        path.push(next.get_name().to_owned());
        node = next;
    }
    vec![super::RecoveryAction {
        argv: path,
        effect: "Inspect the accepted inputs without running the command.".into(),
    }]
}

pub fn slice_next(payload: &mut Map<String, Value>, bin: &str) {
    if let (Some(dir), Some(file)) = (
        payload.get("attempt_directory"),
        payload.get("gcode").and_then(|g| g.get("path")),
    ) {
        let actions = json!([
            {"argv":[bin,"assess","slice",dir],"effect":"Verify the saved attempt and check selection state."},
            {"argv":[bin,"print-intel",file],"effect":"Review actual deposition and support coverage."},
            {"argv":[bin,"help","path-view"],"effect":"Inspect preview options for the same G-code."}
        ]);
        payload.insert("next_actions".into(), actions);
    }
}
