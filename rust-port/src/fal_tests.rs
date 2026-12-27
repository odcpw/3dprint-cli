use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;

fn request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut head = String::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().unwrap();
            }
        }
        head.push_str(&line);
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (head, body)
}
fn response(stream: &mut std::net::TcpStream, body: &[u8]) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
}
fn temp() -> PathBuf {
    let p = std::env::temp_dir().join(format!("fal-test-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&p).unwrap();
    p
}

#[test]
fn mesh_queue_roundtrip_does_not_write_or_forward_key_to_media() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let base_server = base.clone();
    let (tx, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let mut seen = Vec::new();
        for index in 0..5 {
            let (mut stream, _) = listener.accept().unwrap();
            let (head, body) = request(&mut stream);
            seen.push((head.clone(), body));
            match index {
                0 => response(&mut stream, br#"{"request_id":"request-123"}"#),
                1 | 2 => response(&mut stream, br#"{"status":"COMPLETED"}"#),
                3 => response(
                    &mut stream,
                    format!("{{\"model_glb\":{{\"url\":\"{base_server}/asset\"}}}}").as_bytes(),
                ),
                4 => response(&mut stream, b"glTF\x02\x00\x00\x00\x0c\x00\x00\x00"),
                _ => unreachable!(),
            }
        }
        tx.send(seen).unwrap();
    });
    let dir = temp();
    let input = dir.join("input.json");
    fs::write(&input, br#"{"should_texture":true}"#).unwrap();
    let image = dir.join("image.png");
    fs::write(&image, b"\x89PNG\r\n\x1a\nfixture").unwrap();
    let submit = submit_inner(
        &base,
        "meshy/v7.1/image-to-3d",
        &input,
        &dir.join("submission"),
        &[image],
        "image_url",
        true,
        "unit-test-secret",
    )
    .unwrap();
    let receipt_path = PathBuf::from(submit["receipt"]["path"].as_str().unwrap());
    let (model, id) = receipt(&receipt_path).unwrap();
    assert_eq!(
        get_status(&base, &model, &id, "unit-test-secret").unwrap()["state"],
        "COMPLETED"
    );
    let result = result_inner(
        &base,
        &receipt_path,
        &dir.join("result"),
        None,
        false,
        "unit-test-secret",
    )
    .unwrap();
    assert!(Path::new(result["mesh"]["path"].as_str().unwrap()).is_file());
    let calls = rx.recv().unwrap();
    server.join().unwrap();
    assert!(calls[0].0.starts_with("POST /meshy/v7.1/image-to-3d "));
    assert!(
        calls[0]
            .0
            .to_ascii_lowercase()
            .contains("authorization: key unit-test-secret")
    );
    assert!(
        calls[0]
            .0
            .to_ascii_lowercase()
            .contains("x-fal-store-io: 0")
    );
    let body: Value = serde_json::from_slice(&calls[0].1).unwrap();
    assert!(
        body["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert!(
        calls[1]
            .0
            .starts_with("GET /meshy/v7.1/requests/request-123/status ")
    );
    assert!(
        calls[3]
            .0
            .starts_with("GET /meshy/v7.1/requests/request-123 ")
    );
    assert!(!calls[4].0.to_ascii_lowercase().contains("authorization:"));
    for entry in [
        "submission/intent.json",
        "submission/receipt.json",
        "result/result.json",
    ] {
        let bytes = fs::read_to_string(dir.join(entry)).unwrap();
        assert!(!bytes.contains("unit-test-secret"));
        assert!(!bytes.contains("data:image"));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn lost_submission_is_not_retried_and_keeps_intent() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = request(&mut stream);
    });
    let dir = temp();
    let input = dir.join("input.json");
    fs::write(&input, "{}").unwrap();
    let error = submit_inner(
        &base,
        "meshy/v7.1/image-to-3d",
        &input,
        &dir.join("attempt"),
        &[],
        "image_url",
        false,
        "unit-test-secret",
    )
    .unwrap_err();
    assert_eq!(error.code, "fal_network_error");
    assert!(dir.join("attempt/intent.json").exists());
    assert!(!dir.join("attempt/receipt.json").exists());
    assert_eq!(error.output, Some(dir.join("attempt")));
    let recovered = recover(
        &dir.join("attempt/intent.json"),
        "request-123",
        &dir.join("recovery"),
    )
    .unwrap();
    let path = PathBuf::from(recovered["receipt"]["path"].as_str().unwrap());
    assert_eq!(receipt(&path).unwrap().1, "request-123");
    fs::write(dir.join("attempt/intent.json"), "changed").unwrap();
    assert_eq!(receipt(&path).unwrap_err().code, "artifact_changed");
    server.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rejects_foreign_asset_hosts_and_credentials_in_request() {
    assert!(allowed_asset("https://evil.example/model.glb").is_err());
    assert!(allowed_asset("https://fal.media.evil.example/model.glb").is_err());
    assert!(allowed_asset("https://v3b.fal.media/model.glb").is_ok());
    assert!(suspicious(
        &json!({"nested":{"api_key":"a"}}),
        "test-secret"
    ));
    assert!(model_parts("../escape/x").is_err());
    assert!(queue_path(QUEUE, "meshy/v7.1/image-to-3d", "../bad").is_err());
}

#[test]
fn multiple_images_are_sent_as_an_ordered_array() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (_, body) = request(&mut stream);
        response(&mut stream, br#"{"request_id":"request-456"}"#);
        tx.send(body).unwrap();
    });
    let dir = temp();
    let input = dir.join("input.json");
    fs::write(&input, "{}").unwrap();
    let first = dir.join("front.png");
    let second = dir.join("back.png");
    fs::write(&first, b"\x89PNG\r\n\x1a\nfront").unwrap();
    fs::write(&second, b"\x89PNG\r\n\x1a\nback").unwrap();
    submit_inner(
        &base,
        "meshy/v7.1/multi-image-to-3d",
        &input,
        &dir.join("attempt"),
        &[first, second],
        "image_urls",
        false,
        "unit-test-secret",
    )
    .unwrap();
    let body: Value = serde_json::from_slice(&rx.recv().unwrap()).unwrap();
    let images = body["image_urls"].as_array().unwrap();
    assert_eq!(images.len(), 2);
    assert!(
        images
            .iter()
            .all(|v| v.as_str().unwrap().starts_with("data:image/png;base64,"))
    );
    assert_eq!(
        images[0],
        format!(
            "data:image/png;base64,{}",
            STANDARD.encode(b"\x89PNG\r\n\x1a\nfront")
        )
    );
    assert_eq!(
        images[1],
        format!(
            "data:image/png;base64,{}",
            STANDARD.encode(b"\x89PNG\r\n\x1a\nback")
        )
    );
    server.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn non_mesh_result_is_saved_privately_without_echoing_payload() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for index in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = request(&mut stream);
            if index == 0 {
                response(&mut stream, br#"{"status":"COMPLETED"}"#);
            } else {
                response(&mut stream, br#"{"answer":"visible detail","images":[{"url":"https://fal.media/private.png"}]}"#);
            }
        }
    });
    let dir = temp();
    let intent = dir.join("intent.json");
    write_json(
        &intent,
        &json!({"schema":"3dp/fal-intent/1","model":"fal-ai/example"}),
    )
    .unwrap();
    let recovered = recover(&intent, "request-789", &dir.join("recovery")).unwrap();
    let receipt = PathBuf::from(recovered["receipt"]["path"].as_str().unwrap());
    let result = result_inner(
        &base,
        &receipt,
        &dir.join("result"),
        None,
        true,
        "unit-test-secret",
    )
    .unwrap();
    assert!(result.get("answer").is_none());
    let payload = PathBuf::from(result["provider_result"]["path"].as_str().unwrap());
    let saved: Value = serde_json::from_slice(&fs::read(payload).unwrap()).unwrap();
    assert_eq!(saved["answer"], "visible detail");
    assert_eq!(saved["images"][0]["url"], "https://fal.media/private.png");
    server.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}
