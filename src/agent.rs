//! Small discovery response containing ready-to-use literal arguments.

use crate::runtime::{MAX_OUTPUT_BYTES, MAX_TIMEOUT_MS, Runtime};
use serde_json::{Value, json};

const EXAMPLES: [&[&str]; 6] = [
    &["files", "--limit", "20", "--ext", "rs", "src"],
    &["ripgrep", "--no-config", "-n", "-F", "--", "TODO", "src"],
    &["slice", "--batch", "src/main.rs:1-5", "src/main.rs:20-24"],
    &["compact", "build.log"],
    &["diff", "--smart", "old.rs", "new.rs"],
    &["processes", "--name", "node", "--limit", "5"],
];

impl Runtime {
    /// Show only the verified examples usable without component fallback.
    /// Session authorization remains the responsibility of the caller.
    pub fn agent_capabilities(&self) -> Value {
        // Avoid constructing the entire registry and probing unrelated system
        // binaries. Use the exact argv so worker modes and ordinary commands
        // can have different availability.
        let mut examples = Vec::new();
        let mut exit1 = json!({});
        for argv in EXAMPLES {
            // An embedding host may have fastsh without a trusted worker.
            let argv = if argv[0] == "slice" && !self.has_worker() {
                &["slice", "src/main.rs:1-30"]
            } else {
                argv
            };
            let args: Vec<_> = argv.iter().map(|arg| arg.to_string()).collect();
            if Self::plan_args(args.clone()).is_ok_and(|plan| self.plan_available(&plan)) {
                if let Some(meaning) = crate::backend::exit_one_meaning(&args) {
                    exit1[argv[0]] = json!(meaning);
                }
                examples.push(json!({"argv":args}));
            }
        }
        json!({
            "schemaVersion":1,
            "examples":examples,
            "exit1":exit1,
            "limits":{
                "maxOutputBytesPerStream": MAX_OUTPUT_BYTES,
                "maxTimeoutMs": MAX_TIMEOUT_MS
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_examples_do_not_require_external_providers() {
        let plan = Runtime::plan_args(vec!["true".into()]).unwrap();
        let runtime = Runtime::open_for_plan(None, None, &plan, false).unwrap();
        let empty = runtime.agent_capabilities();
        assert_eq!(empty["examples"], json!([]));
        assert_eq!(empty["exit1"], json!({}));
        let worker = std::env::current_exe().unwrap();
        let view = runtime
            .with_worker(&worker)
            .unwrap()
            .with_fallback()
            .agent_capabilities();
        let names: Vec<_> = view["examples"]
            .as_array()
            .unwrap()
            .iter()
            .map(|example| example["argv"][0].as_str().unwrap())
            .collect();
        #[cfg(windows)]
        assert_eq!(names, ["slice", "diff", "processes"]);
        #[cfg(unix)]
        assert_eq!(names, ["slice", "compact", "diff", "processes"]);
        assert_eq!(view["exit1"], json!({"diff":"different"}));
        assert_eq!(view["examples"][0]["argv"][1], "--batch");
        assert!(view.get("components").is_none());
        assert!(
            !view
                .to_string()
                .contains(&worker.file_name().unwrap().to_string_lossy()[..])
        );
    }
}
