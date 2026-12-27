//! Integrity contract of a sealed native package after the per-run self-replay
//! was removed (I4a). A sealed package is verified by member hash and by the
//! FS03 byte audit re-run on the archived final bytes; the `native-package`
//! verb remains the opt-in semantic replay. Software evidence only.
use serde_json::Value;
use std::{fs, path::PathBuf};
use threedp_rs::{deposition as d, gate_render, native_slice as n, readiness};

#[path = "fixtures/analytical_spacer.rs"]
mod spacer;

fn check<'a>(state: &'a Value, id: &str) -> &'a Value {
    state["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["id"] == id)
        .unwrap_or_else(|| panic!("missing check {id} in {state}"))
}

#[test]
fn sealed_package_verifies_by_member_hash_and_byte_audit_without_replay() {
    let (temp, frozen) = spacer::spacer();
    let options = spacer::options(&temp, &frozen);
    let output = n::run(&options).unwrap();
    assert_eq!(output.payload["pipeline_completed"], true);
    let directory = PathBuf::from(output.payload["attempt"].as_str().unwrap());
    let digest = output.payload["native_package"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    // The run reports what it retained; there is no document allowance.
    let retained = output.payload["retained_bytes"].as_object().unwrap();
    for name in ["sections.json", "walls.json", "intent.json", "schedule.json", "audit.json"] {
        assert!(
            retained[name].as_u64().unwrap() > 0,
            "{name} size must be reported: {retained:?}"
        );
        assert_eq!(
            retained[name].as_u64().unwrap(),
            fs::metadata(directory.join(name)).unwrap().len()
        );
    }
    // Run gates come from the composition itself, not from a second replay.
    assert!(
        output.payload["gates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gate| gate["code"] == "comparative_bounds_unverified")
    );

    let limits = d::Limits::default();
    let reader = n::ReaderResources::default();
    let inspection = n::verify_package(&directory, &digest, &limits, &reader).unwrap();
    assert!(inspection.byte_integrity_verified);
    assert!(inspection.byte_audit_verified);
    assert!(
        !inspection.semantic_replay_verified,
        "hash-only verification never claims a semantic replay"
    );
    assert!(inspection.pipeline_completed);
    assert_eq!(inspection.package_sha256, digest);
    assert_eq!(
        inspection.gcode_sha256,
        threedp_rs::evidence::digest(&directory.join("native.gcode")).unwrap()
    );

    let state = readiness::slice_readiness(&directory);
    assert_eq!(state["kind"], "native_route_package");
    let archive = check(&state, "native_archive");
    assert_eq!(archive["state"], "pass", "{state}");
    assert_eq!(
        archive["detail"],
        "Exact manifest, archived sources and final bytes verified by member hash; FS03 byte audit re-run on read"
    );
    assert!(
        !state.to_string().contains("semantic replay"),
        "readiness must not claim a replay it did not run: {state}"
    );

    // The opt-in replay still exists and still regenerates every stage.
    let replayed = n::inspect_package(&directory, &digest, &limits).unwrap();
    assert!(replayed.semantic_replay_verified);
    assert!(replayed.byte_audit_verified);
    assert_eq!(replayed.gcode_sha256, inspection.gcode_sha256);
}

#[test]
fn one_byte_edit_of_sealed_gcode_is_refused_by_readiness_and_gate_render() {
    let (temp, frozen) = spacer::spacer();
    let options = spacer::options(&temp, &frozen);
    let output = n::run(&options).unwrap();
    let directory = PathBuf::from(output.payload["attempt"].as_str().unwrap());
    let digest = output.payload["native_package"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let gcode = directory.join("native.gcode");
    let mut bytes = fs::read(&gcode).unwrap();
    // Flip one byte inside an extrusion command, keeping the length unchanged.
    let index = bytes
        .windows(4)
        .position(|window| window == b"G1 X")
        .expect("native G-code has a motion command")
        + 3;
    bytes[index] ^= 0x01;
    fs::write(&gcode, &bytes).unwrap();

    let limits = d::Limits::default();
    let reader = n::ReaderResources::default();
    let refused = n::verify_package(&directory, &digest, &limits, &reader).unwrap_err();
    assert_eq!(refused.code, "stale_hash", "{refused:?}");
    assert_eq!(refused.exit_code, 5);

    let state = readiness::slice_readiness(&directory);
    assert_ne!(state["kind"], "native_route_package");
    let evidence = check(&state, "evidence");
    assert_eq!(evidence["state"], "stale", "{state}");
    assert_eq!(evidence["code"], "stale_hash");
    assert_eq!(state["state"], "blocked");

    let rendered = gate_render::render(&gate_render::RenderOptions {
        gcode: gcode.clone(),
        bundle: None,
        out_dir: None,
        printer_filename: None,
        remote_metadata: None,
        printer_state: None,
        box_readback: None,
        rehearsal: false,
        force: false,
    });
    let failure = rendered.err().expect("an edited sealed file cannot render a gate");
    assert!(
        matches!(failure.code, "artifact_changed" | "native_provenance"),
        "{}: {}",
        failure.code,
        failure.message
    );
    assert!(failure.message.contains("stale_hash"), "{}", failure.message);

    // The opt-in replay refuses the same edit.
    assert_eq!(
        n::inspect_package(&directory, &digest, &limits)
            .unwrap_err()
            .code,
        "stale_hash"
    );
}
