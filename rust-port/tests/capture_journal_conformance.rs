use std::fs;

use serde_json::json;
use threedp_rs::capture::journal::{Journal, JournalLines, paths, raw_bytes};

#[test]
fn compressed_members_preserve_each_event_once_and_restart_appends_new_file() {
    let temp = std::env::temp_dir().join(format!("3dp-capture-journal-{}", uuid::Uuid::new_v4()));
    let directory = temp.join("events");
    let rows = [
        json!({"temperature": 200.00149, "clock": 1790341765072784371_u64,
        "name": "größte", "unchanged": "sensor".repeat(200_000)}),
        json!({"state": "paused"}),
    ];
    let mut first = Journal::with_limit(&directory, 200).unwrap();
    first.append(&rows[0]).unwrap();
    first.sync().unwrap();
    let first_path = first.created_paths()[0].clone();
    assert_eq!(
        raw_bytes(&first_path).unwrap(),
        format!("{}\n", rows[0]).as_bytes()
    );
    first.append(&rows[1]).unwrap();
    first.close().unwrap();
    let old = paths(&directory).unwrap();
    let mut restarted = Journal::new(&directory).unwrap();
    restarted.append(&json!({"event": 3})).unwrap();
    restarted.close().unwrap();
    let mut decoded = Vec::new();
    for path in paths(&directory).unwrap() {
        for line in JournalLines::open(&path).unwrap() {
            decoded.push(serde_json::from_slice::<serde_json::Value>(&line.unwrap()).unwrap());
        }
    }
    assert_eq!(
        decoded
            .iter()
            .filter(|r| r.get("state") == Some(&json!("paused")))
            .count(),
        1
    );
    assert_eq!(
        decoded
            .iter()
            .filter(|r| r.get("event") == Some(&json!(3)))
            .count(),
        1
    );
    assert!(old.iter().all(|path| path.exists()));
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn torn_tail_errors_after_complete_prefix_and_plain_journals_still_read() {
    let temp = std::env::temp_dir().join(format!("3dp-capture-torn-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp).unwrap();
    let path = temp.join("events.jsonl.gz");
    let mut journal = Journal::new(&temp).unwrap();
    journal.append(&json!({"complete": true})).unwrap();
    journal.sync().unwrap();
    journal.append(&json!({"last": 2})).unwrap();
    journal.sync().unwrap();
    journal.close().unwrap();
    let original = journal.created_paths()[0].clone();
    let mut bytes = fs::read(original).unwrap();
    bytes.truncate(bytes.len() - 6);
    fs::write(&path, bytes).unwrap();
    let mut lines = JournalLines::open(&path).unwrap();
    assert_eq!(lines.next().unwrap().unwrap(), b"{\"complete\":true}\n");
    assert!(lines.any(|result| result.is_err()));
    let plain = temp.join("legacy.jsonl");
    fs::write(&plain, b"{\"temperature\":200.00149}\n").unwrap();
    assert_eq!(raw_bytes(&plain).unwrap(), fs::read(&plain).unwrap());
    fs::remove_dir_all(temp).unwrap();
}
