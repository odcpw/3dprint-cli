use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

use serde_json::json;
use threedp_rs::capture::agent::{MoonrakerClient, RecorderOptions};
use threedp_rs::capture::store::{Store, read, resolve_ref};

#[test]
fn moonraker_client_only_reads_and_preserves_exact_gcode_and_camera() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let server_stop = Arc::clone(&stop);
    let server_calls = Arc::clone(&calls);
    let gcode = b"; original machine bytes\nG1 X10 Y20\n".to_vec();
    let frame = b"\xff\xd8original-image-bytes\xff\xd9".to_vec();
    let expected_gcode = gcode.clone();
    let expected_frame = frame.clone();
    let server = thread::spawn(move || {
        while !server_stop.load(Ordering::Relaxed) {
            let Ok((mut socket, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut block = [0_u8; 4096];
            while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut block).unwrap_or(0);
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&block[..n]);
            }
            let request = String::from_utf8_lossy(&bytes);
            let first = request.lines().next().unwrap_or("");
            let method = first.split_whitespace().next().unwrap_or("").to_string();
            let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
            server_calls
                .lock()
                .unwrap()
                .push((method.clone(), path.clone()));
            let (content_type, body) = if path.starts_with("/server/files/gcodes/") {
                ("application/octet-stream", gcode.clone())
            } else if path == "/snapshot" {
                ("image/jpeg", frame.clone())
            } else {
                let result = if path.starts_with("/server/webcams/list") {
                    json!({"webcams": [{"snapshot_url": "/snapshot", "enabled": true}]})
                } else if path.starts_with("/server/files/metadata") {
                    json!({"modified": 1})
                } else if path.starts_with("/server/history/list") {
                    json!({"jobs": []})
                } else {
                    json!({"fixture": path})
                };
                (
                    "application/json",
                    json!({"result": result}).to_string().into_bytes(),
                )
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(header.as_bytes()).unwrap();
            socket.write_all(&body).unwrap();
        }
    });
    let root = std::env::temp_dir().join(format!("3dp-capture-http-{}", uuid::Uuid::new_v4()));
    let store = Store::new(&root).unwrap();
    let options = RecorderOptions {
        root: root.clone(),
        printer: format!("http://127.0.0.1:{port}"),
        camera_origin: Some(format!("http://127.0.0.1:{port}")),
        cooldown_s: 0.0,
        camera_interval_s: 1.0,
        min_free_bytes: 0,
        reconnect_s: 1.0,
        anchor_s: 30.0,
        motion_trace: false,
        api_key: None,
    };
    let client = MoonrakerClient::new(&options).unwrap();
    assert_eq!(
        client.get("/printer/control", &[]).unwrap_err().code,
        "capture_endpoint_denied"
    );
    let session = store.root.join("sessions").join("test");
    let (snapshot, cameras) = client
        .snapshot(&store, &session, "connected", &json!({}))
        .unwrap();
    assert_eq!(cameras.len(), 1);
    assert_eq!(
        read(&resolve_ref(&snapshot, &store.root).unwrap()).unwrap()["schema"],
        "3dp/capture-snapshot/1"
    );
    let capture = client.archive_gcode(&store, "folder/part.gcode", "start");
    assert_eq!(
        fs::read(resolve_ref(&capture["artifact"], &store.root).unwrap()).unwrap(),
        expected_gcode
    );
    let camera = client.camera_frame(&store, &session, &cameras[0]).unwrap();
    let doc = read(&resolve_ref(&camera, &store.root).unwrap()).unwrap();
    assert_eq!(
        fs::read(resolve_ref(&doc["original"], &store.root).unwrap()).unwrap(),
        expected_frame
    );
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method == "GET")
    );
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}
