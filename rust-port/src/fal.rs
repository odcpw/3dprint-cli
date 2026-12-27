//! Optional fal.ai queue client. No key, input payload or provider URL is recorded.
use crate::evidence;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::blocking::{Client, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const QUEUE: &str = "https://queue.fal.run";
const MAX_JSON: u64 = 2 * 1024 * 1024;
const MAX_IMAGE: u64 = 8 * 1024 * 1024;
const MAX_MESH: u64 = 512 * 1024 * 1024;

#[derive(Debug)]
pub struct FalFailure {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub output: Option<PathBuf>,
}
fn fail(code: &str, message: impl Into<String>, exit_code: i32) -> FalFailure {
    FalFailure {
        code: code.into(),
        message: message.into(),
        exit_code,
        output: None,
    }
}
fn retained(mut e: FalFailure, path: &Path) -> FalFailure {
    e.output = Some(path.to_path_buf());
    e
}
fn key() -> Result<String, FalFailure> {
    std::env::var("FAL_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty() && !v.contains(['\r', '\n']))
        .ok_or_else(|| {
            fail(
                "environment_unavailable",
                "Set FAL_KEY in the process environment; do not put it in a request or repository.",
                3,
            )
        })
}
fn model_parts(model: &str) -> Result<(&str, &str), FalFailure> {
    let parts: Vec<_> = model.split('/').collect();
    if parts.len() < 2
        || parts.len() > 6
        || parts.iter().any(|p| {
            p.is_empty()
                || *p == "."
                || *p == ".."
                || p.len() > 80
                || !p
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
    {
        return Err(fail(
            "invalid_input",
            "Model must be an owner/app[/endpoint] identifier.",
            2,
        ));
    }
    Ok((parts[0], parts[1]))
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}
fn client() -> Result<Client, FalFailure> {
    Client::builder()
        .timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| {
            fail(
                "environment_unavailable",
                "Could not initialize HTTPS client.",
                3,
            )
        })
}
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, FalFailure> {
    let file =
        fs::File::open(path).map_err(|_| fail("invalid_input", "Input file is unavailable.", 2))?;
    if !file
        .metadata()
        .map_err(|_| fail("invalid_input", "Cannot inspect input file.", 2))?
        .is_file()
    {
        return Err(fail("invalid_input", "Input must be a regular file.", 2));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| fail("invalid_input", "Cannot read input file.", 2))?;
    if bytes.len() as u64 > limit {
        return Err(fail("invalid_input", "Input exceeds size limit.", 2));
    }
    Ok(bytes)
}
fn create_dir(path: &Path) -> Result<(), FalFailure> {
    crate::private_output::check(path).map_err(|e| fail("invalid_output", e.to_string(), 2))?;
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            fail("output_exists", "Choose a new output directory.", 5)
        } else {
            fail(
                "invalid_input",
                "Cannot create output directory; its parent must exist.",
                2,
            )
        }
    })
}
fn write_json(path: &Path, value: &Value) -> Result<(), FalFailure> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| fail("write_failed", "Could not create a new record.", 4))?;
    serde_json::to_writer_pretty(&mut f, value)
        .map_err(|_| fail("write_failed", "Could not write record.", 4))?;
    f.write_all(b"\n")
        .and_then(|_| f.sync_all())
        .map_err(|_| fail("write_failed", "Could not persist record.", 4))
}
fn json_response(response: Response) -> Result<Value, FalFailure> {
    let code = response.status();
    if !code.is_success() {
        return Err(fail(
            "fal_http_error",
            format!("fal.ai returned HTTP {code}."),
            4,
        ));
    }
    if response.content_length().is_some_and(|n| n > MAX_JSON) {
        return Err(fail(
            "fal_response_invalid",
            "Provider response exceeds the limit.",
            4,
        ));
    }
    let mut data = Vec::new();
    response
        .take(MAX_JSON + 1)
        .read_to_end(&mut data)
        .map_err(|_| {
            fail(
                "fal_network_error",
                "Could not read the provider response.",
                4,
            )
        })?;
    if data.len() as u64 > MAX_JSON {
        return Err(fail(
            "fal_response_invalid",
            "Provider response exceeds the limit.",
            4,
        ));
    }
    serde_json::from_slice(&data)
        .map_err(|_| fail("fal_response_invalid", "Provider returned invalid JSON.", 4))
}
fn auth(
    client: &Client,
    method: reqwest::Method,
    url: &str,
    secret: &str,
) -> reqwest::blocking::RequestBuilder {
    client
        .request(method, url)
        .header("Authorization", format!("Key {secret}"))
}
fn receipt(path: &Path) -> Result<(String, String), FalFailure> {
    let data = read_bounded(path, MAX_JSON)?;
    let v: Value = serde_json::from_slice(&data)
        .map_err(|_| fail("invalid_input", "Invalid queue receipt JSON.", 2))?;
    if v["schema"] != "3dp/fal-queue/1" {
        return Err(fail("invalid_input", "Expected a fal queue receipt.", 2));
    }
    let model = v["model"]
        .as_str()
        .ok_or_else(|| fail("invalid_input", "Receipt has no model.", 2))?;
    let id = v["request_id"]
        .as_str()
        .ok_or_else(|| fail("invalid_input", "Receipt has no request ID.", 2))?;
    model_parts(model)?;
    if !valid_id(id) {
        return Err(fail("invalid_input", "Invalid request ID.", 2));
    }
    let intent: evidence::Artifact = serde_json::from_value(v["intent"].clone())
        .map_err(|_| fail("invalid_input", "Receipt has no bound intent.", 2))?;
    let intent_path = evidence::verify(&intent).map_err(|_| {
        fail(
            "artifact_changed",
            "Submission intent changed or disappeared.",
            5,
        )
    })?;
    let intent_json: Value = serde_json::from_slice(&read_bounded(&intent_path, MAX_JSON)?)
        .map_err(|_| fail("invalid_input", "Submission intent is invalid.", 2))?;
    if intent_json["schema"] != "3dp/fal-intent/1" || intent_json["model"] != model {
        return Err(fail(
            "invalid_input",
            "Receipt and submission intent do not match.",
            2,
        ));
    }
    Ok((model.to_owned(), id.to_owned()))
}
fn queue_path(base: &str, model: &str, id: &str) -> Result<String, FalFailure> {
    let (owner, app) = model_parts(model)?;
    if !valid_id(id) {
        return Err(fail("invalid_input", "Invalid request ID.", 2));
    }
    Ok(format!("{base}/{owner}/{app}/requests/{id}"))
}
fn network_result(result: Result<Response, reqwest::Error>) -> Result<Response, FalFailure> {
    result.map_err(|_| fail("fal_network_error", "The network request failed or timed out. Its remote outcome may be unknown; do not automatically resubmit.", 4))
}
fn suspicious(v: &Value, secret: &str) -> bool {
    match v {
        Value::String(s) => s.contains(secret),
        Value::Array(a) => a.iter().any(|x| suspicious(x, secret)),
        Value::Object(m) => m.iter().any(|(k, v)| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "fal_key" | "api_key" | "authorization" | "access_token"
            ) || suspicious(v, secret)
        }),
        _ => false,
    }
}
fn image_data(path: &Path) -> Result<(String, Value), FalFailure> {
    let bytes = read_bounded(path, MAX_IMAGE)?;
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        return Err(fail("invalid_input", "Image must be PNG, JPEG or WebP.", 2));
    };
    let artifact =
        evidence::artifact(path).map_err(|_| fail("invalid_input", "Cannot hash image.", 2))?;
    if artifact.sha256 != evidence::hex_lower(&Sha256::digest(&bytes)) {
        return Err(fail("artifact_changed", "Image changed during reading.", 5));
    }
    Ok((
        format!("data:{mime};base64,{}", STANDARD.encode(bytes)),
        json!(artifact),
    ))
}
pub fn submit(
    model: &str,
    request: &Path,
    output: &Path,
    images: &[PathBuf],
    field: &str,
    no_store: bool,
) -> Result<Value, FalFailure> {
    submit_inner(
        QUEUE,
        model,
        request,
        output,
        images,
        field,
        no_store,
        &key()?,
    )
}
fn submit_inner(
    base: &str,
    model: &str,
    request: &Path,
    output: &Path,
    images: &[PathBuf],
    field: &str,
    no_store: bool,
    secret: &str,
) -> Result<Value, FalFailure> {
    model_parts(model)?;
    if field.is_empty()
        || field.len() > 80
        || !field
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(fail("invalid_input", "Invalid image field name.", 2));
    }
    let data = read_bounded(request, MAX_JSON)?;
    let mut body: Value = serde_json::from_slice(&data)
        .map_err(|_| fail("invalid_input", "Request must contain JSON.", 2))?;
    if !body.is_object() || suspicious(&body, secret) {
        return Err(fail(
            "invalid_input",
            "Request must be an object and must not contain credentials.",
            2,
        ));
    }
    if images.len() > 4 || (images.len() > 1 && !field.ends_with("_urls")) {
        return Err(fail(
            "invalid_input",
            "Supply at most four images; multiple images require an _urls field.",
            2,
        ));
    }
    let mut image_artifacts = Vec::new();
    if !images.is_empty() {
        if body.get(field).is_some() {
            return Err(fail(
                "invalid_input",
                "Image field already exists in request.",
                2,
            ));
        }
        let mut values = Vec::new();
        for image in images {
            let (data, a) = image_data(image)?;
            values.push(data);
            image_artifacts.push(a);
        }
        body[field] = if field.ends_with("_urls") {
            json!(values)
        } else {
            json!(values[0])
        };
    }
    let req_artifact = evidence::artifact(request)
        .map_err(|_| fail("invalid_input", "Cannot hash request.", 2))?;
    if req_artifact.sha256 != evidence::hex_lower(&Sha256::digest(&data)) {
        return Err(fail(
            "artifact_changed",
            "Request changed during reading.",
            5,
        ));
    }
    create_dir(output)?;
    let intent = json!({"schema":"3dp/fal-intent/1","model":model,"request":req_artifact,"images":image_artifacts,"no_store":no_store,
        "state":"submitting","note":"Submission may incur charges and transfer request data. Do not retry automatically if response is lost."});
    write_json(&output.join("intent.json"), &intent).map_err(|e| retained(e, output))?;
    let client = client().map_err(|e| retained(e, output))?;
    let mut submission = auth(
        &client,
        reqwest::Method::POST,
        &format!("{base}/{model}"),
        secret,
    );
    if no_store {
        submission = submission.header("X-Fal-Store-IO", "0");
    }
    let response =
        network_result(submission.json(&body).send()).map_err(|e| retained(e, output))?;
    let result = json_response(response).map_err(|e| retained(e, output))?;
    let id = result["request_id"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or_else(|| {
            retained(
                fail(
                    "fal_response_invalid",
                    "Provider did not return a usable request ID; submission outcome is uncertain.",
                    4,
                ),
                output,
            )
        })?;
    let record = json!({"schema":"3dp/fal-queue/1","model":model,"request_id":id,"intent":evidence::artifact(&output.join("intent.json")).map_err(|_|retained(fail("write_failed","Cannot hash intent.",4),output))?});
    let path = output.join("receipt.json");
    write_json(&path,&record).map_err(|_|retained(fail("write_failed",format!("Request {id} was submitted, but its receipt could not be saved. Record this request ID for recovery."),4),output))?;
    Ok(
        json!({"receipt":evidence::artifact(&path).map_err(|_|retained(fail("write_failed","Cannot hash receipt.",4),output))?,"request_id":id,"model":model,"state":"submitted"}),
    )
}
fn get_status(base: &str, model: &str, id: &str, secret: &str) -> Result<Value, FalFailure> {
    let path = queue_path(base, model, id)?;
    let client = client()?;
    let data = json_response(network_result(
        auth(
            &client,
            reqwest::Method::GET,
            &format!("{path}/status"),
            secret,
        )
        .send(),
    )?)?;
    let state = data["status"]
        .as_str()
        .ok_or_else(|| fail("fal_response_invalid", "Provider returned no status.", 4))?;
    if !matches!(state, "IN_QUEUE" | "IN_PROGRESS" | "COMPLETED") {
        return Err(fail(
            "fal_response_invalid",
            "Provider returned an unknown status.",
            4,
        ));
    }
    if !data["error"].is_null() {
        return Err(fail(
            "fal_job_failed",
            "The provider reports that the job failed; inspect it in your fal account.",
            4,
        ));
    }
    Ok(json!({"state":state,"request_id":id,"queue_position":data.get("queue_position")}))
}
pub fn status(path: &Path) -> Result<Value, FalFailure> {
    let (model, id) = receipt(path)?;
    let mut result = get_status(QUEUE, &model, &id, &key()?)?;
    result["model"] = json!(model);
    Ok(result)
}
pub fn recover(intent_path: &Path, id: &str, output: &Path) -> Result<Value, FalFailure> {
    if !valid_id(id) {
        return Err(fail("invalid_input", "Invalid request ID.", 2));
    }
    let intent: Value = serde_json::from_slice(&read_bounded(intent_path, MAX_JSON)?)
        .map_err(|_| fail("invalid_input", "Submission intent is invalid.", 2))?;
    if intent["schema"] != "3dp/fal-intent/1" {
        return Err(fail(
            "invalid_input",
            "Expected a fal submission intent.",
            2,
        ));
    }
    let model = intent["model"]
        .as_str()
        .ok_or_else(|| fail("invalid_input", "Submission intent has no model.", 2))?;
    model_parts(model)?;
    let artifact = evidence::artifact(intent_path)
        .map_err(|_| fail("invalid_input", "Cannot hash submission intent.", 2))?;
    create_dir(output)?;
    let record = json!({"schema":"3dp/fal-queue/1","model":model,"request_id":id,"intent":artifact,
        "recovery":"Request ID supplied by user; association has not been independently verified."});
    let path = output.join("receipt.json");
    write_json(&path, &record).map_err(|e| retained(e, output))?;
    Ok(
        json!({"receipt":evidence::artifact(&path).map_err(|_|retained(fail("write_failed","Cannot hash receipt.",4),output))?,
        "model":model,"request_id":id,"state":"attached_unverified"}),
    )
}
fn allowed_asset(url: &str) -> Result<reqwest::Url, FalFailure> {
    let url = reqwest::Url::parse(url)
        .map_err(|_| fail("fal_response_invalid", "Invalid asset URL.", 4))?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    #[cfg(test)]
    if url.scheme() == "http"
        && host == "127.0.0.1"
        && url.username().is_empty()
        && url.password().is_none()
    {
        return Ok(url);
    }
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default() != Some(443)
        || !(host == "fal.media"
            || host.ends_with(".fal.media")
            || host == "fal.ai"
            || host.ends_with(".fal.ai")
            || host == "storage.googleapis.com")
    {
        return Err(fail(
            "fal_response_invalid",
            "Asset URL is not an approved HTTPS fal media host.",
            4,
        ));
    }
    Ok(url)
}
pub fn result(
    path: &Path,
    output: &Path,
    field: Option<&str>,
    json_result: bool,
) -> Result<Value, FalFailure> {
    result_inner(QUEUE, path, output, field, json_result, &key()?)
}
fn result_inner(
    base: &str,
    path: &Path,
    output: &Path,
    field: Option<&str>,
    json_result: bool,
    secret: &str,
) -> Result<Value, FalFailure> {
    if json_result && field.is_some() {
        return Err(fail(
            "invalid_input",
            "--json-result and --field cannot be combined.",
            2,
        ));
    }
    let (model, id) = receipt(path)?;
    let state = get_status(base, &model, &id, secret)?;
    if state["state"] != "COMPLETED" {
        return Err(fail(
            "fal_not_ready",
            "The request is not complete; check status later.",
            1,
        ));
    }
    let c = client()?;
    let target = queue_path(base, &model, &id)?;
    let response = json_response(network_result(
        auth(&c, reqwest::Method::GET, &target, secret).send(),
    )?)?;
    if suspicious(&response, secret) {
        return Err(fail(
            "fal_response_invalid",
            "Provider result contains a credential-like field or the API key; it was not saved.",
            4,
        ));
    }
    if json_result {
        create_dir(output)?;
        let result = (|| {
            let payload_path = output.join("provider-result.json");
            write_json(&payload_path, &response)?;
            let payload = evidence::artifact(&payload_path)
                .map_err(|_| fail("write_failed", "Cannot hash provider result.", 4))?;
            let record = json!({"schema":"3dp/fal-result/1","model":model,"request_id":id,
                "receipt":evidence::artifact(path).map_err(|_|fail("invalid_input","Cannot hash receipt.",2))?,
                "provider_result":payload,"scope":"Provider JSON can contain private prompts, URLs or output data."});
            let record_path = output.join("result.json");
            write_json(&record_path, &record)?;
            Ok(
                json!({"record":evidence::artifact(&record_path).map_err(|_|fail("write_failed","Cannot hash result record.",4))?,
                "provider_result":payload,"model":model,"request_id":id}),
            )
        })();
        return result.map_err(|e| retained(e, output));
    }
    let asset = if let Some(f) = field {
        response.get(f)
    } else {
        response
            .get("model_glb")
            .filter(|v| v.is_object())
            .or_else(|| response.get("model_mesh"))
    };
    let raw = asset
        .and_then(|a| a.get("url"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            fail(
                "fal_response_invalid",
                "No GLB model URL in provider result; select a top-level field with --field.",
                4,
            )
        })?;
    let asset_url = allowed_asset(raw)?;
    create_dir(output)?;
    let result = (|| {
        // Asset requests never carry the API key.
        let mut download = network_result(c.get(asset_url).send())?;
        if !download.status().is_success()
            || download.content_length().is_some_and(|n| n > MAX_MESH)
        {
            return Err(fail(
                "fal_download_failed",
                "Asset download was rejected or too large.",
                4,
            ));
        }
        let partial = output.join("model.glb.partial");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&partial)
            .map_err(|_| fail("write_failed", "Cannot create model output.", 4))?;
        let mut total = 0u64;
        let mut first = Vec::new();
        let mut buffer = [0u8; 65536];
        loop {
            let n = download
                .read(&mut buffer)
                .map_err(|_| fail("fal_download_failed", "Asset download interrupted.", 4))?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > MAX_MESH {
                return Err(fail(
                    "fal_download_failed",
                    "Asset exceeds 512 MiB limit.",
                    4,
                ));
            }
            if first.len() < 12 {
                first.extend_from_slice(&buffer[..n.min(12 - first.len())]);
            }
            file.write_all(&buffer[..n])
                .map_err(|_| fail("write_failed", "Cannot write model output.", 4))?;
        }
        if first.len() != 12
            || &first[..4] != b"glTF"
            || u32::from_le_bytes(first[4..8].try_into().unwrap()) != 2
            || u32::from_le_bytes(first[8..12].try_into().unwrap()) as u64 != total
        {
            return Err(fail(
                "fal_response_invalid",
                "Downloaded asset does not have a valid GLB header and length.",
                4,
            ));
        }
        file.sync_all()
            .map_err(|_| fail("write_failed", "Cannot persist model output.", 4))?;
        drop(file);
        let mesh = output.join("model.glb");
        fs::rename(&partial, &mesh)
            .map_err(|_| fail("write_failed", "Cannot finalize model.", 4))?;
        let record = json!({"schema":"3dp/fal-result/1","model":model,"request_id":id,
            "receipt":evidence::artifact(path).map_err(|_|fail("invalid_input","Cannot hash receipt.",2))?,
            "mesh":evidence::artifact(&mesh).map_err(|_|fail("write_failed","Cannot hash downloaded model.",4))?,
            "scope":"Generated geometry needs independent scale, likeness, mesh and print review."});
        let record_path = output.join("result.json");
        write_json(&record_path, &record)?;
        Ok(
            json!({"record":evidence::artifact(&record_path).map_err(|_|fail("write_failed","Cannot hash result record.",4))?,"mesh":record["mesh"],"model":model,"request_id":id}),
        )
    })();
    result.map_err(|e| retained(e, output))
}

#[cfg(test)]
#[path = "fal_tests.rs"]
mod tests;
