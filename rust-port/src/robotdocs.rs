//! Bundled machine caller handbook. The documents are data, so no Python runs to read them.

use serde_json::{Value, json};
use std::path::Path;

const ORDER: [&str; 7] = [
    "envelope",
    "exit-codes",
    "errors",
    "discovery",
    "workflows",
    "safety",
    "determinism",
];
const NAMES: [&str; 10] = [
    "guide",
    "determinism",
    "discovery",
    "doctor",
    "envelope",
    "errors",
    "exit-codes",
    "safety",
    "slice-plan",
    "workflows",
];

pub struct RobotDocsResult {
    pub payload: Value,
    pub code: i32,
    pub error: Option<(String, String, String, String)>,
    pub recovery: Vec<(Vec<String>, String)>,
}

fn replace(value: &mut Value, root: &Path, bin: &str) {
    match value {
        Value::String(text) => {
            *text = text
                .replace("${BIN}", bin)
                .replace("${ROOT}", &root.display().to_string())
        }
        Value::Array(items) => {
            for item in items {
                replace(item, root, bin)
            }
        }
        Value::Object(items) => {
            for item in items.values_mut() {
                replace(item, root, bin)
            }
        }
        _ => {}
    }
}

fn within_one(a: &str, b: &str) -> bool {
    let a: Vec<_> = a.chars().collect();
    let b: Vec<_> = b.chars().collect();
    if a == b {
        return true;
    }
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    if a.len() == b.len() {
        let diff: Vec<_> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
        return diff.len() == 1
            || (diff.len() == 2
                && diff[0] + 1 == diff[1]
                && a[diff[0]] == b[diff[1]]
                && a[diff[1]] == b[diff[0]]);
    }
    let (long, short) = if a.len() > b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    let mut i = 0;
    let mut j = 0;
    let mut skipped = false;
    while i < long.len() {
        if j < short.len() && long[i] == short[j] {
            i += 1;
            j += 1;
        } else if skipped {
            return false;
        } else {
            i += 1;
            skipped = true;
        }
    }
    true
}

fn suggest(given: &str) -> Option<&'static str> {
    let near: Vec<_> = NAMES
        .iter()
        .copied()
        .filter(|name| within_one(given, name))
        .collect();
    if near.len() == 1 {
        return Some(near[0]);
    }
    let case: Vec<_> = near
        .into_iter()
        .filter(|name| name.eq_ignore_ascii_case(given))
        .collect();
    (case.len() == 1).then_some(case.first().copied()).flatten()
}

pub fn run(topic: Option<&str>, root: &Path, bin: &str) -> RobotDocsResult {
    let topic = topic.unwrap_or("guide");
    let mut docs: Value = serde_json::from_str(include_str!("../spec/robot-docs.json"))
        .expect("bundled robot docs JSON");
    replace(&mut docs, root, bin);
    if topic == "guide" {
        let mut topics = serde_json::Map::new();
        for name in ORDER {
            topics.insert(name.to_owned(), docs[name].clone());
        }
        return RobotDocsResult {
            payload: json!({
                "topic":"guide","topics":NAMES,
                "guide":{"title":"3dp for machine callers",
                    "read_this_first":[
                        "Every command prints one 3dp/1 JSON object on stdout and nothing else.",
                        "Branch on the exit code, then on error.code.",
                        "Start with `3dp` (triage), `3dp capabilities --compact`, `3dp help VERB [ACTION]`.",
                        "Nothing here can start a print."],
                    "topics":topics}
            }),
            code: 0,
            error: None,
            recovery: Vec::new(),
        };
    }
    if let Some(document) = docs.get(topic) {
        return RobotDocsResult {
            payload: json!({"topic":topic,"topics":NAMES,"document":document}),
            code: 0,
            error: None,
            recovery: Vec::new(),
        };
    }
    let near = suggest(topic);
    let mut payload = json!({"topics":NAMES});
    let mut recovery = vec![(
        vec![bin.to_owned(), "robot-docs".into(), "guide".into()],
        "The whole handbook in one call.".to_owned(),
    )];
    if let Some(near) = near {
        payload["did_you_mean"] =
            json!({"kind":"topic","given":topic,"suggestion":near,"argv":[bin,"robot-docs",near]});
        recovery.push((
            vec![bin.to_owned(), "robot-docs".into(), near.to_owned()],
            format!("Read {near}, the topic one edit away from what was typed."),
        ));
    }
    let hint = near.map_or_else(
        || format!("No topic named '{topic}'. Topics: {}.", NAMES.join(", ")),
        |near| format!("No topic named '{topic}'. Did you mean '{near}'?"),
    );
    RobotDocsResult {
        payload,
        code: 2,
        error: Some((
            "unknown_topic".into(),
            format!("'{topic}' is not a robot-docs topic."),
            topic.to_owned(),
            hint,
        )),
        recovery,
    }
}
