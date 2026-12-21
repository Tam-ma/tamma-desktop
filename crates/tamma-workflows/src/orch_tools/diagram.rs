//! Diagram validation & safe local rendering (`diagram.render`).
//!
//! Validates Mermaid or Graphviz DOT syntax locally, checks an allowlisted local renderer binary
//! (`mmdc` or `dot`) with zero shell invocation (preventing shell injection), and returns either
//! the rendered output (`exit_code: 0`) or a closed refusal (`BINARY_MISSING`, `INVALID_INPUT`,
//! or `COMMAND_FAILED` with the real process exit code).

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::process::Cmd;
use tamma_core::ErrorCode;

use super::schema::{
    coded_error, enum_prop, object_schema, refused_response, str_prop, RefusalCode,
};
use crate::error::Result;
use crate::events::ev;
use crate::service::Workflows;

const MAX_SOURCE_BYTES: usize = 65_536;

const MERMAID_HEADERS: &[&str] = &[
    "graph ",
    "graph\t",
    "flowchart ",
    "flowchart\t",
    "sequenceDiagram",
    "classDiagram",
    "stateDiagram",
    "stateDiagram-v2",
    "erDiagram",
    "gantt",
    "pie",
    "gitGraph",
    "mindmap",
    "timeline",
    "quadrantChart",
    "journey",
    "C4Context",
    "xychart-beta",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagramRenderArgs {
    pub format: String,
    pub source: String,
    #[serde(default)]
    pub output_format: Option<String>,
    #[serde(default)]
    pub renderer: Option<String>,
}

pub fn diagram_render_schema() -> Value {
    object_schema(
        &[
            (
                "format",
                enum_prop(&["mermaid", "dot", "graphviz"], "Input diagram language."),
            ),
            ("source", str_prop("Diagram source text (1-65536 bytes).")),
            (
                "output_format",
                enum_prop(&["svg", "png"], "Output render format (default: svg)."),
            ),
            (
                "renderer",
                enum_prop(
                    &["mmdc", "dot"],
                    "Optional allowlisted local renderer binary name (never a shell command).",
                ),
            ),
        ],
        &["format", "source"],
    )
}

pub fn validate_diagram_args(args: DiagramRenderArgs) -> Result<DiagramRenderArgs> {
    if !matches!(args.format.trim(), "mermaid" | "dot" | "graphviz") {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            "`format` must be mermaid, dot, or graphviz",
        ));
    }
    if args.source.trim().is_empty() || args.source.len() > MAX_SOURCE_BYTES {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("`source` must be 1-{MAX_SOURCE_BYTES} bytes"),
        ));
    }
    if let Some(out) = args.output_format.as_deref().map(str::trim) {
        if !matches!(out, "" | "svg" | "png") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`output_format` must be svg or png",
            ));
        }
    }
    if let Some(r) = args.renderer.as_deref().map(str::trim) {
        if !matches!(r, "" | "mmdc" | "dot") {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "`renderer` must be an allowlisted binary name (`mmdc` or `dot`)",
            ));
        }
    }
    Ok(args)
}

/// Validates Mermaid or DOT source before spawning any renderer.
pub fn validate_diagram_syntax(format: &str, source: &str) -> std::result::Result<(), String> {
    match format {
        "mermaid" => {
            let first = source
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("%%"))
                .ok_or_else(|| "mermaid diagram contains no statements".to_owned())?;
            let valid_header = MERMAID_HEADERS
                .iter()
                .any(|h| first == h.trim() || first.starts_with(h));
            if !valid_header {
                return Err(format!(
                    "unrecognized mermaid diagram header `{}`",
                    first.chars().take(48).collect::<String>()
                ));
            }
            Ok(())
        }
        "dot" | "graphviz" => {
            let trimmed = source.trim();
            let rest = trimmed
                .strip_prefix("strict")
                .map(str::trim_start)
                .unwrap_or(trimmed);
            if !(rest.starts_with("digraph") || rest.starts_with("graph")) {
                return Err("DOT source must start with `graph` or `digraph`".into());
            }
            let mut depth: i32 = 0;
            let mut saw_brace = false;
            for ch in trimmed.chars() {
                match ch {
                    '{' => {
                        saw_brace = true;
                        depth += 1;
                    }
                    '}' => {
                        depth -= 1;
                        if depth < 0 {
                            return Err("unbalanced closing `}` in DOT source".into());
                        }
                    }
                    _ => {}
                }
            }
            if !saw_brace || depth != 0 {
                return Err("DOT source must have balanced `{ ... }` braces".into());
            }
            Ok(())
        }
        other => Err(format!("unsupported format `{other}`")),
    }
}

