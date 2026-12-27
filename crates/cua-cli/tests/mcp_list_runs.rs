use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

#[test]
fn list_runs_returns_history_in_a_text_block() {
    // Isolate the server's process-global SQLite history from other tests.
    let dir = std::env::temp_dir().join(format!("cua-list-runs-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir_all(dir.join("runs/demo")).unwrap();
    fs::write(
        dir.join("runs/demo/outcome.json"),
        r#"{"task":"demo","outcome":"completed: effect=unchanged","steps":3}"#,
    )
    .unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_cua-hub"))
        .args(["serve", "--tools", "all"])
        .current_dir(&dir)
        .env("HOME", &dir)
        .env("CI", "1")
        .env("CUA_HUB_AUTO_UPDATE", "0")
        .env("CUA_HUB_DB_PATH", ":memory:")
        .env("CUA_MCP_AUDIT_LOG", "audit.jsonl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "list_runs", "arguments": {"root": "runs"}}
    });
    writeln!(server.stdin.take().unwrap(), "{request}").unwrap();
    let output = server.wait_with_output().unwrap();
    let audit = fs::read(dir.join("audit.jsonl")).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(output.status.success());

    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let result = &response["result"];
    assert_eq!(result["isError"], false);
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "text");
    let payload: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    let runs = payload["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["task"], "demo");
    assert_eq!(runs[0]["steps"], 3);
    assert_eq!(runs[0]["outcome"], "completed: effect=unchanged");
    let entry: Value = serde_json::from_slice(&audit).unwrap();
    assert_eq!(entry["effect"], "read_only");
}
