use serde_json::Value;
use std::process::Command;
use threedp_rs::manufacturing::PlanRequest;

fn cli(args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["schema"], "3dp/1");
    body
}

#[test]
fn agent_can_discover_the_request_and_all_existing_workspace_adapters() {
    let capabilities = cli(&["capabilities"]);
    assert!(
        capabilities["commands"]
            .as_array()
            .unwrap()
            .contains(&Value::from("slice-plan"))
    );
    let help = cli(&["help", "slice-plan"]);
    assert!(help.to_string().contains("robot-docs slice-plan"));
    let guide = cli(&["robot-docs"]);
    assert!(
        guide["topics"]
            .as_array()
            .unwrap()
            .contains(&Value::from("slice-plan"))
    );
    let docs = cli(&["robot-docs", "slice-plan"]);
    let document = &docs["document"];
    let template = document["request_example"].clone();
    let parsed: PlanRequest = serde_json::from_value(template.clone()).unwrap();
    assert_eq!(parsed.schema, "3dp/manufacturing-request/1");
    let sources = document["source_variants"].as_array().unwrap();
    assert_eq!(sources.len(), 3);
    for source in sources {
        let mut request = template.clone();
        request["source"] = source.clone();
        serde_json::from_value::<PlanRequest>(request).unwrap();
    }
    // These are explicitly labelled examples, never accepted source evidence.
    assert!(
        document["example_status"]
            .as_str()
            .unwrap()
            .contains("not a runnable")
    );
}