fn find_on_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn run_diagram_render(
    wf: &Workflows,
    project_id: &str,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: DiagramRenderArgs,
) -> std::result::Result<Value, Value> {
    let format = args.format.trim();
    let output_format = args
        .output_format
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("svg");
    if let Err(msg) = validate_diagram_syntax(format, &args.source) {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::InvalidInput,
            msg,
            Some(json!({"format": format})),
        ));
    }

    let renderer = args
        .renderer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if format == "mermaid" { "mmdc" } else { "dot" });

    let Some(bin_path) = find_on_path(renderer) else {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::BinaryMissing,
            format!("local diagram renderer `{renderer}` is not installed on PATH"),
            Some(json!({
                "format": format,
                "renderer": renderer,
                "exit_code": Value::Null,
            })),
        ));
    };

    if renderer == "dot" {
        let mut cmd = Cmd::new(&bin_path);
        cmd.act_as("shell.run.local")
            .arg(format!("-T{output_format}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                return Err(refused_response(
                    tool,
                    action_id,
                    decision_id,
                    RefusalCode::IoError,
                    format!("failed to start `{renderer}`: {e}"),
                    Some(json!({"renderer": renderer})),
                ));
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(args.source.as_bytes());
        }
        let output = match child.wait_with_output() {
            Ok(o) => o,
            Err(e) => {
                return Err(refused_response(
                    tool,
                    action_id,
                    decision_id,
                    RefusalCode::IoError,
                    format!("failed waiting on `{renderer}`: {e}"),
                    Some(json!({"renderer": renderer})),
                ));
            }
        };
        let exit_code = output.status.code().unwrap_or(-1);
        if !output.status.success() {
            let stderr =
                tamma_core::redact::sanitize(&String::from_utf8_lossy(&output.stderr), 2_000);
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::CommandFailed,
                format!("`{renderer}` exited with status {exit_code}"),
                Some(json!({
                    "format": format,
                    "renderer": renderer,
                    "exit_code": exit_code,
                    "stderr": stderr,
                })),
            ));
        }
        let svg = if output_format == "svg" {
            Some(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            None
        };
        return Ok(json!({
            "format": format,
            "output_format": output_format,
            "renderer": renderer,
            "exit_code": 0,
            "rendered_bytes": output.stdout.len(),
            "svg": svg,
        }));
    }

    // `mmdc` takes input/output files inside an isolated temporary directory.
    let tmp = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::IoError,
                format!("failed to create temp dir for `{renderer}`: {e}"),
                None,
            ));
        }
    };
    let in_file = tmp.path().join("diagram.mmd");
    let out_file = tmp.path().join(format!("diagram.{output_format}"));
    if let Err(e) = std::fs::write(&in_file, args.source.as_bytes()) {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::IoError,
            format!("failed to write temporary diagram file: {e}"),
            None,
        ));
    }
    let _ = wf.tx(|tx| {
        ev(
            "ORC.DIAGRAM.RENDER_STARTED",
            json!({"projectId": project_id, "format": format, "renderer": renderer}),
        )
        .tag("projectId", project_id)
        .emit(tx)
    });
    let output = match Cmd::new(&bin_path)
        .act_as("shell.run.local")
        .arg("-i")
        .arg(&in_file)
        .arg("-o")
        .arg(&out_file)
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::IoError,
                format!("failed to run `{renderer}`: {e}"),
                Some(json!({"renderer": renderer})),
            ));
        }
    };
    let exit_code = output.status.code().unwrap_or(-1);
    if !output.status.success() {
        let stderr = tamma_core::redact::sanitize(&String::from_utf8_lossy(&output.stderr), 2_000);
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::CommandFailed,
            format!("`{renderer}` exited with status {exit_code}"),
            Some(json!({
                "format": format,
                "renderer": renderer,
                "exit_code": exit_code,
                "stderr": stderr,
            })),
        ));
    }
    let bytes = std::fs::read(&out_file).unwrap_or_default();
    let svg = if output_format == "svg" {
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        None
    };
    Ok(json!({
        "format": format,
        "output_format": output_format,
        "renderer": renderer,
        "exit_code": 0,
        "rendered_bytes": bytes.len(),
        "svg": svg,
    }))
}
