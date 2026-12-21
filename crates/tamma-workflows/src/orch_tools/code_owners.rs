//! Real `CODEOWNERS` parser and file-path matcher (`code.owners`).
//!
//! Searches `.github/CODEOWNERS`, `CODEOWNERS`, and `docs/CODEOWNERS` in standard precedence
//! order (unless an explicit project-relative `codeowners_path` is provided), parses GitHub
//! CODEOWNERS rules with last-match-wins semantics, and rejects escaping paths.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::schema::{
    coded_error, object_schema, refused_response, resolve_safe_relative_path, str_array_prop,
    str_prop, RefusalCode,
};
use crate::error::Result;

const MAX_PATHS: usize = 100;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeOwnersArgs {
    pub paths: Vec<String>,
    #[serde(default)]
    pub codeowners_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeOwnersRule {
    pub line: usize,
    pub pattern: String,
    pub owners: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathOwnerMatch {
    pub path: String,
    pub owners: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

pub fn code_owners_schema() -> Value {
    object_schema(
        &[
            (
                "paths",
                str_array_prop("One or more project-relative file paths (1-100) to match against CODEOWNERS."),
            ),
            (
                "codeowners_path",
                str_prop("Optional project-relative CODEOWNERS file override (defaults to .github/CODEOWNERS, CODEOWNERS, or docs/CODEOWNERS)."),
            ),
        ],
        &["paths"],
    )
}

pub fn validate_code_owners(args: CodeOwnersArgs) -> Result<CodeOwnersArgs> {
    if args.paths.is_empty() || args.paths.len() > MAX_PATHS {
        return Err(coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            format!("`paths` must contain 1-{MAX_PATHS} file paths"),
        ));
    }
    for p in &args.paths {
        let trimmed = p.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(coded_error(
                RefusalCode::InvalidArguments,
                ErrorCode::InvalidParams,
                "every entry in `paths` must be a non-empty relative path",
            ));
        }
    }
    Ok(args)
}

pub fn run_code_owners(
    project_root: Option<&Path>,
    tool: &str,
    action_id: &str,
    decision_id: &str,
    args: CodeOwnersArgs,
) -> std::result::Result<Value, Value> {
    let Some(root) = project_root else {
        return Err(refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::NotFound,
            "no project folder is registered for this project",
            None,
        ));
    };

    // Validate all requested target paths against path traversal before reading.
    let mut normalized_paths = Vec::with_capacity(args.paths.len());
    for raw in &args.paths {
        let trimmed = raw.trim();
        let p = Path::new(trimmed);
        if p.is_absolute()
            || p.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::PathTraversal,
                format!("path `{trimmed}` must be relative to the project root"),
                None,
            ));
        }
        let clean = trimmed
            .trim_start_matches("./")
            .trim_start_matches('/')
            .replace('\\', "/");
        normalized_paths.push(clean);
    }

    let (label, file_path): (String, PathBuf) = if let Some(rel) = args.codeowners_path.as_deref() {
        let resolved = resolve_safe_relative_path(root, rel).map_err(|(code, msg)| {
            refused_response(tool, action_id, decision_id, code, msg, None)
        })?;
        if !resolved.is_file() {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::NotFound,
                format!("CODEOWNERS file `{rel}` not found"),
                None,
            ));
        }
        (rel.trim().to_owned(), resolved)
    } else {
        let Some(found) = find_codeowners(root) else {
            return Err(refused_response(
                tool,
                action_id,
                decision_id,
                RefusalCode::NotFound,
                "no CODEOWNERS file found at .github/CODEOWNERS, CODEOWNERS, or docs/CODEOWNERS",
                None,
            ));
        };
        found
    };

    let content = std::fs::read_to_string(&file_path).map_err(|e| {
        refused_response(
            tool,
            action_id,
            decision_id,
            RefusalCode::IoError,
            format!("failed to read `{label}`: {e}"),
            None,
        )
    })?;
    let rules = parse_codeowners(&content);
    let matches: Vec<PathOwnerMatch> = normalized_paths
        .iter()
        .map(|p| match_path(&rules, p))
        .collect();

    Ok(json!({
        "codeowners_file": label,
        "rule_count": rules.len(),
        "matches": matches,
    }))
}

fn find_codeowners(root: &Path) -> Option<(String, PathBuf)> {
    for rel in [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"] {
        let path = root.join(rel);
        if path.is_file() {
            return Some((rel.to_owned(), path));
        }
    }
    None
}

