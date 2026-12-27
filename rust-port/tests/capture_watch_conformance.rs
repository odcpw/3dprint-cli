use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use threedp_rs::capture::agent::{RecorderOptions, watch_with_stop};
use threedp_rs::capture::journal::{JournalLines, paths};
use threedp_rs::capture::store::{Store, read, resolve_ref, write};
use tungstenite::Message;

fn until(mut test: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !test() {
        assert!(Instant::now() < end, "fixture did not reach expected state");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn native_watch_captures_one_complete_print_without_mutating_printer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let root = std::env::temp_dir().join(format!("3dp-watch-{}", uuid::Uuid::new_v4()));
    let store = Store::new(&root).unwrap();
    let gcode = b"; actual downloaded bytes\nG1 X10 Y20\n".to_vec();
    let source = root.join("actual.gcode");
    fs::write(&source, &gcode).unwrap();
    let context = root.join("context.json");
    write(&context, &json!({"schema": "3dp/capture-context/1", "project": "useful-part", "specimens": [{"id": "part"}]})).unwrap();
    store.prepare(&source, &context, &[], None).unwrap();
    let state = Arc::new(Mutex::new(
        json!({"print_stats": {"state": "standby", "filename": "", "print_duration": 0,
        "total_duration": 0}, "extruder": {"temperature": 21.1234567},
        "virtual_sdcard": {"file_position": 0}}),
    ));
    let eventtime = Arc::new(Mutex::new(100.0));
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let (notify_tx, notify_rx) = mpsc::channel::<Value>();
    let receiver = Arc::new(Mutex::new(Some(notify_rx)));
    let connected = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let (state, eventtime, requests, receiver, connected, stop, gcode) = (
            Arc::clone(&state),
            Arc::clone(&eventtime),
            Arc::clone(&requests),
            Arc::clone(&receiver),
            Arc::clone(&connected),
            Arc::clone(&stop),
            gcode.clone(),
        );
        thread::spawn(move || {
            let mut handlers = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let Ok((mut socket, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let peeked = {
                    let mut buffer = [0_u8; 1024];
                    socket
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let n = socket.peek(&mut buffer).unwrap_or(0);
                    String::from_utf8_lossy(&buffer[..n]).to_string()
                };
                let state = Arc::clone(&state);
                let eventtime = Arc::clone(&eventtime);
                let requests = Arc::clone(&requests);
                let connected = Arc::clone(&connected);
                let stop = Arc::clone(&stop);
                let receiver = Arc::clone(&receiver);
                let gcode = gcode.clone();
                handlers.push(thread::spawn(move || {
                    if peeked.starts_with("GET /websocket") {
                        let mut socket = tungstenite::accept(socket).unwrap();
                        socket.get_mut().set_read_timeout(Some(Duration::from_millis(50))).unwrap();
                        let rx = receiver.lock().unwrap().take().unwrap();
                        while !stop.load(Ordering::Relaxed) {
                            while let Ok(message) = rx.try_recv() { socket.send(Message::Text(message.to_string().into())).unwrap(); }
                            match socket.read() {
                                Ok(Message::Text(text)) => {
                                    let body: Value = serde_json::from_str(&text).unwrap();
                                    let method = body["method"].as_str().unwrap().to_string();
                                    requests.lock().unwrap().push(method.clone());
                                    assert!(["printer.objects.subscribe", "printer.objects.query"].contains(&method.as_str()));
                                    socket.send(Message::Text(json!({"jsonrpc": "2.0", "id": body["id"],
                                        "result": {"status": state.lock().unwrap().clone(), "eventtime": *eventtime.lock().unwrap()}}).to_string().into())).unwrap();
                                    if method == "printer.objects.subscribe" { connected.store(true, Ordering::Relaxed); }
                                }
                                Err(tungstenite::Error::Io(err)) if matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                                Err(_) | Ok(Message::Close(_)) => break,
                                Ok(_) => {}
                            }
                        }
                    } else {
                        let mut bytes = Vec::new();
                        let mut block = [0_u8; 1024];
                        while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                            let n = socket.read(&mut block).unwrap_or(0);
                            if n == 0 { break; }
                            bytes.extend_from_slice(&block[..n]);
                        }
                        let request = String::from_utf8_lossy(&bytes);
                        let first = request.lines().next().unwrap_or("");
                        let method = first.split_whitespace().next().unwrap_or("");
                        let path = first.split_whitespace().nth(1).unwrap_or("");
                        requests.lock().unwrap().push(format!("{method} {path}"));
                        assert_eq!(method, "GET");
                        let (content_type, body) = if path.starts_with("/server/files/gcodes/") { ("application/octet-stream", gcode) }
                            else { let result = if path.starts_with("/printer/objects/list") { json!({"objects": ["print_stats", "extruder", "virtual_sdcard"]}) }
                                else if path.starts_with("/server/files/metadata") { json!({"modified": 1}) }
                                else if path.starts_with("/server/history/list") { json!({"jobs": [{"job_id": "1", "status": "in_progress", "filename": "actual.gcode"}]}) }
                                else if path.starts_with("/server/webcams/list") { json!({"webcams": []}) }
                                else { json!({}) };
                                ("application/json", json!({"result": result}).to_string().into_bytes()) };
                        let header = format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        socket.write_all(header.as_bytes()).unwrap();
                        socket.write_all(&body).unwrap();
                    }
                }));
            }
            for handler in handlers {
                let _ = handler.join();
            }
        })
    };
    let options = RecorderOptions {
        root: root.clone(),
        printer: format!("http://127.0.0.1:{port}"),
        camera_origin: None,
        cooldown_s: 0.0,
        camera_interval_s: 0.0,
        min_free_bytes: 0,
        reconnect_s: 0.1,
        anchor_s: 1.0,
        motion_trace: false,
        api_key: None,
    };
    let competing = options.clone();
    let watcher = {
        let stop = Arc::clone(&stop);
        thread::spawn(move || watch_with_stop(options, stop))
    };
    until(|| connected.load(Ordering::Relaxed));
    assert_eq!(
        watch_with_stop(competing, Arc::new(AtomicBool::new(true)))
            .unwrap_err()
            .code,
        "capture_locked"
    );
    let send = |delta: Value| {
        *eventtime.lock().unwrap() += 1.0;
        if let Some(fields) = delta.as_object() {
            let mut current = state.lock().unwrap();
            for (name, values) in fields {
                if let Some(values) = values.as_object() {
                    for (key, value) in values {
                        current[name][key] = value.clone();
                    }
                }
            }
        }
        notify_tx
            .send(json!({"jsonrpc": "2.0", "method": "notify_status_update",
            "params": [delta, *eventtime.lock().unwrap()]}))
            .unwrap();
    };
    send(
        json!({"print_stats": {"state": "printing", "filename": "actual.gcode", "print_duration": 0,
        "total_duration": 0}, "virtual_sdcard": {"file_position": 10}}),
    );
    until(|| {
        fs::read_dir(root.join("runs"))
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.path().join("run.json").is_file())
    });
    let run_path = fs::read_dir(root.join("runs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    until(|| read(&run_path.join("run.json")).unwrap()["gcode"].is_object());
    send(json!({"extruder": {"temperature": 200.00149}, "virtual_sdcard": {"file_position": 25}}));
    send(
        json!({"print_stats": {"state": "complete", "total_duration": 10},
        "virtual_sdcard": {"file_position": gcode.len()}}),
    );
    until(|| read(&run_path.join("run.json")).unwrap()["state"] == "captured");
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap().unwrap();
    server.join().unwrap();
    let run = read(&run_path.join("run.json")).unwrap();
    assert_eq!(
        fs::read(resolve_ref(&run["gcode"], &root).unwrap()).unwrap(),
        gcode
    );
    assert_eq!(run["quality"]["invalid_journal_lines"], json!([]));
    let mut events = Vec::new();
    for path in paths(&run_path.join("telemetry")).unwrap() {
        for line in JournalLines::open(&path).unwrap() {
            events.push(serde_json::from_slice::<Value>(&line.unwrap()).unwrap());
        }
    }
    assert_eq!(
        events
            .iter()
            .filter(|x| x["kind"] == "status_delta" && x["payload"]["extruder"].is_object())
            .count(),
        1
    );
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|x| x.starts_with("GET ")
                || ["printer.objects.subscribe", "printer.objects.query"].contains(&x.as_str()))
    );
    fs::remove_dir_all(root).unwrap();
}
