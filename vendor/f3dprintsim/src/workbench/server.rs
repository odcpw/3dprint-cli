//! Small loopback-only viewer; no filesystem or printer endpoints.
use super::{Settings, evaluate};
use serde_json::json;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    time::Duration,
};
const HTML: &str = include_str!("../../workbench/index.html");
const JS: &str = include_str!("../../workbench/app.js");
const CSS: &str = include_str!("../../workbench/style.css");
const HISTORY_JS: &str = include_str!("../../workbench/history.js");
fn respond(s: &mut TcpStream, status: &str, mime: &str, body: &[u8]) -> std::io::Result<()> {
    write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; style-src 'self'; script-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'\r\n\r\n",
        body.len()
    )?;
    s.write_all(body)
}
fn handle(s: &mut TcpStream, port: u16) -> Result<(), String> {
    s.set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;
    s.set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut bytes = vec![];
    let mut buf = [0; 4096];
    let end = loop {
        let got = s.read(&mut buf).map_err(|e| e.to_string())?;
        if got == 0 {
            return Err("incomplete request".into());
        }
        bytes.extend_from_slice(&buf[..got]);
        if bytes.len() > 16384 {
            return Err("request too large".into());
        }
        if let Some(i) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let headers = std::str::from_utf8(&bytes[..end]).map_err(|e| e.to_string())?;
    let mut lines = headers.lines();
    let start = lines
        .next()
        .ok_or("missing request")?
        .split_whitespace()
        .collect::<Vec<_>>();
    if start.len() != 3 {
        return Err("invalid request".into());
    }
    let method = start[0].to_owned();
    let path = start[1].to_owned();
    let mut length = 0;
    let mut host = None;
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            let value = value.trim();
            if key.eq_ignore_ascii_case("content-length") {
                length = value.parse::<usize>().map_err(|_| "invalid body length")?;
            }
            if key.eq_ignore_ascii_case("transfer-encoding") {
                return Err("chunked requests unsupported".into());
            }
            if key.eq_ignore_ascii_case("host") {
                host = Some(value.to_owned());
            }
            if key.eq_ignore_ascii_case("origin")
                && value != format!("http://127.0.0.1:{port}")
                && value != format!("http://localhost:{port}")
            {
                return Err("use the workbench's local page".into());
            }
        }
    }
    if !matches!(host.as_deref(),Some(h) if h==format!("127.0.0.1:{port}") || h==format!("localhost:{port}"))
    {
        return Err("invalid local host".into());
    }
    if length > 4096 {
        return Err("body too large".into());
    }
    while bytes.len() < end + length {
        let got = s.read(&mut buf).map_err(|e| e.to_string())?;
        if got == 0 {
            return Err("incomplete body".into());
        }
        bytes.extend_from_slice(&buf[..got]);
    }
    match (method.as_str(), path.as_str()) {
        ("GET", "/") => respond(s, "200 OK", "text/html; charset=utf-8", HTML.as_bytes()),
        ("GET", "/app.js") => respond(s, "200 OK", "text/javascript; charset=utf-8", JS.as_bytes()),
        ("GET", "/history.js") => respond(
            s,
            "200 OK",
            "text/javascript; charset=utf-8",
            HISTORY_JS.as_bytes(),
        ),
        ("GET", "/style.css") => respond(s, "200 OK", "text/css; charset=utf-8", CSS.as_bytes()),
        ("GET", "/favicon.ico") => respond(s, "204 No Content", "image/x-icon", b""),
        ("POST", "/api/evaluate") => {
            let options: Settings =
                serde_json::from_slice(&bytes[end..end + length]).map_err(|e| e.to_string())?;
            let result = evaluate(&options)?;
            respond(
                s,
                "200 OK",
                "application/json",
                result.to_string().as_bytes(),
            )
        }
        ("POST", "/api/history") => {
            let options: super::history::Request =
                serde_json::from_slice(&bytes[end..end + length]).map_err(|e| e.to_string())?;
            let result = super::history::evaluate(&options)?;
            respond(
                s,
                "200 OK",
                "application/json",
                result.to_string().as_bytes(),
            )
        }
        _ => respond(s, "404 Not Found", "text/plain", b"Not found"),
    }
    .map_err(|e| e.to_string())
}
pub fn serve(port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    let actual = listener.local_addr().map_err(|e| e.to_string())?.port();
    println!(
        "{}",
        json!({"ok":true,"url":format!("http://127.0.0.1:{actual}"),"scope":"Offline hotend workbench. Ctrl-C to stop."})
    );
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    for incoming in listener.incoming() {
        let mut stream = incoming.map_err(|e| e.to_string())?;
        if let Err(e) = handle(&mut stream, actual) {
            let _ = respond(
                &mut stream,
                "400 Bad Request",
                "application/json",
                json!({"error":e}).to_string().as_bytes(),
            );
        }
    }
    Ok(())
}
