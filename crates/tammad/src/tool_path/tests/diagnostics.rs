use super::*;
use std::io::{Read, Seek};
use tamma_core::tool_path::{LoginShell, ToolPath};

#[test]
fn a_changed_tool_path_is_logged_once_across_repeated_refreshes() {
    let mut output = tempfile::tempfile().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_env_filter("tammad::tool_path=info")
        .with_writer(std::sync::Mutex::new(output.try_clone().unwrap()))
        .finish();
    let mut refresh = Refreshed {
        path: ToolPath {
            entries: vec![PathBuf::from("fixture-tools")],
            login_shell: LoginShell::Skipped,
        },
        fresh: true,
        changed: true,
    };
    tracing::subscriber::with_default(subscriber, || {
        log_refresh(&refresh);
        refresh.changed = false;
        log_refresh(&refresh);
    });
    output.rewind().unwrap();
    let mut diagnostic = String::new();
    output.read_to_string(&mut diagnostic).unwrap();
    // Parsing the whole stream as one JSON object also detects a duplicate record.
    let record: Value = serde_json::from_str(&diagnostic).unwrap();
    assert_eq!(record["fields"]["message"], "tool PATH resolved");
    assert_eq!(record["fields"]["path"], "fixture-tools");
    assert_eq!(record["fields"]["login_shell"], "skipped");
}
