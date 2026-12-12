//! Small discovery response containing ready-to-use literal arguments.

use crate::runtime::Runtime;
use serde_json::{Value, json};

const EXAMPLES: [&[&str]; 6] = [
    &["files", "--ext", "rs", "src"],
    &["ripgrep", "--no-config", "-n", "-F", "--", "TODO", "src"],
    &["slice", "src/main.rs:1-30"],
    &["compact", "build.log"],
    &["diff", "--smart", "old.rs", "new.rs"],
    &["processes", "--name", "node", "--limit", "5"],
];

impl Runtime {
    /// Show only the verified examples usable without component fallback.
    /// Session authorization remains the responsibility of the caller.
    pub fn agent_capabilities(&self) -> Value {
        examples(&self.capabilities())
    }
}

fn examples(caps: &Value) -> Value {
    let registry = &caps["registry"];
    let commands = registry["commands"].as_array().expect("command list");
    let mut examples = Vec::new();
    let mut exit1 = json!({});
    for argv in EXAMPLES {
        let name = argv[0];
        let available = if name == "diff" {
            // This mode is independent of the system's ordinary diff command.
            registry["smartDiff"] == true
        } else {
            commands
                .iter()
                .any(|item| item["name"] == name && item["available"] == true)
        };
        if available {
            let args: Vec<_> = argv.iter().map(|arg| arg.to_string()).collect();
            if let Some(meaning) = crate::backend::exit_one_meaning(&args) {
                exit1[name] = json!(meaning);
            }
            examples.push(json!({"argv":args}));
        }
    }
    json!({
        "schemaVersion":1,
        "examples":examples,
        "exit1":exit1,
        "limits":{
            "maxOutputBytesPerStream":caps["limits"]["maxOutputBytesPerStream"],
            "maxTimeoutMs":caps["limits"]["maxTimeoutMs"]
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omit_missing_commands_and_never_copy_component_metadata() {
        let mut caps = json!({"registry":{"commands":[
            {"name":"diff","available":true},
            {"name":"files","available":false},
            {"name":"compact","available":true,"origin":"private"},
            {"name":"compact","available":true},
            {"name":"rg","available":true}
        ]}});
        let view = examples(&caps);
        assert_eq!(view["examples"], json!([{"argv":["compact","build.log"]}]));
        assert_eq!(view["exit1"], json!({}));
        assert!(!view.to_string().contains("private"));
        caps["registry"] = json!({"smartDiff":true,"commands":[]});
        let view = examples(&caps);
        assert_eq!(
            view["examples"],
            json!([{"argv":["diff","--smart","old.rs","new.rs"]}])
        );
        assert_eq!(view["exit1"], json!({"diff":"different"}));
    }
}