/// Parses a GitHub-format `CODEOWNERS` file into ordered rules.
pub fn parse_codeowners(content: &str) -> Vec<CodeOwnersRule> {
    let mut rules = Vec::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // GitLab section headers like `[Section]` are skipped gracefully.
        if line.starts_with('[') && line.ends_with(']') {
            continue;
        }
        let tokens = split_codeowners_line(line);
        let Some((pattern, rest)) = tokens.split_first() else {
            continue;
        };
        let mut owners = Vec::new();
        for tok in rest {
            if tok.starts_with('#') {
                break;
            }
            owners.push((*tok).to_owned());
        }
        rules.push(CodeOwnersRule {
            line: idx + 1,
            pattern: pattern.clone(),
            owners,
        });
    }
    rules
}

fn split_codeowners_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if next == ' ' {
                    cur.push(' ');
                    chars.next();
                    continue;
                }
            }
            cur.push(c);
        } else if c.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Matches a single normalized repo-relative path against parsed rules (last match wins).
pub fn match_path(rules: &[CodeOwnersRule], path: &str) -> PathOwnerMatch {
    let normalized = path.trim_start_matches('/');
    let mut winner: Option<&CodeOwnersRule> = None;
    for rule in rules {
        if pattern_matches(&rule.pattern, normalized) {
            winner = Some(rule);
        }
    }
    match winner {
        Some(r) => PathOwnerMatch {
            path: normalized.to_owned(),
            owners: r.owners.clone(),
            matched_pattern: Some(r.pattern.clone()),
            line: Some(r.line),
        },
        None => PathOwnerMatch {
            path: normalized.to_owned(),
            owners: Vec::new(),
            matched_pattern: None,
            line: None,
        },
    }
}

/// GitHub CODEOWNERS / gitignore-style pattern matching.
pub fn pattern_matches(pattern: &str, path: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let anchored = pattern.starts_with('/');
    let dir_only = pattern.ends_with('/');
    let pat = pattern.trim_start_matches('/').trim_end_matches('/');
    if pat.is_empty() {
        return true;
    }

    if dir_only {
        if anchored || pat.contains('/') {
            // Must match a directory prefix from repo root.
            if let Some(rest) = path.strip_prefix(pat) {
                return rest.starts_with('/');
            }
            return glob_match(&format!("{pat}/**"), path);
        }
        // Unanchored directory name matches any directory segment in the path.
        let segments: Vec<&str> = path.split('/').collect();
        if segments.len() < 2 {
            return false;
        }
        return segments[..segments.len() - 1]
            .iter()
            .any(|seg| glob_match_segment(pat, seg));
    }

    if anchored {
        return glob_match(pat, path) || glob_match(&format!("{pat}/**"), path);
    }

    if pat.contains('/') {
        return glob_match(pat, path) || glob_match(&format!("{pat}/**"), path);
    }

    // No slash and not anchored: matches basename anywhere in the repo.
    let basename = path.rsplit('/').next().unwrap_or(path);
    glob_match_segment(pat, basename)
}

fn glob_match_segment(pat: &str, text: &str) -> bool {
    glob_chars(
        &pat.chars().collect::<Vec<_>>(),
        &text.chars().collect::<Vec<_>>(),
        false,
    )
}

fn glob_match(pat: &str, path: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = path.chars().collect();
    glob_chars(&p, &t, true)
}

fn glob_chars(pat: &[char], text: &[char], path_mode: bool) -> bool {
    let (plen, tlen) = (pat.len(), text.len());
    let mut dp = vec![vec![false; tlen + 1]; plen + 1];
    dp[0][0] = true;
    for i in 1..=plen {
        if pat[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        } else if path_mode && i >= 3 && pat[i - 3] == '*' && pat[i - 2] == '*' && pat[i - 1] == '/'
        {
            dp[i][0] = dp[i - 3][0];
        }
    }
    for i in 1..=plen {
        let is_double_star = path_mode && i >= 2 && pat[i - 2] == '*' && pat[i - 1] == '*';
        for j in 1..=tlen {
            if is_double_star {
                // `**` matches zero or more of any char including `/`.
                dp[i][j] = dp[i - 2][j] || dp[i][j - 1];
            } else if path_mode
                && i >= 3
                && pat[i - 3] == '*'
                && pat[i - 2] == '*'
                && pat[i - 1] == '/'
            {
                // `**/` can match zero path segments or consume up to a `/`.
                dp[i][j] = dp[i - 3][j] || (text[j - 1] == '/' && dp[i - 1][j - 1]);
            } else if pat[i - 1] == '*' {
                if path_mode && text[j - 1] == '/' {
                    dp[i][j] = dp[i - 1][j];
                } else {
                    dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
                }
            } else if pat[i - 1] == '?' {
                if !path_mode || text[j - 1] != '/' {
                    dp[i][j] = dp[i - 1][j - 1];
                }
            } else if pat[i - 1] == text[j - 1] {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[plen][tlen]
}
