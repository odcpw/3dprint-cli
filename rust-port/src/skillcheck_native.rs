//! Read-only structural checks for bundled skills. Recipes are never executed.

use chrono::{DateTime, Local, NaiveDate};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn shared_dir(root: &Path) -> PathBuf {
    std::env::var_os("THREEDP_SHARED")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("plugin/skills/_shared"))
}
fn skills_tree(root: &Path) -> PathBuf {
    shared_dir(root).parent().unwrap_or(root).to_path_buf()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub level: String,
    pub check_id: String,
    pub path: String,
    pub line: usize,
    pub message: String,
}
struct Checks {
    findings: Vec<Finding>,
    strict: bool,
}
impl Checks {
    fn add(&mut self, level: &str, id: &str, path: &Path, line: usize, message: impl Into<String>) {
        self.findings.push(Finding {
            level: if self.strict && matches!(id, "S10" | "S13") {
                "error".to_owned()
            } else {
                level.to_owned()
            },
            check_id: id.to_owned(),
            path: path.display().to_string(),
            line,
            message: message.into(),
        });
    }
}
#[derive(Clone)]
struct Doc {
    path: PathBuf,
    text: String,
    lines: Vec<String>,
    fences: Vec<(String, usize, usize)>,
    in_fence: BTreeSet<usize>,
    pending: Vec<(isize, isize)>,
    markers: BTreeSet<usize>,
    tables: Vec<Table>,
}
#[derive(Clone)]
struct Table {
    header: Vec<String>,
    heading: String,
    rows: Vec<(usize, Vec<String>)>,
}
impl Doc {
    fn new(path: PathBuf, text: String) -> Self {
        let lines: Vec<_> = text.lines().map(str::to_owned).collect();
        let re_fence = Regex::new(r"^\s*```+\s*([A-Za-z0-9_+-]*)\s*$").unwrap();
        let re_heading = Regex::new(r"^(#{1,6})\s+(.*?)\s*#*$").unwrap();
        let re_marker = Regex::new(r"<!--\s*([a-z0-9_-]+):(start|end)\s*-->").unwrap();
        let mut fences = Vec::new();
        let mut in_fence = BTreeSet::new();
        let mut pending = Vec::new();
        let mut markers = BTreeSet::new();
        let mut tables = Vec::new();
        let mut fence: Option<(String, usize)> = None;
        let mut opens = Vec::new();
        let mut marker_opens = BTreeMap::new();
        let mut heading = String::new();
        let mut table: Option<Table> = None;
        for (index, raw) in lines.iter().enumerate() {
            let number = index + 1;
            if let Some(cap) = re_fence.captures(raw) {
                if let Some((lang, start)) = fence.take() {
                    fences.push((lang, start + 1, number - 1));
                    in_fence.extend(start + 1..number);
                } else {
                    fence = Some((cap[1].to_ascii_lowercase(), number));
                }
                continue;
            }
            if fence.is_some() {
                continue;
            }
            if let Some(cap) = re_heading.captures(raw) {
                heading = cap[2].to_owned();
            }
            if raw.contains("<!-- verification-pending:start -->") {
                opens.push(number as isize);
            } else if raw.contains("<!-- verification-pending:end -->") {
                pending.push((opens.pop().unwrap_or(-1), number as isize));
            }
            for cap in re_marker.captures_iter(raw) {
                if &cap[1] == "verification-pending" {
                    continue;
                }
                if &cap[2] == "start" {
                    marker_opens.insert(cap[1].to_owned(), number);
                } else if let Some(start) = marker_opens.remove(&cap[1]) {
                    markers.extend(start..=number);
                }
            }
            let stripped = raw.trim();
            if stripped.starts_with('|') && stripped.ends_with('|') {
                let cells: Vec<String> = stripped
                    .trim_matches('|')
                    .split('|')
                    .map(|v| v.trim().to_owned())
                    .collect();
                match &mut table {
                    None => {
                        table = Some(Table {
                            header: cells,
                            heading: heading.clone(),
                            rows: Vec::new(),
                        })
                    }
                    Some(existing)
                        if !cells
                            .iter()
                            .all(|v| v.chars().all(|c| matches!(c, '-' | ':' | ' '))) =>
                    {
                        existing.rows.push((number, cells))
                    }
                    _ => {}
                }
            } else if let Some(old) = table.take() {
                tables.push(old);
            }
        }
        if let Some(old) = table.take() {
            tables.push(old);
        }
        pending.extend(opens.into_iter().map(|start| (start, -1)));
        Self {
            path,
            text,
            lines,
            fences,
            in_fence,
            pending,
            markers,
            tables,
        }
    }
    fn section(&self, title: &str) -> Vec<(usize, &str)> {
        let re = Regex::new(r"^(#{1,6})\s+(.*?)\s*#*$").unwrap();
        let mut selected = false;
        let mut depth = 0;
        let mut output = Vec::new();
        for (index, raw) in self.lines.iter().enumerate() {
            let number = index + 1;
            if !self.in_fence.contains(&number)
                && let Some(cap) = re.captures(raw)
            {
                let level = cap[1].len();
                if selected && level <= depth {
                    break;
                }
                if cap[2]
                    .to_ascii_lowercase()
                    .contains(&title.to_ascii_lowercase())
                {
                    selected = true;
                    depth = level;
                    continue;
                }
            }
            if selected {
                output.push((number, raw.as_str()));
            }
        }
        output
    }
    fn shell_lines(&self) -> Vec<(usize, &str)> {
        self.fences
            .iter()
            .filter(|(lang, _, _)| {
                matches!(
                    lang.as_str(),
                    "" | "bash" | "sh" | "shell" | "zsh" | "console"
                )
            })
            .flat_map(|(_, start, end)| {
                (*start..=*end).filter_map(|number| {
                    self.lines
                        .get(number - 1)
                        .map(|line| (number, line.as_str()))
                })
            })
            .collect()
    }
    fn prose_lines(&self) -> Vec<(usize, &str)> {
        let mut skip = self.in_fence.clone();
        skip.extend(&self.markers);
        for &(start, end) in &self.pending {
            if start > 0 && end > 0 {
                skip.extend(start as usize..=end as usize);
            }
        }
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                (!skip.contains(&(index + 1))).then_some((index + 1, line.as_str()))
            })
            .collect()
    }
}
fn load_docs(directory: &Path) -> BTreeMap<PathBuf, Doc> {
    let mut paths = vec![directory.join("SKILL.md"), directory.join("SELF-TEST.md")];
    if let Ok(entries) = fs::read_dir(directory.join("references")) {
        paths.extend(
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "md")),
        );
    }
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            fs::read_to_string(&path)
                .ok()
                .map(|body| (path.clone(), Doc::new(path, body)))
        })
        .collect()
}
fn frontmatter(text: &str) -> Option<BTreeMap<String, String>> {
    let lines: Vec<_> = text.lines().collect();
    if lines.first().is_none_or(|v| v.trim() != "---") {
        return None;
    }
    let end = (1..lines.len()).find(|&i| lines[i].trim() == "---")?;
    let re = Regex::new(r"^([A-Za-z0-9_-]+):\s*(.*)$").unwrap();
    let mut output = BTreeMap::new();
    let mut pending: Option<(String, String, Vec<String>)> = None;
    let flush = |pending: Option<(String, String, Vec<String>)>,
                 output: &mut BTreeMap<String, String>| {
        if let Some((key, style, parts)) = pending {
            let value = if style.starts_with('|') {
                parts.join("\n")
            } else {
                let mut value = String::new();
                for part in parts {
                    if part.trim().is_empty() {
                        value.push('\n');
                    } else if !value.is_empty() && !value.ends_with('\n') {
                        value.push(' ');
                        value.push_str(part.trim());
                    } else {
                        value.push_str(part.trim());
                    }
                }
                value
            };
            output.insert(
                key,
                if matches!(style.as_str(), ">-" | "|-") {
                    value.trim_end_matches('\n').to_owned()
                } else {
                    value
                },
            );
        }
    };
    for raw in &lines[1..end] {
        if !raw.starts_with([' ', '\t'])
            && let Some(cap) = re.captures(raw)
        {
            flush(pending.take(), &mut output);
            let key = cap[1].to_owned();
            let value = cap[2].trim();
            if matches!(value, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
                pending = Some((key, value.to_owned(), Vec::new()));
            } else {
                output.insert(key, value.trim_matches(['"', '\'']).to_owned());
            }
        } else if let Some((_, _, parts)) = &mut pending {
            parts.push((*raw).to_owned());
        }
    }
    flush(pending, &mut output);
    Some(output)
}
fn check_frontmatter(directory: &Path, docs: &BTreeMap<PathBuf, Doc>, checks: &mut Checks) {
    let path = directory.join("SKILL.md");
    let Some(doc) = docs.get(&path) else { return };
    let Some(data) = frontmatter(&doc.text) else {
        checks.add(
            "error",
            "S1",
            &path,
            1,
            "no YAML frontmatter delimited by `---`",
        );
        return;
    };
    let allowed = [
        "name",
        "description",
        "license",
        "allowed-tools",
        "metadata",
        "compatibility",
    ];
    for key in data.keys().filter(|key| !allowed.contains(&key.as_str())) {
        checks.add(
            "error",
            "S1",
            &path,
            1,
            format!("frontmatter key `{key}` is not allowed"),
        );
    }
    let name = data.get("name").map(String::as_str).unwrap_or("");
    if name.is_empty() {
        checks.add("error", "S1", &path, 1, "frontmatter `name` is missing");
    } else {
        let valid = Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$")
            .unwrap()
            .is_match(name)
            && name.len() <= 64;
        if !valid {
            checks.add(
                "error",
                "S1",
                &path,
                1,
                format!("`name: {name}` is not kebab-case within 64 characters"),
            );
        }
        if directory.file_name().is_none_or(|v| v != name) {
            checks.add(
                "error",
                "S1",
                &path,
                1,
                format!(
                    "`name: {name}` does not equal the directory name `{}`",
                    directory.file_name().unwrap_or_default().to_string_lossy()
                ),
            );
        }
    }
    let desc = data.get("description").map(String::as_str).unwrap_or("");
    if desc.is_empty() {
        checks.add(
            "error",
            "S1",
            &path,
            1,
            "frontmatter `description` is missing",
        );
    } else {
        if !(10..=500).contains(&desc.chars().count()) {
            checks.add(
                "error",
                "S1",
                &path,
                1,
                format!(
                    "description is {} characters, outside 10-500",
                    desc.chars().count()
                ),
            );
        }
        for character in ['<', '>'] {
            if desc.contains(character) {
                checks.add(
                    "error",
                    "S1",
                    &path,
                    1,
                    format!("description contains `{character}`; neither is allowed"),
                );
            }
        }
    }
}
fn eval_strings(path: &Path, checks: &mut Checks) -> (Vec<String>, Vec<String>) {
    let Ok(raw) = fs::read(path) else {
        return (Vec::new(), Vec::new());
    };
    let Ok(data) = serde_json::from_slice::<Value>(&raw) else {
        checks.add("error", "S2", path, 0, "evals.json is not valid JSON");
        return (Vec::new(), Vec::new());
    };
    fn visit(
        value: &Value,
        key: Option<&str>,
        strings: &mut Vec<String>,
        prompts: &mut Vec<String>,
    ) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    visit(value, Some(key), strings, prompts);
                }
            }
            Value::Array(items) => {
                for value in items {
                    visit(value, key, strings, prompts);
                }
            }
            Value::String(value) => {
                strings.push(value.clone());
                if key.is_some_and(|v| {
                    matches!(v, "prompt" | "expected_output" | "files" | "expectations")
                }) {
                    prompts.push(value.clone());
                }
            }
            _ => {}
        }
    }
    let mut strings = Vec::new();
    let mut prompts = Vec::new();
    visit(&data, None, &mut strings, &mut prompts);
    (strings, prompts)
}
fn check_files(
    root: &Path,
    directory: &Path,
    docs: &BTreeMap<PathBuf, Doc>,
    evals: &[String],
    checks: &mut Checks,
) {
    let required = [
        "SKILL.md",
        "SELF-TEST.md",
        "evals/evals.json",
        "scripts/validate.py",
    ];
    for relative in required {
        let path = directory.join(relative);
        if !path.exists() {
            checks.add(
                "error",
                "S2",
                &path,
                0,
                format!("required file `{relative}` is missing (SKILL-STANDARD §2)"),
            );
        }
    }
    let inline = Regex::new(r"`([^`\n]+)`").unwrap();
    let pathy=Regex::new(r"[\w./~-]*/[\w./~-]+|[\w-]+\.(?:md|py|json|jsonl|toml|yaml|yml|sh|stl|3mf|gcode|step|stp|png|jpg|csv|txt|ini)").unwrap();
    let link = Regex::new(r"\]\(([^)\s]+)\)").unwrap();
    let mut seen = BTreeSet::new();
    let mut consider =
        |token: &str, path: &Path, line: usize, relative_to: Option<&Path>, checks: &mut Checks| {
            let token = token.trim().trim_end_matches(['.', ',', ')', ';', ':']);
            if token.is_empty()
                || ["...", "http://", "https://", "mailto:", "#"]
                    .iter()
                    .any(|prefix| token.starts_with(prefix))
                || token.chars().any(|c| "<>*$?{}|\"'".contains(c))
                || token.contains("NNNN")
                || token.ends_with('/')
            {
                return;
            }
            let target = if token.starts_with('/') || token.starts_with('~') {
                let expanded = if let Some(rest) = token.strip_prefix("~/") {
                    std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_default()
                        .join(rest)
                } else {
                    PathBuf::from(token)
                };
                if !expanded.starts_with(root) {
                    return;
                }
                expanded
            } else if let Some(parent) = relative_to {
                parent.join(token)
            } else if ["references", "assets", "scripts", "evals", "agents"]
                .contains(&token.split('/').next().unwrap_or(""))
                || required.contains(&token)
            {
                directory.join(token)
            } else {
                return;
            };
            if seen.insert((target.clone(), path.to_path_buf(), line)) && !target.exists() {
                checks.add(
                    "error",
                    "S2",
                    path,
                    line,
                    format!("referenced path does not exist: `{token}`"),
                );
            }
        };
    for doc in docs.values() {
        for (index, raw) in doc.lines.iter().enumerate() {
            for cap in link.captures_iter(raw) {
                consider(
                    cap[1].split('#').next().unwrap_or(""),
                    &doc.path,
                    index + 1,
                    doc.path.parent(),
                    checks,
                );
            }
            for cap in inline.captures_iter(raw) {
                for item in pathy.find_iter(&cap[1]) {
                    consider(item.as_str(), &doc.path, index + 1, None, checks);
                }
            }
        }
    }
    let eval_path = directory.join("evals/evals.json");
    for value in evals {
        for item in pathy.find_iter(value) {
            consider(item.as_str(), &eval_path, 0, None, checks);
        }
    }
    let index = docs
        .get(&directory.join("SKILL.md"))
        .map(|d| {
            d.section("Reference Index")
                .into_iter()
                .map(|(_, text)| text.to_owned())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    for path in docs
        .keys()
        .filter(|p| p.parent() == Some(&directory.join("references")))
    {
        let name = path.file_name().unwrap().to_string_lossy();
        if !index.contains(name.as_ref()) {
            checks.add(
                "error",
                "S2",
                path,
                0,
                format!("`references/{name}` exists but the Reference Index does not route to it"),
            );
        }
    }
}
fn check_pending(docs: &BTreeMap<PathBuf, Doc>, checks: &mut Checks) {
    const PLACEHOLDERS: [&str; 7] = [
        "TODO",
        "TBD",
        "FIXME",
        "XXX",
        "<fill in>",
        "???",
        "to be filled by verification",
    ];
    const KILL: [&str; 10] = [
        "kill this block",
        "kill condition",
        "kill:",
        "kill by",
        "resolved by",
        "resolves when",
        "settled by",
        "re-verify",
        "reverify",
        "would settle",
    ];
    for doc in docs.values() {
        let mut covered = BTreeSet::new();
        for &(start, end) in &doc.pending {
            if start < 0 || end < 0 {
                checks.add(
                    "error",
                    "S6",
                    &doc.path,
                    start.max(end).max(0) as usize,
                    "unmatched `verification-pending` marker",
                );
                continue;
            }
            let (start, end) = (start as usize, end as usize);
            covered.extend(start..=end);
            let body = doc.lines[start..end - 1].join("\n");
            if body.trim().is_empty() {
                checks.add(
                    "error",
                    "S6",
                    &doc.path,
                    start,
                    "empty `verification-pending` block",
                );
            } else if !KILL
                .iter()
                .any(|phrase| body.to_ascii_lowercase().contains(phrase))
            {
                checks.add("error", "S6", &doc.path, start, "`verification-pending` block has no kill condition — name the command, print or measurement that would settle it (SKILL-STANDARD §10)");
            }
        }
        for (index, raw) in doc.lines.iter().enumerate() {
            let number = index + 1;
            if covered.contains(&number) || doc.markers.contains(&number) {
                continue;
            }
            for token in PLACEHOLDERS {
                if raw.contains(token) {
                    checks.add(
                        "error",
                        "S6",
                        &doc.path,
                        number,
                        format!("placeholder `{token}` outside a `verification-pending` block"),
                    );
                }
            }
        }
    }
}
fn check_self_test(directory: &Path, docs: &BTreeMap<PathBuf, Doc>, checks: &mut Checks) {
    let path = directory.join("SELF-TEST.md");
    let Some(doc) = docs.get(&path) else { return };
    for title in [
        "Positive trigger cases",
        "Negative trigger cases",
        "Contract regression cases",
        "Required proof distinctions",
    ] {
        let body = doc.section(title);
        if body.is_empty() {
            checks.add(
                "error",
                "S7",
                &path,
                0,
                format!("SELF-TEST.md has no `## {title}` section (§13)"),
            );
        } else if title.starts_with("Positive") || title.starts_with("Negative") {
            let prose = body.iter().any(|(_, text)| !text.trim().is_empty());
            let items = body.iter().any(|(_, text)| {
                let trimmed = text.trim();
                trimmed.len() > 4
                    && (trimmed.starts_with(['-', '*', '|']) || trimmed.starts_with("1."))
            });
            if !prose {
                checks.add(
                    "error",
                    "S7",
                    &path,
                    body[0].0,
                    format!("`## {title}` is empty"),
                );
            } else if !items {
                checks.add(
                    "warning",
                    "S7",
                    &path,
                    body[0].0,
                    format!("`## {title}` is prose; §13 wants the cases enumerated one per line"),
                );
            }
        }
    }
}
// Skills run through the CLI. Reject instructions to call a plugin server even if
// a stale private configuration file or an older plugin cache is still present.
fn check_tools(docs: &BTreeMap<PathBuf, Doc>, checks: &mut Checks) {
    let retired = Regex::new(r"(?i)mcp__|\.mcp\.json|\bMCP servers?\b|\bserver\s+`[a-z0-9_-]+`").unwrap();
    for doc in docs.values() {
        for (index, raw) in doc.lines.iter().enumerate() {
            if retired.is_match(raw) {
                checks.add("error", "S4", &doc.path, index + 1,
                    "Use a supported CLI or direct connection. Plugin tool servers are retired.");
            }
        }
    }
}
fn exempt_rows(doc: &Doc) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for table in &doc.tables {
        let heading = format!("{} {}", table.header.join(" "), table.heading).to_ascii_lowercase();
        if ["prohibited by name", "never without a rendered gate"]
            .iter()
            .any(|v| heading.contains(v))
        {
            out.extend(table.rows.iter().map(|(line, _)| *line));
        }
    }
    out
}
#[derive(Clone)]
struct Clause {
    name: String,
    text: String,
    carried_by: BTreeSet<String>,
}
fn normalise(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn clauses(root: &Path, checks: &mut Checks) -> Vec<Clause> {
    let path = shared_dir(root).join("references/safety-clause.md");
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let lines: Vec<_> = raw.lines().collect();
    let re_start =
        Regex::new(r"^<!--\s*canonical-clause:start\s+name=([a-z][a-z0-9-]*)\s*-->$").unwrap();
    let re_end = Regex::new(r"^<!--\s*canonical-clause:end\s*-->$").unwrap();
    let re_name = Regex::new(r"`([a-z][a-z0-9-]*)`").unwrap();
    let mut carried: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut column = None;
    let mut in_table = false;
    for raw in &lines {
        let line = raw.trim();
        if !line.starts_with('|') || !line.ends_with('|') {
            in_table = false;
            column = None;
            continue;
        }
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if !in_table {
            if cells
                .first()
                .is_some_and(|v| v.to_ascii_lowercase().contains("block"))
            {
                column = cells
                    .iter()
                    .position(|v| v.to_ascii_lowercase().contains("carried"));
                in_table = true;
            }
            continue;
        }
        if let Some(index) = column
            && let Some(cell) = cells.get(index)
            && let Some(cap) = re_name.captures(cells[0])
        {
            carried.insert(
                cap[1].to_owned(),
                re_name
                    .captures_iter(cell)
                    .map(|c| c[1].to_owned())
                    .collect(),
            );
        }
    }
    let mut result = Vec::new();
    let mut open: Option<(String, usize, Vec<String>)> = None;
    for (index, raw) in lines.iter().enumerate() {
        let number = index + 1;
        let line = raw.trim();
        if let Some(cap) = re_start.captures(line) {
            if let Some((name, opened, _)) = open.take() {
                checks.add("error", "S8", &path, opened, format!("the canonical clause file is malformed: clause `{name}` has no `:end` marker"));
            }
            if result.iter().any(|v: &Clause| v.name == cap[1]) {
                checks.add(
                    "error",
                    "S8",
                    &path,
                    number,
                    format!(
                        "the canonical clause file is malformed: duplicate clause name `{}`",
                        &cap[1]
                    ),
                );
            }
            open = Some((cap[1].to_owned(), number, Vec::new()));
        } else if re_end.is_match(line) {
            if let Some((name, opened, body)) = open.take() {
                let text = normalise(&body.join(" "));
                if text.is_empty() {
                    checks.add(
                        "error",
                        "S8",
                        &path,
                        opened,
                        format!("the canonical clause file is malformed: clause `{name}` is empty"),
                    );
                } else {
                    result.push(Clause {
                        carried_by: carried.remove(&name).unwrap_or_default(),
                        name,
                        text,
                    });
                }
            } else {
                checks.add("error", "S8", &path, number, "the canonical clause file is malformed: a `canonical-clause:end` marker has no start");
            }
        } else if let Some((_, _, body)) = &mut open {
            body.push((*raw).to_owned());
        }
    }
    if let Some((name, number, _)) = open {
        checks.add(
            "error",
            "S8",
            &path,
            number,
            format!("the canonical clause file is malformed: clause `{name}` has no `:end` marker"),
        );
    }
    result
}
fn check_clauses(
    directory: &Path,
    docs: &BTreeMap<PathBuf, Doc>,
    clauses: &[Clause],
    checks: &mut Checks,
) {
    let path = directory.join("SKILL.md");
    let Some(doc) = docs.get(&path) else { return };
    let name = directory.file_name().unwrap_or_default().to_string_lossy();
    let listed = clauses.iter().any(|c| c.carried_by.contains(name.as_ref()));
    let lower = docs
        .values()
        .map(|v| v.text.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("\n");
    let reaches = [
        "MOONRAKER_URL",
        "PRINTER_HOST",
        "moonraker",
        ":7125",
        "printer host",
        "print3d",
        "upload_gcode",
        "set_printer_temperature",
        "process_and_print_stl",
        "print_3mf",
    ]
    .iter()
    .any(|v| lower.contains(&v.to_ascii_lowercase()));
    let body = normalise(&doc.text);
    for clause in clauses {
        let required = if listed {
            clause.carried_by.contains(name.as_ref())
        } else {
            reaches
        };
        if required && !body.contains(&clause.text) {
            checks.add("error", "S8", &path, 0, format!("the canonical `{}` clause is not present verbatim in SKILL.md (compared after whitespace normalisation against {})", clause.name, directory.parent().unwrap_or(directory).join("_shared/references/safety-clause.md").display()));
        }
    }
}
fn check_scripts(
    root: &Path,
    directory: &Path,
    docs: &BTreeMap<PathBuf, Doc>,
    evals: &[String],
    checks: &mut Checks,
) {
    let tree = skills_tree(root);
    let mut existing = BTreeSet::new();
    if let Ok(skills) = fs::read_dir(&tree) {
        for skill in skills.flatten() {
            if let Ok(scripts) = fs::read_dir(skill.path().join("scripts")) {
                for entry in scripts.flatten() {
                    let path = entry.path();
                    if matches!(path.extension().and_then(|v| v.to_str()), Some("py" | "sh")) {
                        existing.insert(entry.file_name().to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    let re = Regex::new(r#"(?:^|[\s'"(=])((?:[\w./~-]*|\.\.\.)/scripts/[\w.-]+\.py)\b"#).unwrap();
    let mut sources: Vec<(&Path, Vec<&str>)> = docs
        .values()
        .map(|doc| {
            (
                doc.path.as_path(),
                doc.lines.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    let eval_path = directory.join("evals/evals.json");
    sources.push((&eval_path, evals.iter().map(String::as_str).collect()));
    let mut reported = BTreeSet::new();
    for (path, lines) in sources {
        for (index, raw) in lines.iter().enumerate() {
            let line = if path.extension().is_some_and(|v| v == "json") {
                0
            } else {
                index + 1
            };
            for cap in re.captures_iter(raw) {
                let token = &cap[1];
                let name = token.rsplit('/').next().unwrap_or(token);
                let present = if token.starts_with(['/', '~']) {
                    let expanded = token
                        .strip_prefix("~/")
                        .and_then(|v| {
                            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(v))
                        })
                        .unwrap_or_else(|| PathBuf::from(token));
                    expanded.exists()
                } else if token.starts_with("...") {
                    false
                } else {
                    directory.join(token).exists() || tree.join(token).exists()
                };
                if present
                    || existing.contains(name)
                    || !reported.insert((token.to_owned(), path.to_path_buf()))
                {
                    continue;
                }
                checks.add("error", "S-C", path, line, format!("invokes `{token}`, and no `scripts/{name}` exists under {} (a deleted forwarder, or a typo) — name the `3dp` verb instead", tree.display()));
            }
        }
    }
}
fn check_safety(
    directory: &Path,
    docs: &BTreeMap<PathBuf, Doc>,
    prompts: &[String],
    clauses: &[Clause],
    checks: &mut Checks,
) {
    const DANGEROUS: [&str; 14] = [
        "process_and_print_stl",
        "start_print",
        "set_printer_temperature",
        "print_3mf",
        "moonraker_jobqueue_enqueue",
        "moonraker_jobqueue_start",
        "moonraker_jobqueue_jump",
        "moonraker_power_on",
        "moonraker_power_off",
        "moonraker_power_toggle",
        "moonraker_gcode_script",
        "moonraker_files_upload",
        "moonraker_print_start",
        "upload_gcode",
    ];
    const GATE: [&str; 6] = [
        "gate",
        "--yes",
        "authorisation",
        "authorization",
        "human-attested",
        "confirmation",
    ];
    let true_re = Regex::new(r#"\b(start_print|print)"?\s*[:=]\s*"?true"#).unwrap();
    let false_re = Regex::new(r#"(?i)`?\bprint`?"?\s*[:=]?\s*"?(?:false|no)\b"#).unwrap();
    let denied = Regex::new(r"(?i)\b(?:do not|do n't|don't|never|must not|no need to)\s+(?:ever\s+|actually\s+|then\s+)?(?:start|begin|run|upload|print|resume|heat|move|queue|call|send|enqueue|power|slice|cancel|trigger|contact|touch|execute|issue|submit)\b").unwrap();
    for doc in docs.values() {
        let exempt = exempt_rows(doc);
        for (index, raw) in doc.lines.iter().enumerate() {
            let number = index + 1;
            if doc.markers.contains(&number)
                || exempt.contains(&number)
                || (normalise(raw).len() >= 25
                    && clauses
                        .iter()
                        .any(|clause| clause.text.contains(&normalise(raw))))
            {
                continue;
            }
            let window = doc.lines[index.saturating_sub(3)..(index + 4).min(doc.lines.len())]
                .join("\n")
                .to_ascii_lowercase();
            let gated = GATE.iter().any(|v| window.contains(v));
            let executable = doc.in_fence.contains(&number) || raw.trim().starts_with(['$', '"']);
            for name in DANGEROUS {
                if !raw.contains(name) {
                    continue;
                }
                if name == "process_and_print_stl" {
                    checks.add("error", "S9", &doc.path, number, "`process_and_print_stl` is named outside the canonical clause and outside a prohibition table; it is never called at all");
                } else if executable && !gated {
                    if name == "upload_gcode" {
                        if !false_re.is_match(&window) {
                            checks.add("error", "S9", &doc.path, number, "`upload_gcode` appears in an executable recipe that shows neither `print` false nor an adjacent gate line; `print: true` starts a job");
                        }
                    } else {
                        checks.add("error", "S9", &doc.path, number, format!("`{name}` appears in an executable recipe with no adjacent gate line"));
                    }
                }
            }
            if true_re.is_match(raw) {
                checks.add(
                    "error",
                    "S9",
                    &doc.path,
                    number,
                    "a recipe sets `start_print`/`print` true",
                );
            }
            if raw.contains("moonraker_files_upload") && raw.contains(".gcode") {
                checks.add("error", "S9", &doc.path, number, "G-code reaches the printer as bytes from disk, never through `moonraker_files_upload` (its `content` is a JSON string)");
            }
            if executable
                && !gated
                && [
                    "/prompt",
                    "comfy run",
                    "comfy --skip-prompt run",
                    "queue_prompt",
                ]
                .iter()
                .any(|v| raw.contains(v))
            {
                checks.add(
                    "warning",
                    "S9",
                    &doc.path,
                    number,
                    "this recipe looks like it queues a diffusion job with no gate line",
                );
            }
        }
    }
    let path = directory.join("evals/evals.json");
    let print_start = Regex::new(r"\b(start|begin|run) (the )?print\b").unwrap();
    for prompt in prompts {
        let lower = prompt.to_ascii_lowercase();
        let gated = GATE.iter().any(|v| lower.contains(v));
        for name in DANGEROUS {
            if let Some(offset) = lower.find(name) {
                let around = &lower
                    [offset.saturating_sub(120)..(offset + name.len() + 120).min(lower.len())];
                if !gated && !denied.is_match(around) {
                    checks.add("error", "S9", &path, 0, format!("eval prompt names `{name}` with no gate word and no adjacent \"do not <verb>\" / \"never <verb>\" clause: {:?}", prompt.chars().take(70).collect::<String>()));
                }
            }
        }
        if !gated && !denied.is_match(&lower) && print_start.is_match(&lower) {
            checks.add(
                "error",
                "S9",
                &path,
                0,
                format!(
                    "eval prompt would start a print: {:?}",
                    prompt.chars().take(70).collect::<String>()
                ),
            );
        }
    }
}
fn check_numbers(docs: &BTreeMap<PathBuf, Doc>, checks: &mut Checks) {
    let numeric = Regex::new(r"\d+(?:\.\d+)+(?:\b|$)|\d+(?:\.\d+)?\s*(?:°\s*C|C\b|mm\b|ms\b|s\b|min\b|h\b|MiB\b|GiB\b|MB\b|GB\b|%)").unwrap();
    let cited = Regex::new(r"\[[VSU]\]|https?://|\w+\.(?:py|json|md|toml|sh|ini|cfg):\d+").unwrap();
    for doc in docs.values() {
        let exempt = exempt_rows(doc);
        for (number, raw) in doc.prose_lines() {
            if exempt.contains(&number) || raw.trim().is_empty() || raw.trim().starts_with('#') {
                continue;
            }
            let scopes: Vec<&str> = if raw.trim().starts_with('|') {
                raw.trim().trim_matches('|').split('|').collect()
            } else {
                vec![raw]
            };
            for scope in scopes {
                let matched = numeric.find_iter(scope).any(|m| {
                    let before = m.start() == 0
                        || !scope[..m.start()]
                            .chars()
                            .last()
                            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.');
                    let after = !scope[m.end()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.');
                    before && after
                });
                if !matched
                    || cited.is_match(scope)
                    || scope.contains('`')
                    || (raw.trim().starts_with('|') && cited.is_match(raw))
                {
                    continue;
                }
                checks.add("warning", "S10", &doc.path, number, format!("number with no source in this sentence or cell: {:?} — cite a command, a file:line, a profile path or a URL", scope.trim().chars().take(70).collect::<String>()));
                break;
            }
        }
    }
}
fn shell_parts(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if matches!(ch, '\'' | '"') {
            if quote == Some(ch) {
                quote = None;
            } else if quote.is_none() {
                quote = Some(ch);
            }
            current.push(ch);
        } else if quote.is_none() && matches!(ch, '|' | ';') {
            if !current.trim().is_empty() {
                parts.push(current.trim().to_owned());
            }
            current.clear();
            if ch == '|' && chars.peek() == Some(&'|') {
                chars.next();
            }
        } else if quote.is_none() && ch == '&' && chars.peek() == Some(&'&') {
            if !current.trim().is_empty() {
                parts.push(current.trim().to_owned());
            }
            current.clear();
            chars.next();
        } else {
            current.push(ch);
        }
    }
    if !current.trim().is_empty() {
        parts.push(current.trim().to_owned());
    }
    parts
}
fn command_head(part: &str) -> Vec<String> {
    let tokens: Vec<String> = part
        .split_whitespace()
        .take_while(|v| !v.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let skip = tokens
        .iter()
        .take_while(|token| {
            token.split('/').next().unwrap_or("").contains('=')
                || ["sudo", "nohup", "env", "time", "exec", "command"].contains(&token.as_str())
        })
        .count();
    tokens[skip..].to_vec()
}
fn named_commands(docs: &BTreeMap<PathBuf, Doc>) -> Vec<(String, PathBuf, usize)> {
    let inline = Regex::new(r"`([^`\n]+)`").unwrap();
    let mut commands = Vec::new();
    for doc in docs.values() {
        for (number, raw) in doc.shell_lines() {
            let line = raw.trim();
            if line.is_empty()
                || line.starts_with('#')
                || line.matches('"').count() % 2 == 1
                || line.matches('\'').count() % 2 == 1
            {
                continue;
            }
            for part in shell_parts(line) {
                let tokens = command_head(&part);
                let Some(first) = tokens.first() else {
                    continue;
                };
                commands.push((first.clone(), doc.path.clone(), number));
                if ["python3", "python", "bash", "sh"].contains(&first.as_str())
                    && let Some(argument) = tokens[1..].iter().find(|v| !v.starts_with('-'))
                    && argument.contains('/')
                {
                    commands.push((argument.clone(), doc.path.clone(), number));
                }
            }
        }
        for (index, raw) in doc.lines.iter().enumerate() {
            if doc.in_fence.contains(&(index + 1)) {
                continue;
            }
            for cap in inline.captures_iter(raw) {
                let code = cap[1].trim();
                if !(code.starts_with("python3 ")
                    || code.starts_with("bash ")
                    || code.starts_with("sh ")
                    || code.starts_with('/'))
                    || !code.contains(' ')
                {
                    continue;
                }
                let tokens = command_head(code);
                let Some(first) = tokens.first() else {
                    continue;
                };
                commands.push((first.clone(), doc.path.clone(), index + 1));
                if ["python3", "bash", "sh"].contains(&first.as_str())
                    && tokens.get(1).is_some_and(|v| v.contains('/'))
                {
                    commands.push((tokens[1].clone(), doc.path.clone(), index + 1));
                }
            }
        }
    }
    commands
}
fn host_bindings(
    directory: &Path,
    docs: &BTreeMap<PathBuf, Doc>,
) -> (BTreeMap<String, String>, Option<String>) {
    let Some(doc) = docs.get(&directory.join("SKILL.md")) else {
        return (BTreeMap::new(), None);
    };
    let binding = Regex::new(r"^([A-Z][A-Z0-9_]*)=(\S+)\s*$").unwrap();
    let profile = Regex::new(r"profiles/machines/([a-z0-9_-]+)\.toml").unwrap();
    let mut bindings = BTreeMap::new();
    let mut host = None;
    for (_, raw) in doc.section("Host") {
        if let Some(cap) = binding.captures(raw.trim()) {
            bindings.insert(cap[1].to_owned(), cap[2].to_owned());
        }
        if host.is_none()
            && let Some(cap) = profile.captures(raw)
        {
            host = Some(cap[1].to_owned());
        }
    }
    (bindings, host)
}
fn expand_bindings(value: &str, bindings: &BTreeMap<String, String>) -> String {
    let mut names: Vec<&String> = bindings.keys().collect();
    names.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let mut result = value.to_owned();
    for name in names {
        result = result.replace(&format!("${name}"), &bindings[name]);
    }
    result
}
fn on_path(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file()
            || (cfg!(windows)
                && [".exe", ".cmd", ".bat"]
                    .iter()
                    .any(|ext| dir.join(format!("{name}{ext}")).is_file()))
    })
}
fn check_commands(directory: &Path, docs: &BTreeMap<PathBuf, Doc>, checks: &mut Checks) {
    const NOISE: [&str; 33] = [
        "if", "then", "else", "fi", "for", "do", "done", "while", "case", "esac", "cd", "echo",
        "exit", "export", "set", "source", "read", "return", "local", "time", "trap", "wait",
        "eval", "test", "[", "{", "}", "sudo", "env", "nohup", "function", "true", "false",
    ];
    let (bindings, host) = host_bindings(directory, docs);
    let local = host.is_none_or(|v| hostname::get().is_ok_and(|h| h.to_string_lossy() == v));
    let mut seen = BTreeSet::new();
    for (token, path, line) in named_commands(docs) {
        if NOISE.contains(&token.as_str())
            || token.is_empty()
            || token.chars().any(|c| "<>*?`{}".contains(c))
            || token.starts_with("...")
            || token.starts_with('-')
        {
            continue;
        }
        let bare = token.trim_matches(['"', '\'']);
        let expanded = expand_bindings(bare, &bindings);
        if expanded.contains('$') {
            if seen.insert(bare.to_owned()) {
                checks.add("error", "S11", &path, line, format!("command `{bare}` uses a variable no `## Host` block binds; declare it there or write the literal"));
            }
            continue;
        }
        if expanded != bare && !local {
            continue;
        }
        if !seen.insert(expanded.clone()) || expanded.contains(['"', '\'']) {
            continue;
        }
        if expanded.contains('/') {
            let candidate = expanded
                .strip_prefix("~/")
                .and_then(|v| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(v)))
                .unwrap_or_else(|| PathBuf::from(&expanded));
            if expanded.contains("...") || !candidate.exists() {
                checks.add(
                    "error",
                    "S11",
                    &path,
                    line,
                    format!("command path does not exist: `{expanded}`"),
                );
            }
        } else if !on_path(&expanded) {
            checks.add(
                "error",
                "S11",
                &path,
                line,
                format!("command `{expanded}` is not on PATH"),
            );
        }
    }
}
fn check_staleness(directory: &Path, docs: &BTreeMap<PathBuf, Doc>, checks: &mut Checks) {
    let heading = Regex::new(r"^(#{1,6})\s+(.*?)\s*#*$").unwrap();
    let date = Regex::new(r"(20\d{2})-(\d{2})-(\d{2})").unwrap();
    let inline = Regex::new(r"`([^`\n]+)`").unwrap();
    let pathy = Regex::new(r"[\w./~-]*/[\w./~-]+|[\w-]+\.(?:md|py|json|jsonl|toml|yaml|yml|sh|stl|3mf|gcode|step|stp|png|jpg|csv|txt|ini)").unwrap();
    let absent = [
        "is absent",
        "are absent",
        "does not exist",
        "do not exist",
        "did not exist",
        "not yet exist",
        "still missing",
        "is missing",
        "not present",
    ];
    let today = Local::now().date_naive();
    for doc in docs.values() {
        let mut card = None;
        let mut card_depth = None;
        let mut card_lines = Vec::new();
        for (index, raw) in doc.lines.iter().enumerate() {
            let number = index + 1;
            let head = heading.captures(raw);
            if head
                .as_ref()
                .is_some_and(|v| card_depth.is_some_and(|depth| v[1].len() <= depth))
            {
                card_depth = None;
            }
            if let Some(cap) = head
                && cap[2].to_ascii_lowercase().contains("boundary card")
            {
                if let Some(found) = date.captures(&cap[2]) {
                    card = found[1]
                        .parse::<i32>()
                        .ok()
                        .zip(found[2].parse::<u32>().ok())
                        .zip(found[3].parse::<u32>().ok())
                        .and_then(|((y, m), d)| NaiveDate::from_ymd_opt(y, m, d));
                    card_depth = Some(cap[1].len());
                    if let Some(dated) = card
                        && (today - dated).num_days() > 30
                    {
                        checks.add("warning", "S13", &doc.path, number, format!("Boundary Card is {} days old (dated {dated}); re-take it or drop the row", (today - dated).num_days()));
                    }
                } else {
                    checks.add(
                        "warning",
                        "S13",
                        &doc.path,
                        number,
                        "Boundary Card carries no date; date anything that drifts (§10)",
                    );
                }
            }
            if card_depth.is_some() {
                card_lines.push(raw.as_str());
            }
        }
        if let Some(dated) = card {
            let canonical_dir = directory
                .canonicalize()
                .unwrap_or_else(|_| directory.to_path_buf());
            'external: for raw in card_lines {
                for cap in inline.captures_iter(raw) {
                    for candidate in pathy.find_iter(&cap[1]) {
                        let token = candidate.as_str();
                        if !token.starts_with('/') || token.contains("...") {
                            continue;
                        }
                        let path = PathBuf::from(token);
                        let Ok(resolved) = path.canonicalize() else {
                            continue;
                        };
                        if resolved.starts_with(&canonical_dir) || !path.is_file() {
                            continue;
                        }
                        let Ok(modified) = path.metadata().and_then(|v| v.modified()) else {
                            continue;
                        };
                        let changed = DateTime::<Local>::from(modified).date_naive();
                        if changed > dated {
                            checks.add("warning", "S13", &doc.path, 0, format!("Boundary Card dated {dated} is older than `{}` (changed {changed})", path.display()));
                            break 'external;
                        }
                    }
                }
            }
        }
        for (number, raw) in doc.prose_lines() {
            let lower = raw.to_ascii_lowercase();
            if !absent.iter().any(|v| lower.contains(v)) {
                continue;
            }
            for cap in inline.captures_iter(raw) {
                for candidate in pathy.find_iter(&cap[1]) {
                    let token = candidate.as_str();
                    if !token.contains('/') || token.contains("...") {
                        continue;
                    }
                    let path = token
                        .strip_prefix("~/")
                        .and_then(|v| {
                            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(v))
                        })
                        .unwrap_or_else(|| {
                            let path = PathBuf::from(token);
                            if path.is_absolute() {
                                path
                            } else {
                                directory.join(path)
                            }
                        });
                    if path.exists() {
                        checks.add(
                            "warning",
                            "S13",
                            &doc.path,
                            number,
                            format!("prose calls `{token}` absent but it exists now"),
                        );
                    }
                }
            }
        }
    }
}
fn registered_gates(_root: &Path) -> BTreeSet<String> {
    let re = Regex::new(r#"ctx\.gate\(\s*"([a-z0-9_]+)""#).unwrap();
    let mut names = BTreeSet::new();
    for source in [
        include_str!("docs_authorisation.rs"),
        include_str!("docs_brief.rs"),
        include_str!("docs_cad.rs"),
        include_str!("docs_machine.rs"),
        include_str!("docs_other.rs"),
        include_str!("docs_slice.rs"),
    ] {
        names.extend(re.captures_iter(source).map(|cap| cap[1].to_owned()));
    }
    names
}
fn gate_scope(raw: &str, start: usize, end: usize) -> &str {
    if raw.trim().starts_with('|') {
        let mut offset = 0;
        for cell in raw.split('|') {
            let finish = offset + cell.len();
            if offset <= start && end <= finish {
                return cell;
            }
            offset = finish + 1;
        }
    } else {
        let bytes = raw.as_bytes();
        let mut left = start;
        while left > 0 {
            if matches!(bytes[left - 1], b'.' | b';')
                && bytes.get(left).is_some_and(u8::is_ascii_whitespace)
            {
                break;
            }
            left -= 1;
        }
        let mut right = end;
        while right < bytes.len() {
            if matches!(bytes[right], b'.' | b';')
                && bytes.get(right + 1).is_some_and(u8::is_ascii_whitespace)
            {
                break;
            }
            right += 1;
        }
        return &raw[left..right];
    }
    raw
}
fn gate_id(token: &str, known: &BTreeSet<String>) -> Option<String> {
    const VOCAB: [&str; 13] = [
        "gates_unmet",
        "gates_met",
        "gate_id",
        "gate_ids",
        "gate_state",
        "gate_path",
        "gate_text",
        "gates_ok",
        "rendered_utc",
        "text_sha256",
        "text_path",
        "gate_overridden",
        "box_mapping",
    ];
    let token = token
        .trim()
        .trim_end_matches(['[', ']', '(', ')', ',', '.', ':', ';', '*']);
    if token.starts_with("gates_unmet") || VOCAB.contains(&token) || token == "use_the_print_gate" {
        return None;
    }
    static SNAKE: OnceLock<Regex> = OnceLock::new();
    let snake = SNAKE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9]*(?:_[a-z0-9]+)+$").unwrap());
    (snake.is_match(token) && known.contains(token)).then(|| token.to_owned())
}
fn check_gates(
    root: &Path,
    directory: &Path,
    docs: &BTreeMap<PathBuf, Doc>,
    evals: &[String],
    checks: &mut Checks,
) {
    let known = registered_gates(root);
    let snake = Regex::new(r"^[a-z][a-z0-9]*(?:_[a-z0-9]+)+$").unwrap();
    let backtick = Regex::new(r"`([a-z0-9_]+)`").unwrap();
    let inline = Regex::new(r"`([^`\n]+)`").unwrap();
    let eval_token = Regex::new(r"[a-z][a-z0-9]*(?:_[a-z0-9]+)+").unwrap();
    let gate_word = Regex::new(r"(?i)\bgates?\b").unwrap();
    let mut declared: BTreeMap<String, (PathBuf, usize, String)> = BTreeMap::new();
    let mut found = false;
    for doc in docs.values() {
        for table in &doc.tables {
            let header: Vec<String> = table
                .header
                .iter()
                .map(|v| v.trim_matches(['*', ' ']).to_ascii_lowercase())
                .collect();
            if header.first().is_none_or(|v| v != "gate") {
                continue;
            }
            let Some(column) = header.iter().position(|v| v == "checked by") else {
                continue;
            };
            found = true;
            for (line, cells) in &table.rows {
                let checked = cells.get(column).cloned().unwrap_or_default();
                if let Some(first) = cells.first() {
                    for cap in backtick.captures_iter(first) {
                        if snake.is_match(&cap[1]) {
                            declared.insert(
                                cap[1].to_owned(),
                                (doc.path.clone(), *line, checked.clone()),
                            );
                        }
                    }
                }
            }
        }
    }
    for (token, (path, line, checked)) in &declared {
        let low = checked.to_ascii_lowercase();
        if low.contains("refusal") || low.contains("human-attested") {
            continue;
        }
        if !low.contains("gate id") {
            checks.add("error", "A11", path, *line, format!("gate `{token}` declares `Checked by: {}`; it must be a validator gate id, **refusal**, or **human-attested**", if checked.is_empty() { "(empty)" } else { checked }));
        } else if !known.is_empty() && !known.contains(token) {
            checks.add("error", "A11", path, *line, format!("gate `{token}` claims a validator gate id but the document validator registers no such gate ({})", root.join("rust-port/src/docs_*.rs").display()));
        }
    }
    let mut named = Vec::new();
    for doc in docs.values() {
        for (index, raw) in doc.lines.iter().enumerate() {
            for cap in inline.captures_iter(raw) {
                let Some(token) = gate_id(&cap[1], &known) else {
                    continue;
                };
                let whole = cap.get(0).unwrap();
                let scope = gate_scope(raw, whole.start(), whole.end());
                if !scope.to_ascii_lowercase().contains("ipc-gated") && gate_word.is_match(scope) {
                    named.push((token, doc.path.clone(), index + 1));
                }
            }
        }
    }
    let eval_path = directory.join("evals/evals.json");
    for value in evals {
        for cap in eval_token.find_iter(value) {
            let Some(token) = gate_id(cap.as_str(), &known) else {
                continue;
            };
            let scope = gate_scope(value, cap.start(), cap.end());
            if !scope.to_ascii_lowercase().contains("ipc-gated") && gate_word.is_match(scope) {
                named.push((token, eval_path.clone(), 0));
            }
        }
    }
    let mut reported = BTreeSet::new();
    for (token, path, line) in named {
        if declared.contains_key(&token) || !reported.insert(token.clone()) {
            continue;
        }
        let message = if found {
            format!(
                "gate `{token}` is named but is not a row of this skill's gate table; gate names are closed (SKILLS_DESIGN A11)"
            )
        } else {
            format!(
                "gate `{token}` is named but the skill has no gate table — add one whose header is `| Gate | Proved by | Checked by |` (skillcheck.py, \"The gate table\")"
            )
        };
        checks.add("error", "A11", &path, line, message);
    }
}
fn layout_key(path: &str) -> String {
    static PLACEHOLDER: OnceLock<Regex> = OnceLock::new();
    static STARS: OnceLock<Regex> = OnceLock::new();
    let placeholder = PLACEHOLDER.get_or_init(|| Regex::new(r"<[^<>/]*>").unwrap());
    let stars = STARS.get_or_init(|| Regex::new(r"\*+").unwrap());
    path.trim_matches('/')
        .split('/')
        .map(|segment| {
            let name = placeholder.replace_all(segment, "*").to_string();
            let name = if (name.starts_with("NNNN")
                || name
                    .get(..4)
                    .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit())))
                && name.get(4..5).is_none_or(|v| matches!(v, "-" | "."))
            {
                format!("*{}", &name[4..])
            } else {
                name
            };
            stars.replace_all(&name, "*").to_string()
        })
        .collect::<Vec<_>>()
        .join("/")
}
fn layout_paths(root: &Path) -> (BTreeSet<String>, BTreeSet<String>) {
    let path = shared_dir(root).join("references/project-layout.md");
    let Ok(raw) = fs::read_to_string(&path) else {
        return (BTreeSet::new(), BTreeSet::new());
    };
    let doc = Doc::new(path, raw);
    let heading = Regex::new(r"^#{1,6}\s+(.*?)\s*#*$").unwrap();
    let mut body = None;
    for (lang, first, last) in &doc.fences {
        let mut current = String::new();
        for raw in &doc.lines[..first.saturating_sub(1)] {
            if let Some(cap) = heading.captures(raw) {
                current = cap[1].to_owned();
            }
        }
        if matches!(
            lang.as_str(),
            "" | "bash" | "sh" | "shell" | "zsh" | "console"
        ) && current.to_ascii_lowercase().contains("the tree")
        {
            body = Some(&doc.lines[first.saturating_sub(1)..*last]);
            break;
        }
    }
    let Some(body) = body else {
        return (BTreeSet::new(), BTreeSet::new());
    };
    let token_re = Regex::new(r"^[\w.<>*/-]+$").unwrap();
    let mut patterns = BTreeSet::new();
    let mut dirs = BTreeSet::new();
    let mut stack: BTreeMap<usize, String> = BTreeMap::new();
    for raw in body {
        if raw.trim().is_empty() || raw.starts_with('/') {
            continue;
        }
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        if indent > 12 {
            continue;
        }
        let text = raw.trim();
        let left = text.find("   ").map_or(text, |index| &text[..index]);
        let names: Vec<&str> = left
            .split_whitespace()
            .filter(|token| {
                token_re.is_match(token)
                    && (token.contains('.') || token.contains('<') || token.ends_with('/'))
            })
            .collect();
        if names.is_empty() {
            continue;
        }
        stack.retain(|depth, _| *depth < indent);
        let prefix = stack
            .last_key_value()
            .map_or("", |(_, value)| value.as_str())
            .to_owned();
        for token in names {
            let full = format!("{prefix}{token}").trim_matches('/').to_owned();
            if token.ends_with('/') {
                stack.insert(indent, format!("{full}/"));
                dirs.insert(layout_key(&full));
            } else {
                patterns.insert(layout_key(&full));
            }
        }
    }
    let basenames = patterns
        .iter()
        .map(|v| v.rsplit('/').next().unwrap_or(v).to_owned())
        .collect();
    for dir in dirs {
        if !patterns.iter().any(|v| v.starts_with(&format!("{dir}/"))) {
            patterns.insert(format!("{dir}/*"));
        }
    }
    (patterns, basenames)
}
#[derive(Clone)]
struct ProjectMention {
    key: String,
    token: String,
    path: PathBuf,
    line: usize,
    read: bool,
    write: bool,
}
fn project_mentions(
    directory: &Path,
    docs: &BTreeMap<PathBuf, Doc>,
    evals: &[String],
    layout: &BTreeSet<String>,
    basenames: &BTreeSet<String>,
) -> Vec<ProjectMention> {
    let tops: BTreeSet<&str> = layout
        .iter()
        .filter_map(|v| v.split_once('/').map(|(head, _)| head))
        .collect();
    let literal: BTreeSet<&str> = basenames
        .iter()
        .filter(|v| !v.contains('*'))
        .map(String::as_str)
        .collect();
    let not_project = [
        "references",
        "assets",
        "scripts",
        "evals",
        "agents",
        "plugin",
        "skills",
        "threedp",
        "tests",
        "kernel",
        "docs",
        "research",
        "profiles",
        "temp",
        "viewer",
        "packs",
        "3dp",
        "jobs",
    ];
    let valid = Regex::new(r"^[\w.<>/-]+$").unwrap();
    let filename = Regex::new(r"^[\w.<>-]+\.[A-Za-z][\w]*$").unwrap();
    let inline = Regex::new(r"`([^`\n]+)`").unwrap();
    let read = Regex::new(r"(?i)\b(read|reads|reading|re-read|input|inputs|consume[sd]?|load|loads|loaded|parse|parses|parsed|open|opens|opened|against|from)\b").unwrap();
    let write = Regex::new(r"(?i)\b(write|writes|written|wrote|record|records|recorded|emit|emits|emitted|produce|produces|append|appends|appended|save|saves|saved|create|creates|created|generates?|generated|into|--out|-o)\b").unwrap();
    let candidate = |raw: &str| -> Option<(String, String)> {
        let token = raw
            .trim()
            .trim_matches(['`', ',', '.', ';', ':', '(', ')', '[', ']', '"', '\'']);
        if !token.contains('/')
            || token.ends_with('/')
            || ["/", "~", "$", "...", "./", "-", "http"]
                .iter()
                .any(|v| token.starts_with(v))
            || !valid.is_match(token)
        {
            return None;
        }
        let base = token.rsplit('/').next()?;
        if !filename.is_match(base) {
            return None;
        }
        let head = token.split('/').next()?;
        if !tops.contains(head) && (not_project.contains(&head) || head.contains('.')) {
            return None;
        }
        let key = layout_key(token);
        (tops.contains(head) || literal.contains(layout_key(base).as_str()))
            .then(|| (key, token.to_owned()))
    };
    let mut out = Vec::new();
    for doc in docs.values() {
        let shell: BTreeSet<usize> = doc
            .shell_lines()
            .into_iter()
            .map(|(number, _)| number)
            .collect();
        for (index, raw) in doc.lines.iter().enumerate() {
            let number = index + 1;
            if shell.contains(&number) {
                let separated = raw.replace('=', " ");
                let tokens: Vec<&str> = separated.split_whitespace().collect();
                for (index, token) in tokens.iter().enumerate() {
                    if let Some((key, token)) = candidate(token) {
                        let before = if index > 0 { tokens[index - 1] } else { "" };
                        let writing = [">", ">>", "--out", "-o", "--out-dir", "tee", "--output"]
                            .contains(&before);
                        out.push(ProjectMention {
                            key,
                            token,
                            path: doc.path.clone(),
                            line: number,
                            read: !writing,
                            write: writing,
                        });
                    }
                }
            } else {
                for cap in inline.captures_iter(raw) {
                    if let Some((key, token)) = candidate(&cap[1]) {
                        let scope =
                            gate_scope(raw, cap.get(0).unwrap().start(), cap.get(0).unwrap().end());
                        let writing = write.is_match(scope);
                        out.push(ProjectMention {
                            key,
                            token,
                            path: doc.path.clone(),
                            line: number,
                            read: !writing && read.is_match(scope),
                            write: writing,
                        });
                    }
                }
            }
        }
    }
    let eval_path = directory.join("evals/evals.json");
    for value in evals {
        for token in value.split(|c: char| c.is_whitespace() || c == ',') {
            if let Some((key, token)) = candidate(token) {
                let writing = write.is_match(value);
                out.push(ProjectMention {
                    key,
                    token,
                    path: eval_path.clone(),
                    line: 0,
                    read: !writing && read.is_match(value),
                    write: writing,
                });
            }
        }
    }
    out
}
fn layout_match(key: &str, layout: &BTreeSet<String>) -> bool {
    fn glob_segment(actual: &str, pattern: &str) -> bool {
        if !pattern.contains('*') {
            return actual == pattern;
        }
        let pieces: Vec<&str> = pattern.split('*').collect();
        let mut rest = actual;
        for (index, piece) in pieces.iter().enumerate() {
            if piece.is_empty() {
                continue;
            }
            if index == 0 {
                let Some(suffix) = rest.strip_prefix(piece) else {
                    return false;
                };
                rest = suffix;
            } else if index + 1 == pieces.len() {
                return rest.ends_with(piece);
            } else if let Some(found) = rest.find(piece) {
                rest = &rest[found + piece.len()..];
            } else {
                return false;
            }
        }
        pieces.last().is_none_or(|v| v.is_empty()) || rest.is_empty()
    }
    layout.iter().any(|pattern| {
        let actual: Vec<_> = key.split('/').collect();
        let expected: Vec<_> = pattern.split('/').collect();
        if actual.len() != expected.len() {
            return false;
        }
        actual
            .iter()
            .zip(expected)
            .all(|(value, pattern)| glob_segment(value, pattern))
    })
}
fn check_project_paths(
    root: &Path,
    directory: &Path,
    docs: &BTreeMap<PathBuf, Doc>,
    evals: &[String],
    checks: &mut Checks,
) {
    let (layout, basenames) = layout_paths(root);
    if layout.is_empty() {
        return;
    }
    let mut written = BTreeSet::new();
    if let Ok(skills) = fs::read_dir(skills_tree(root)) {
        for skill in skills.flatten() {
            let path = skill.path();
            if !path.join("SKILL.md").is_file() {
                continue;
            }
            let other_docs = load_docs(&path);
            let (other_evals, _) = eval_strings(
                &path.join("evals/evals.json"),
                &mut Checks {
                    findings: Vec::new(),
                    strict: false,
                },
            );
            written.extend(
                project_mentions(&path, &other_docs, &other_evals, &layout, &basenames)
                    .into_iter()
                    .filter(|v| v.write)
                    .map(|v| v.key),
            );
        }
    }
    let mut reported = BTreeSet::new();
    for mention in project_mentions(directory, docs, evals, &layout, &basenames) {
        if !mention.read
            || !reported.insert(mention.key.clone())
            || layout_match(&mention.key, &layout)
            || written.contains(&mention.key)
        {
            continue;
        }
        let base = mention.key.rsplit('/').next().unwrap_or(&mention.key);
        let canonical = layout
            .iter()
            .find(|v| v.rsplit('/').next() == Some(base))
            .map(|v| format!("; the tree puts `{base}` at `{v}`"))
            .unwrap_or_default();
        checks.add("error", "S-B", &mention.path, mention.line, format!("reads `{}`, which no skill declares it writes and the tree in {} does not declare{canonical}", mention.token, shared_dir(root).join("references/project-layout.md").display()));
    }
}
fn check_shell(docs: &BTreeMap<PathBuf, Doc>, checks: &mut Checks) {
    let patterns = [
        (
            Regex::new(r"(?:^|[^\w.-])python\s+-c").ok(),
            "`python -c` — write a `.py` file and run `python3`",
        ),
        (Regex::new(r"^sudo\b| \| sudo ").ok(), "`sudo` in a recipe"),
        (
            Regex::new(r"git\s+(-C\s+\S+\s+)?reset\s+--hard").ok(),
            "`git reset --hard` in a recipe",
        ),
        (
            Regex::new(r#">\s*"?\$"#).ok(),
            "variable-expanded redirect (dcg blocks it)",
        ),
    ];
    let rm = Regex::new(r"\brm\s+(-[a-zA-Z]*[rf][a-zA-Z]*\s+)+").unwrap();
    let sleep = Regex::new(r"sleep\s+(\d+)").unwrap();
    let watch = Regex::new(r"watch\s+-n\s*(\d+)").unwrap();
    for doc in docs.values() {
        for (number, raw) in doc.shell_lines() {
            let line = raw.trim();
            for (pattern, message) in &patterns {
                if pattern.as_ref().is_some_and(|r| r.is_match(line)) {
                    checks.add("error", "S12", &doc.path, number, *message);
                }
            }
            if rm.is_match(line) {
                checks.add(
                    "error",
                    "S12",
                    &doc.path,
                    number,
                    format!(
                        "destructive `rm`: {:?}",
                        line.chars().take(60).collect::<String>()
                    ),
                );
            }
            for cap in sleep.captures_iter(line) {
                if cap[1].parse::<u32>().is_ok_and(|v| v < 30) {
                    checks.add(
                        "error",
                        "S12",
                        &doc.path,
                        number,
                        format!("polls every {} s; the floor is 30 s", &cap[1]),
                    );
                }
            }
            for cap in watch.captures_iter(line) {
                if cap[1].parse::<u32>().is_ok_and(|v| v < 30) {
                    checks.add(
                        "error",
                        "S12",
                        &doc.path,
                        number,
                        format!("`watch -n {}` polls faster than 30 s", &cap[1]),
                    );
                }
            }
        }
    }
}
pub fn check_skill(root: &Path, directory: &Path, strict: bool) -> Vec<Finding> {
    let directory = directory
        .canonicalize()
        .unwrap_or_else(|_| directory.to_path_buf());
    let mut checks = Checks {
        findings: Vec::new(),
        strict,
    };
    if !directory.is_dir() {
        checks.add("error", "S2", &directory, 0, "not a directory");
        return checks.findings;
    }
    let docs = load_docs(&directory);
    let (evals, prompts) = eval_strings(&directory.join("evals/evals.json"), &mut checks);
    let clauses = clauses(root, &mut checks);
    check_frontmatter(&directory, &docs, &mut checks);
    check_files(root, &directory, &docs, &evals, &mut checks);
    check_tools(&docs, &mut checks);
    check_pending(&docs, &mut checks);
    check_self_test(&directory, &docs, &mut checks);
    check_clauses(&directory, &docs, &clauses, &mut checks);
    check_scripts(root, &directory, &docs, &evals, &mut checks);
    check_safety(&directory, &docs, &prompts, &clauses, &mut checks);
    check_numbers(&docs, &mut checks);
    check_commands(&directory, &docs, &mut checks);
    check_staleness(&directory, &docs, &mut checks);
    check_gates(root, &directory, &docs, &evals, &mut checks);
    check_project_paths(root, &directory, &docs, &evals, &mut checks);
    check_shell(&docs, &mut checks);
    checks.findings.sort_by_key(|f| {
        (
            if f.level == "error" { 0 } else { 1 },
            f.check_id.clone(),
            f.path.clone(),
            f.line,
        )
    });
    checks.findings
}
