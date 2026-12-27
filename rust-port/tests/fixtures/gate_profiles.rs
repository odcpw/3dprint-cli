use serde_json::{Value, json};
use std::{fs, path::Path};

pub fn attach(root: &Path, bundle: &mut Value, box_job: bool) {
    let mut profiles = vec![];
    let mut roles = vec!["machine", "process", "filament"];
    if box_job {
        roles.push("filament");
    }
    for (i, role) in roles.into_iter().enumerate() {
        let path = format!("{role}-{i}.json");
        let mut settings = json!({"type":role});
        let mut profile = json!({"role":role,"path":path});
        if role == "filament" {
            let name = if i == 2 { "pla-black" } else { "pla-red" };
            settings["name"] = json!(name);
            settings["filament_type"] = json!(["PLA"]);
            profile["material"] = json!({"name":name,"type":"PLA"});
        }
        let bytes = serde_json::to_vec(&settings).unwrap();
        fs::write(root.join(path), &bytes).unwrap();
        profile["sha256"] = json!(threedp_rs::evidence::digest_bytes(&bytes));
        profiles.push(profile);
    }
    bundle["input_profiles"] = json!(profiles);
}
