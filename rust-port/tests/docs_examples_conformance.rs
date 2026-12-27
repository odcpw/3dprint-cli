use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, schema: &str) -> (i32, Value) {
    let output = Command::new(binary)
        .args(["doc", "example", schema])
        .output()
        .unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        output.status.code().unwrap(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

#[test]
fn all_embedded_examples_match_the_document_contract() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    for schema in threedp_rs::docs_examples::SCHEMAS {
        for requested in [schema, schema.split('/').nth(1).unwrap()] {
            let (python_code, python_output) = run(&python, requested);
            let (rust_code, rust_output) = run(rust, requested);
            assert_eq!(rust_code, python_code, "{requested}");
            assert_eq!(
                rust_output["document"], python_output["document"],
                "{requested}"
            );
            assert_eq!(
                rust_output["example"], python_output["example"],
                "{requested}"
            );
        }
    }
    let (python_code, python_output) = run(&python, "not-a-schema");
    let (rust_code, rust_output) = run(rust, "not-a-schema");
    assert_eq!(rust_code, python_code);
    assert_eq!(rust_output["error"]["code"], python_output["error"]["code"]);
    assert_eq!(
        rust_output["error"]["field"],
        python_output["error"]["field"]
    );
}
