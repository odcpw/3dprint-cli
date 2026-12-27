use super::*;
use crate::deposition::{BoundsMm, PointMm};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
};

pub const Q2_SNAPSHOT_SHA256: &str =
    "073815a50dbca11868ca269d6f1ea29e78558f3d799b45ec404ccd083f252598";
// Exact extracted capture, distinct from the parent snapshot identity above.
// The private capture is supplied locally rather than compiled into the CLI.
const Q2_CAPTURE_SHA256: &str = "2851d16c838a8addb33f03553e40d62c13f4acf942e3e38f4cb714b7c01e6aec";
// Order-independent identity of the parsed capture. This lets a saved plan
// validate its embedded machine data without reopening the private source.
const Q2_CAPTURE_VALUE_SHA256: &str =
    "ca6ac0c25f97609d2c5a5bc243debe3a4c2b5c0693cbdccde6677c5fe1d492a3";
pub const Q2_REFERENCE_SHA256: &str =
    "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699";
pub const Q2_REFERENCE_PROFILE_SHA256: &str =
    "6b42be8b29ed452f59a41333f03a2de704fbc7d86b61ecc4a119eed3865e30e5";

fn capture_unavailable(message: impl Into<String>) -> LoweringFailure {
    LoweringFailure {
        code: "environment_unavailable".into(),
        message: message.into(),
        exit_code: 3,
        hint: "Provide the exact private Q2 capture through THREEDP_Q2_CAPTURE or .local/q2-capture.json; a different machine needs its own reviewed adapter.".into(),
    }
}

