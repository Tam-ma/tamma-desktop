//! What a person is told when a CLI's `--version` fails: the exit code and the CLI's own
//! reason, so a broken install (for example an npm install that skipped Codex's native
//! package) says what to do instead of only "exited with 1". The daemon's check and Desktop's
//! own use it.

/// How much of the CLI's reason is shown.
const REASON_BUDGET: usize = 240;

/// The detail for a `--version` that ran to the end and failed (a timeout is reported apart).
pub fn failure_detail(code: Option<i32>, stdout: &str, stderr: &str) -> String {
    let how = match code {
        Some(c) => format!("`--version` failed (exit code {c})"),
        None => "`--version` was stopped before it finished".to_owned(),
    };
    match reason(stdout, stderr) {
        Some(r) => format!("{how}: {r}"),
        None => format!("{how}."),
    }
}

/// The line that says why: the first error line (`Error: …`, `TypeError: …`, `error: …`,
/// `fatal: …`) on stderr, then stdout; otherwise the first line of stderr, then of stdout.
/// Node prints an uncaught error after the file and code it came from, so the first line
/// alone is often a path.
fn reason(stdout: &str, stderr: &str) -> Option<String> {
    let lines = || {
        stderr
            .lines()
            .chain(stdout.lines())
            .map(str::trim)
            .filter(|l| !l.is_empty())
    };
    let line = lines()
        .find(|l| is_error_line(l))
        .or_else(|| lines().next())?;
    let clean =
        crate::redact::sanitize(&crate::redact::strip_control_and_bidi(line), REASON_BUDGET);
    let clean = clean.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

fn is_error_line(line: &str) -> bool {
    let Some((head, _)) = line.split_once(':') else {
        return false;
    };
    let head = head.trim().to_ascii_lowercase();
    !head.contains(char::is_whitespace) && (head.ends_with("error") || head == "fatal")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Node's report of Codex's launcher when npm skipped its native package: the reason is
    /// the `Error:` line, not the file path printed first.
    #[test]
    fn a_node_error_shows_its_message() {
        let stderr = "file:///C:/Users/me/AppData/Roaming/npm/node_modules/@openai/codex/bin/codex.js:108\n  throw new Error(\n        ^\n\nError: Missing optional dependency @openai/codex-win32-x64. Reinstall Codex: npm install -g @openai/codex@latest\n    at findCodexExecutable (file:///C:/x/codex.js:108:9)\n\nNode.js v22.24.0\n";
        assert_eq!(
            failure_detail(Some(1), "", stderr),
            "`--version` failed (exit code 1): Error: Missing optional dependency @openai/codex-win32-x64. Reinstall Codex: npm install -g @openai/codex@latest"
        );
    }

    #[test]
    fn other_error_shapes_and_plain_output() {
        assert_eq!(
            failure_detail(
                Some(2),
                "",
                "warning: x\nerror: unexpected argument '--version'\n"
            ),
            "`--version` failed (exit code 2): error: unexpected argument '--version'"
        );
        assert_eq!(
            failure_detail(Some(1), "", "TypeError: x is not a function\n"),
            "`--version` failed (exit code 1): TypeError: x is not a function"
        );
        // No error line: the first line is said, stderr before stdout.
        assert_eq!(
            failure_detail(Some(19), "release\n", ""),
            "`--version` failed (exit code 19): release"
        );
        assert_eq!(
            failure_detail(Some(3), "out\n", "\n  why\n"),
            "`--version` failed (exit code 3): why"
        );
        // A line with a space before its colon is not an error line.
        assert_eq!(
            failure_detail(Some(1), "", "see here: an Error\nlater\n"),
            "`--version` failed (exit code 1): see here: an Error"
        );
    }

    #[test]
    fn silence_or_no_code_is_said_plainly() {
        assert_eq!(
            failure_detail(Some(1), "", " \n"),
            "`--version` failed (exit code 1)."
        );
        assert_eq!(
            failure_detail(None, "", ""),
            "`--version` was stopped before it finished."
        );
    }

    /// A CLI that echoes a credential in its error never puts it in the detail a person sees.
    #[test]
    fn a_secret_in_the_clis_error_is_redacted() {
        // Built at run time, so no token-shaped literal is in the source.
        let token = format!("ghp_{}", "x1".repeat(18));
        let stderr = format!("Error: authentication failed for token {token}\n");
        let detail = failure_detail(Some(1), "", &stderr);
        assert!(!detail.contains(&token), "{detail}");
        assert!(!detail.contains("x1x1x1"), "{detail}");
        assert!(
            detail.starts_with("`--version` failed (exit code 1): Error: authentication failed"),
            "{detail}"
        );
    }

    /// The reason is one bounded line, with control characters removed.
    #[test]
    fn the_reason_is_bounded_and_clean() {
        let long = format!("Error: {}\n", "x".repeat(1000));
        let detail = failure_detail(Some(1), "", &long);
        assert!(detail.len() < 300, "{detail}");
        let detail = failure_detail(Some(1), "", "Error: bad \u{1b}[31mred\u{202e}\n");
        assert!(
            !detail.contains('\u{1b}') && !detail.contains('\u{202e}'),
            "{detail}"
        );
    }
}