fn load_capture_at(path: &Path, expected_sha256: &str) -> Result<Value, LoweringFailure> {
    // The embedded capture used to be fixed-size. Preserve a bounded read for
    // the external input and verify its bytes before trusting any machine data.
    const MAX_CAPTURE_BYTES: u64 = 1024 * 1024;
    let file = std::fs::File::open(path)
        .map_err(|e| capture_unavailable(format!("Private Q2 capture unavailable: {e}")))?;
    let mut bytes = Vec::new();
    file.take(MAX_CAPTURE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| capture_unavailable(format!("Cannot read private Q2 capture: {e}")))?;
    if bytes.len() as u64 > MAX_CAPTURE_BYTES {
        return Err(fail("budget_exceeded", "Private Q2 capture exceeds 1 MiB."));
    }
    if evidence::digest_bytes(&bytes) != expected_sha256 {
        return Err(fail(
            "stale_hash",
            "Private Q2 capture does not match the reviewed extraction.",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| fail("invalid_document", e.to_string()))
}

fn load_capture() -> Result<Value, LoweringFailure> {
    let path = match std::env::var_os("THREEDP_Q2_CAPTURE").filter(|v| !v.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => crate::repository::root()
            .map_err(|e| capture_unavailable(e.message))?
            .join(".local/q2-capture.json"),
    };
    if !path.is_absolute() {
        return Err(capture_unavailable(
            "THREEDP_Q2_CAPTURE must be an absolute path.",
        ));
    }
    load_capture_at(&path, Q2_CAPTURE_SHA256)
}

fn capture_matches(value: &Value, expected_sha256: &str) -> bool {
    crate::jobs::dependency_key(value) == expected_sha256
}

#[cfg(test)]
mod capture_file_tests {
    use super::*;

    #[test]
    fn external_capture_requires_exact_bounded_bytes() {
        let directory = std::env::temp_dir().join(format!("3dp-capture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("capture.json");
        let bytes = br#"{"config":{"example":{"value":"1"}}}"#;
        let digest = evidence::digest_bytes(bytes);
        let missing = load_capture_at(&path, &digest).unwrap_err();
        assert_eq!(missing.code, "environment_unavailable");
        assert_eq!(missing.exit_code, 3);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            load_capture_at(&path, &digest).unwrap()["config"]["example"]["value"],
            "1"
        );
        std::fs::write(&path, br#"{"config":{"example":{"value":"2"}}}"#).unwrap();
        assert_eq!(
            load_capture_at(&path, &digest).unwrap_err().code,
            "stale_hash"
        );
        std::fs::write(&path, vec![0u8; 1024 * 1024 + 1]).unwrap();
        assert_eq!(
            load_capture_at(&path, &digest).unwrap_err().code,
            "budget_exceeded"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn saved_capture_identity_checks_data_without_a_source_file() {
        let original = json!({"a": 1, "b": {"temperature": 200}});
        let expected = crate::jobs::dependency_key(&original);
        assert!(capture_matches(
            &json!({"b": {"temperature": 200}, "a": 1}),
            &expected
        ));
        assert!(!capture_matches(
            &json!({"a": 1, "b": {"temperature": 201}}),
            &expected
        ));
    }
}

/// Where a reference identity pin came from. The reviewed Q2 pin is the
/// default; a profile input is a caller-declared value that the adapter
/// checks against the same reviewed identity instead of a hard-coded literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferencePinOrigin {
    ReviewedDefault,
    ProfileInput,
}

/// The FS00 reference G-code identity as an input value. `Default` is the
/// reviewed Q2 pin (`Q2_REFERENCE_SHA256`); callers that carry the pin in a
/// profile or policy pass `ReferencePin::declared(sha)` instead of repeating
/// the literal at every call site.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencePin {
    pub sha256: String,
    pub origin: ReferencePinOrigin,
}
impl Default for ReferencePin {
    fn default() -> Self {
        Self {
            sha256: Q2_REFERENCE_SHA256.into(),
            origin: ReferencePinOrigin::ReviewedDefault,
        }
    }
}
impl ReferencePin {
    pub fn declared(sha256: &str) -> Self {
        Self {
            sha256: sha256.into(),
            origin: ReferencePinOrigin::ProfileInput,
        }
    }
}

/// A reproducible historical machine contract, not a live machine assertion.
/// No public editable limit fields: limits are derived from exact captured bytes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineProfile {
    pub schema: String,
    pub snapshot_sha256: String,
    pub capture: Value,
    pub reference_sha256: String,
    pub reference_profile_sha256: String,
    pub reference_gcode: String,
}
impl MachineProfile {
    pub fn from_snapshot(
        snapshot: &Path,
        snapshot_sha256: &str,
        reference: &Path,
        reference_sha256: &str,
        l: &Limits,
    ) -> Result<Self, LoweringFailure> {
        let bytes = read_bytes(snapshot, l.max_input_bytes)?;
        if evidence::digest_bytes(&bytes) != snapshot_sha256
            || snapshot_sha256 != Q2_SNAPSHOT_SHA256
        {
            return Err(fail(
                "stale_hash",
                "This adapter requires the exact recorded Sep26 Q2 snapshot; new configurations need a reviewed adapter.",
            ));
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|e| fail("invalid_document", e.to_string()))?;
        let capture = load_capture()?;
        if value["status"]["configfile"]["config"] != capture["config"]
            || value["status"]["save_variables"]["variables"] != capture["variables"]
            || value["endpoints"]["/printer/info"]["result"] != capture["printer_info"]
            || [
                "gcode_macro G29",
                "gcode_macro _KAMP_Settings",
                "box_extras",
            ]
            .iter()
            .any(|key| value["status"][*key] != capture["runtime_status"][*key])
        {
            return Err(fail(
                "machine_mismatch",
                "Retained capture extraction differs from the full source snapshot.",
            ));
        }
        Self::captured_q2(reference, reference_sha256, l)
    }
    /// Uses the exact retained extraction, with parent snapshot hash and path.
    /// This does not read or contact the printer. The literal SHA form is kept
    /// for existing callers; it is the same as a declared `ReferencePin`.
    pub fn captured_q2(
        reference: &Path,
        reference_sha256: &str,
        l: &Limits,
    ) -> Result<Self, LoweringFailure> {
        Self::captured_q2_pinned(reference, &ReferencePin::declared(reference_sha256), l)
    }
    /// The reference identity is an input with the reviewed Q2 pin as its
    /// default (`ReferencePin::default()`). A declared pin that differs from
    /// the reviewed identity is refused by `validate` as `machine_mismatch`:
    /// this adapter's line-numbered startup/ending/lift rules are bound to
    /// exactly one reference file, so a new reference needs a reviewed adapter.
    pub fn captured_q2_pinned(
        reference: &Path,
        pin: &ReferencePin,
        l: &Limits,
    ) -> Result<Self, LoweringFailure> {
        let bytes = read_bytes(reference, l.max_input_bytes)?;
        if evidence::digest_bytes(&bytes) != pin.sha256 {
            return Err(fail("stale_hash", "Reference G-code changed."));
        }
        let p = Self {
            schema: "3dp/q2-machine-adapter/1".into(),
            snapshot_sha256: Q2_SNAPSHOT_SHA256.into(),
            capture: load_capture()?,
            reference_sha256: pin.sha256.clone(),
            reference_profile_sha256: Q2_REFERENCE_PROFILE_SHA256.into(),
            reference_gcode: String::from_utf8(bytes)
                .map_err(|e| fail("invalid_document", e.to_string()))?,
        };
        p.validate(l)?;
        Ok(p)
    }
    pub fn validate(&self, l: &Limits) -> Result<(), LoweringFailure> {
        if self.schema != "3dp/q2-machine-adapter/1"
            || self.snapshot_sha256 != Q2_SNAPSHOT_SHA256
            || !capture_matches(&self.capture, Q2_CAPTURE_VALUE_SHA256)
            || self.reference_sha256 != Q2_REFERENCE_SHA256
            || evidence::digest_bytes(self.reference_gcode.as_bytes()) != self.reference_sha256
            || self.reference_profile_sha256 != Q2_REFERENCE_PROFILE_SHA256
        {
            return Err(fail(
                "machine_mismatch",
                "Machine contract or FS00 reference identity differs from the reviewed historical Q2 evidence.",
            ));
        }
        if self.reference_gcode.len() as u64 > l.max_input_bytes {
            return Err(fail("budget_exceeded", "Reference exceeds input budget."));
        }
        Ok(())
    }
    pub fn content_hash(&self) -> Result<String, LoweringFailure> {
        hash(self)
    }
    fn number(&self, section: &str, key: &str) -> f64 {
        self.capture["config"][section][key]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }
    pub fn motion_bounds(&self) -> BoundsMm {
        BoundsMm {
            min: PointMm([
                self.number("stepper_x", "position_min"),
                self.number("stepper_y", "position_min"),
                self.number("stepper_z", "position_min"),
            ]),
            max: PointMm([
                self.number("stepper_x", "position_max"),
                self.number("stepper_y", "position_max"),
                self.number("stepper_z", "position_max"),
            ]),
        }
    }
    pub fn max_feed_mm_s(&self) -> f64 {
        self.number("printer", "max_velocity")
    }
    pub fn max_z_feed_mm_s(&self) -> f64 {
        self.number("printer", "max_z_velocity")
    }
    pub fn max_acceleration_mm_s2(&self) -> f64 {
        self.number("printer", "max_accel")
    }
    pub fn filament_diameter_mm(&self) -> f64 {
        self.number("extruder", "filament_diameter")
    }
    pub fn filament_area_mm2(&self) -> f64 {
        std::f64::consts::PI * self.filament_diameter_mm().powi(2) / 4.
    }
    pub fn startup(&self) -> Vec<(usize, String)> {
        self.reference_gcode
            .lines()
            .enumerate()
            .skip_while(|(_, s)| s.trim() != "; EXECUTABLE_BLOCK_START")
            .take_while(|(_, s)| !s.starts_with("; MACHINE_START_GCODE_END"))
            .filter_map(|(i, s)| clean(s).map(|s| (i + 1, s)))
            .collect()
    }
    pub fn ending(&self) -> Vec<(usize, String)> {
        // EXECUTABLE_BLOCK_END is only a donor annotation. The retained QIDI
        // output places chamber-fan shutdown after it. Scan to EOF, retaining
        // every physical command and its original line; configuration/footer
        // metadata is semicolon-commented and is removed by clean, not by a
        // marker-based truncation that could hide executable bytes.
        self.reference_gcode
            .lines()
            .enumerate()
            .skip_while(|(_, s)| !s.starts_with("SET_PRINT_MAIN_STATUS MAIN_STATUS=print_end"))
            .filter_map(|(i, s)| clean(s).map(|s| (i + 1, s)))
            .collect()
    }
    /// Bounded lexical source inventory, NOT a Jinja interpreter or effect proof.
    /// Literal calls in every branch remain visible; template calls stay unresolved.
    pub fn macro_evidence(&self) -> Value {
        let mut findings = Vec::new();
        let mut names = std::collections::BTreeMap::new();
        if let Some(config) = self.capture["config"].as_object() {
            for (i, (section, value)) in config.iter().enumerate() {
                if i == INVENTORY_CONFIG_SECTIONS {
                    findings.push(inventory_finding(
                        "inventory_budget_exceeded",
                        "config",
                        1,
                        1,
                        "Configuration section inventory limit reached.",
                    ));
                    break;
                }
                if let Some(name) = section.strip_prefix("gcode_macro ") {
                    if name.len() > INVENTORY_NAME_BYTES {
                        findings.push(inventory_finding(
                            "inventory_budget_exceeded",
                            "config",
                            1,
                            1,
                            "Macro name exceeds the bounded inventory name length.",
                        ));
                        continue;
                    }
                    let upper = name.to_ascii_uppercase();
                    if names.insert(upper, (name, section, value)).is_some() {
                        findings.push(inventory_finding(
                            "ambiguous_macro_name",
                            section,
                            1,
                            1,
                            "Multiple captured macro names differ only in case.",
                        ));
                    }
                }
            }
        } else {
            findings.push(inventory_finding(
                "invalid_configuration",
                "config",
                1,
                1,
                "Captured configuration is not an object.",
            ));
        }
        let mut seen = BTreeSet::new();
        let mut todo = vec![
            "PRINT_START".to_string(),
            "PRINT_END".to_string(),
            "T0".to_string(),
            "UNLOAD_FILAMENT".to_string(),
        ];
        let mut bodies = serde_json::Map::new();
        let mut absent = BTreeSet::new();
        let mut template_calls = Vec::new();
        let mut remaining_bytes = INVENTORY_BYTES;
        let mut remaining_records = INVENTORY_RECORDS;
        while let Some(command) = todo.pop() {
            if seen.contains(&command) {
                continue;
            }
            if seen.len() == INVENTORY_MACROS {
                findings.push(inventory_finding(
                    "inventory_budget_exceeded",
                    "config",
                    1,
                    1,
                    "Transitive macro inventory limit reached; remaining calls were not scanned.",
                ));
                break;
            }
            seen.insert(command.clone());
            let Some(&(name, section, value)) = names.get(&command) else {
                absent.insert(command);
                continue;
            };
            let Some(body) = value["gcode"].as_str() else {
                absent.insert(command);
                findings.push(inventory_finding(
                    "missing_macro_body",
                    section,
                    1,
                    1,
                    "Captured macro has no textual gcode body.",
                ));
                continue;
            };
            if body.len() > remaining_bytes {
                findings.push(inventory_finding("inventory_budget_exceeded", section, 1, 1,
                    "Macro source exceeds the remaining inventory byte allowance; body was not scanned."));
                break;
            }
            remaining_bytes -= body.len();
            let mut inventory = inventory_body(body, section, &mut remaining_records);
            for call in &mut inventory.commands {
                if call.dynamic {
                    call.classification = "unresolved_template_call";
                    template_calls.push(json!(call));
                } else {
                    let token = call.command.to_ascii_uppercase();
                    if names.contains_key(&token) {
                        call.classification = "captured_macro";
                        // Each name can enter the pending queue at most once.
                        if !seen.contains(&token) && !todo.contains(&token) {
                            todo.push(token);
                        }
                    } else if primitive(&token) {
                        call.classification = "known_primitive";
                    } else {
                        call.classification = "missing_implementation";
                        absent.insert(token);
                    }
                }
            }
            findings.append(&mut inventory.findings);
            bodies.insert(
                name.to_string(),
                json!({"source_section":section,"gcode":body,
                "sha256":evidence::digest_bytes(body.as_bytes()),"commands":inventory.commands,
                "templates":inventory.templates}),
            );
            if remaining_records == 0 {
                if !todo.is_empty() {
                    findings.push(inventory_finding(
                        "inventory_budget_exceeded",
                        section,
                        1,
                        1,
                        "Lexical record allowance exhausted; queued macro bodies were not scanned.",
                    ));
                }
                break;
            }
        }
        json!({"source_class":"historical captured configuration; not live firmware qualification",
            "macros":bodies,"missing_implementations":absent,
            "unresolved_template_calls":template_calls,"inventory_findings":findings,
            "inventory_limits":{"source_bytes":INVENTORY_BYTES,"records":INVENTORY_RECORDS,
                "macros":INVENTORY_MACROS,"template_depth":INVENTORY_DEPTH,
                "config_sections":INVENTORY_CONFIG_SECTIONS,"macro_name_bytes":INVENTORY_NAME_BYTES},
            "homing_override":self.capture["config"]["homing_override"],
            "input_shaper":self.capture["config"]["input_shaper"],
            "software_version":self.capture["printer_info"]["software_version"],
            "scope":"Lexical inventory only. No Jinja evaluation or primitive, macro, binary-extension, homing or probe effect is semantically resolved by this inventory."})
    }
}

const INVENTORY_BYTES: usize = 1024 * 1024;
const INVENTORY_RECORDS: usize = 16_384;
const INVENTORY_MACROS: usize = 256;
const INVENTORY_CONFIG_SECTIONS: usize = 4096;
const INVENTORY_NAME_BYTES: usize = 256;
const INVENTORY_DEPTH: usize = 64;

#[derive(Serialize)]
struct InventoryCommand {
    source_section: String,
    line_start: usize,
    line_end: usize,
    text: String,
    command: String,
    dynamic: bool,
    template_arguments: bool,
    classification: &'static str,
    semantics_resolved: bool,
}
#[derive(Default)]
struct MacroInventory {
    commands: Vec<InventoryCommand>,
    templates: Vec<Value>,
    findings: Vec<Value>,
}
fn inventory_finding(code: &str, section: &str, first: usize, last: usize, message: &str) -> Value {
    json!({"code":code,"source_section":section,"line_start":first,"line_end":last,"message":message})
}
struct PendingCommand {
    start: usize,
    line: usize,
    head_end: Option<usize>,
    dynamic: bool,
    template_arguments: bool,
}
fn inventory_command(
    body: &str,
    section: &str,
    end: usize,
    pending: &mut Option<PendingCommand>,
    inventory: &mut MacroInventory,
) {
    if let Some(pending) = pending.take() {
        let text = body[pending.start..end].trim_end();
        inventory.commands.push(InventoryCommand {
            source_section: section.into(),
            line_start: pending.line,
            line_end: pending.line + text.bytes().filter(|b| *b == b'\n').count(),
            text: text.into(),
            command: body[pending.start..pending.head_end.unwrap_or(end)]
                .trim_end()
                .into(),
            dynamic: pending.dynamic,
            template_arguments: pending.template_arguments,
            classification: "unclassified",
            semantics_resolved: false,
        });
    }
}

// Klipper uses single-brace expressions and {% statements %}; also recognize
// Jinja's double-brace expressions and comments. Quotes/escapes and balanced
// (), [] and {} protect apparent closing delimiters inside expressions. This
// only locates source spans; it neither evaluates nor validates Jinja effects.
fn inventory_template_end(
    body: &str,
    start: usize,
) -> std::result::Result<(usize, &'static str), &'static str> {
    let bytes = body.as_bytes();
    let (open, close, kind): (usize, &[u8], _) = if bytes[start..].starts_with(b"{%") {
        (2, b"%}", "statement")
    } else if bytes[start..].starts_with(b"{#") {
        (2, b"#}", "comment")
    } else if bytes[start..].starts_with(b"{{") {
        (2, b"}}", "expression")
    } else {
        (1, b"}", "expression")
    };
    let mut i = start + open;
    let mut quote = None;
    let mut escaped = false;
    let mut stack = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if kind == "comment" {
            if bytes[i..].starts_with(close) {
                return Ok((i + close.len(), kind));
            }
        } else if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
        } else if stack.is_empty() && bytes[i..].starts_with(close) {
            return Ok((i + close.len(), kind));
        } else if matches!(b, b'\'' | b'"') {
            quote = Some(b);
        } else if matches!(b, b'(' | b'[' | b'{') {
            if stack.len() == INVENTORY_DEPTH {
                return Err("inventory_budget_exceeded");
            }
            stack.push(match b {
                b'(' => b')',
                b'[' => b']',
                _ => b'}',
            });
        } else if matches!(b, b')' | b']' | b'}') && stack.pop() != Some(b) {
            return Err("unsupported_template");
        }
        i += 1;
    }
    Err("unterminated_template")
}

fn inventory_body(body: &str, section: &str, remaining: &mut usize) -> MacroInventory {
    let mut result = MacroInventory::default();
    let bytes = body.as_bytes();
    let (mut i, mut line) = (0, 1);
    let mut pending: Option<PendingCommand> = None;
    let mut quote = None;
    let mut escaped = false;
    let mut blocks: Vec<(String, usize)> = Vec::new();
    while i < bytes.len() {
        if *remaining == 0 {
            result.findings.push(inventory_finding(
                "inventory_budget_exceeded",
                section,
                line,
                line,
                "Lexical record limit reached; remaining source was not scanned.",
            ));
            break;
        }
        let b = bytes[i];
        if b == b'{' {
            let start_line = line;
            let (end, kind) = match inventory_template_end(body, i) {
                Ok(span) => span,
                Err(code) => {
                    result.findings.push(inventory_finding(code, section, line,
                        line + bytes[i..].iter().filter(|&&b| b == b'\n').count(),
                        "Template cannot be lexically bounded; remaining body is not interpreted as commands."));
                    break;
                }
            };
            line += bytes[i..end].iter().filter(|&&b| b == b'\n').count();
            *remaining -= 1;
            result
                .templates
                .push(json!({"kind":kind,"source_section":section,
                "line_start":start_line,"line_end":line,"text":&body[i..end],"evaluated":false}));
            if kind == "expression" || (kind == "comment" && pending.is_some()) {
                if pending.is_none() {
                    if *remaining == 0 {
                        result.findings.push(inventory_finding(
                            "inventory_budget_exceeded",
                            section,
                            start_line,
                            line,
                            "No record allowance remains for the template command.",
                        ));
                        break;
                    }
                    *remaining -= 1;
                }
                let p = pending.get_or_insert_with(|| PendingCommand {
                    start: i,
                    line: start_line,
                    head_end: None,
                    dynamic: false,
                    template_arguments: false,
                });
                if p.head_end.is_none() {
                    p.dynamic = true;
                } else {
                    p.template_arguments = true;
                }
            } else {
                inventory_command(body, section, i, &mut pending, &mut result);
                if kind == "statement" {
                    let statement = body[i + 2..end - 2].trim().trim_matches(['-', '+']).trim();
                    let directive = statement.split_whitespace().next().unwrap_or("");
                    match directive {
                        "if" | "for" => {
                            if blocks.len() == INVENTORY_DEPTH {
                                result.findings.push(inventory_finding(
                                    "inventory_budget_exceeded",
                                    section,
                                    start_line,
                                    line,
                                    "Template control nesting limit reached.",
                                ));
                                break;
                            }
                            blocks.push((directive.into(), start_line));
                        }
                        "endif" | "endfor" => {
                            if blocks
                                .last()
                                .is_some_and(|(kind, _)| kind == &directive[3..])
                            {
                                blocks.pop();
                            } else {
                                result.findings.push(inventory_finding(
                                    "unsupported_template",
                                    section,
                                    start_line,
                                    line,
                                    "Unmatched template block terminator.",
                                ));
                            }
                        }
                        "elif" | "else" => {
                            if !blocks.last().is_some_and(|(kind, _)| {
                                kind == "if" || (directive == "else" && kind == "for")
                            }) {
                                result.findings.push(inventory_finding(
                                    "unsupported_template",
                                    section,
                                    start_line,
                                    line,
                                    "Template branch has no matching lexical block.",
                                ));
                            }
                        }
                        "set" if statement.contains('=') => {}
                        _ => result.findings.push(inventory_finding(
                            "unsupported_template",
                            section,
                            start_line,
                            line,
                            "Template directive is outside the bounded lexical control inventory.",
                        )),
                    }
                }
            }
            i = end;
            continue;
        }
        if b == b'\n' {
            inventory_command(body, section, i, &mut pending, &mut result);
            if quote.take().is_some() {
                result.findings.push(inventory_finding(
                    "unterminated_literal_quote",
                    section,
                    line,
                    line,
                    "Literal command quote was not closed on its source line.",
                ));
            }
            escaped = false;
            line += 1;
        } else if quote.is_none() && matches!(b, b'#' | b';') {
            inventory_command(body, section, i, &mut pending, &mut result);
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        } else {
            if let Some(q) = quote {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == q {
                    quote = None;
                }
            } else if matches!(b, b'\'' | b'"') {
                quote = Some(b);
            }
            if b.is_ascii_whitespace() {
                if let Some(p) = pending.as_mut() {
                    p.head_end.get_or_insert(i);
                }
            } else if pending.is_none() {
                *remaining -= 1;
                pending = Some(PendingCommand {
                    start: i,
                    line,
                    head_end: None,
                    dynamic: false,
                    template_arguments: false,
                });
            }
        }
        i += 1;
    }
    if i == bytes.len() {
        inventory_command(body, section, i, &mut pending, &mut result);
        if quote.is_some() {
            result.findings.push(inventory_finding(
                "unterminated_literal_quote",
                section,
                line,
                line,
                "Literal command quote was not closed at end of source.",
            ));
        }
    }
    for (_, start) in blocks {
        result.findings.push(inventory_finding(
            "unterminated_template",
            section,
            start,
            line,
            "Template control block has no matching terminator.",
        ));
    }
    result
}

pub(super) fn clean(line: &str) -> Option<String> {
    let c = line.split(';').next().unwrap_or("").trim();
    (!c.is_empty()).then(|| c.to_string())
}
fn primitive(s: &str) -> bool {
    matches!(
        s,
        "G0" | "G1"
            | "G2"
            | "G3"
            | "G4"
            | "G28"
            | "G90"
            | "G91"
            | "G92"
            | "M82"
            | "M83"
            | "M104"
            | "M140"
            | "M190"
            | "M220"
            | "M221"
            | "M400"
            | "M118"
            | "TEMPERATURE_WAIT"
            | "SET_HEATER_TEMPERATURE"
            | "SET_FAN_SPEED"
            | "SET_PIN"
            | "SET_GCODE_OFFSET"
            | "SET_VELOCITY_LIMIT"
            | "SET_TMC_CURRENT"
            | "SET_STEPPER_ENABLE"
            | "SET_KINEMATIC_POSITION"
            | "SET_FILAMENT_SENSOR"
            | "CLEAR_PAUSE"
            | "SET_IDLE_TIMEOUT"
            | "SAVE_VARIABLE"
            | "SET_GCODE_VARIABLE"
            | "BED_MESH_CLEAR"
            | "BED_MESH_PROFILE"
            | "Z_TILT_ADJUST"
    )
}
