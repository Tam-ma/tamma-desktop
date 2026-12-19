//! What Kimi Code's and Antigravity's ACP processes print on stderr before they die. Only the
//! CLI's own refusal sets the account aside or signs it out; what its tools and test runs
//! printed (Jest, Mocha, Vitest, cargo, pytest, Rust asserts, a Node stack) never does.
//!
//! The signed-out samples are real: `kimi` 2.6.3 and `agy` 1.6.1, run with an empty home and
//! no account (the sign-in URL is cut short, the log path scrubbed). Billing wordings no
//! signed-out run can show are the ones the `r9_*` refusal tests already pin.

use super::*;
use tamma_providers::driver::{ProviderError, ReasonCode};

/// `kimi -p` signed out (2.6.3): its version, the lowercase `error:` and the log it wrote.
const KIMI_SIGNED_OUT: &str = "kimi version 2.6.3\n\
error: failed to run prompt: No model configured. Run `kimi` and use /login to sign in, then retry; or set default_model in config.toml.\n\
See log: /home/user/.kimi-code/logs/kimi-code.log\n";

/// `kimi acp` signed out (2.6.3): its only stderr line, an info log. The refusal itself comes
/// over ACP (`Authentication required`), so this line is no sign-in failure of its own.
const KIMI_ACP_INFO_LOG: &str = r#"{"level":"info","msg":"acp: auth readiness probe failed, trying the OAuth summary","error":"no provider configured; complete onboarding via /login or the providers endpoint"}"#;

/// `agy -p` signed out (1.6.1), waiting for a sign-in that never came.
const AGY_SIGNED_OUT: &str = "Authentication required. Please visit the URL to log in:\n\
\x20 https://accounts.google.com/o/oauth2/auth?access_type=offline&prompt=consent\n\
\n\
Waiting for authentication (timeout 60s)...\n\
Or, paste the authorization code here and press Enter:\n\
Error: authentication timed out.\n\
error: authentication failed or timed out\n";

/// Each CLI's refusals, as it prints them, and what Tamma reads them as. Lowercase `error:`
/// counts only in the real sign-in sentences above: no billing refusal was ever seen in it, so
/// the `r9_*` billing wordings are read in the shared `Error:` shape.
fn refusals() -> Vec<(&'static str, DriverKind, &'static str, ReasonCode)> {
    let kimi = || DriverKind::AcpRegistry("kimi-code".into());
    let agy = || DriverKind::Antigravity;
    vec![
        ("kimi signed out", kimi(), KIMI_SIGNED_OUT, ReasonCode::NotSignedIn),
        (
            "kimi signed out, its error line",
            kimi(),
            "error: failed to run prompt: No model configured. Run `kimi` and use /login to sign in, then retry; or set default_model in config.toml.",
            ReasonCode::NotSignedIn,
        ),
        (
            "kimi membership expired",
            kimi(),
            "Error: Your membership has expired. Renew to continue.",
            ReasonCode::SubscriptionUnusable,
        ),
        (
            "kimi payment declined",
            kimi(),
            "Error: Payment was declined.",
            ReasonCode::BillingPastDue,
        ),
        (
            "kimi subscription inactive",
            kimi(),
            "Error: Your subscription is inactive.",
            ReasonCode::SubscriptionUnusable,
        ),
        // The slug the registry's older entry used.
        (
            "kimi (old slug) signed out",
            DriverKind::AcpRegistry("kimi".into()),
            KIMI_SIGNED_OUT,
            ReasonCode::NotSignedIn,
        ),
        ("agy signed out", agy(), AGY_SIGNED_OUT, ReasonCode::NotSignedIn),
        (
            "agy sign-in prompt",
            agy(),
            "Authentication required. Please visit the URL to log in:",
            ReasonCode::NotSignedIn,
        ),
        (
            "agy sign-in timed out",
            agy(),
            "Error: authentication timed out.",
            ReasonCode::NotSignedIn,
        ),
        (
            "agy sign-in failed",
            agy(),
            "error: authentication failed or timed out",
            ReasonCode::NotSignedIn,
        ),
        (
            "agy subscription cancelled",
            agy(),
            "Error: Your Google AI subscription was cancelled.",
            ReasonCode::SubscriptionUnusable,
        ),
        (
            "agy not eligible",
            agy(),
            "Error: Your current account is not eligible for Gemini Code Assist.",
            ReasonCode::SubscriptionUnusable,
        ),
    ]
}

/// Refusals that are the agent's whole stderr, a plain sentence (the `r9_*` wordings): they
/// count alone, never among other output.
fn bare_refusals() -> Vec<(&'static str, DriverKind, &'static str, ReasonCode)> {
    let kimi = || DriverKind::AcpRegistry("kimi-code".into());
    vec![
        (
            "kimi membership expired, bare",
            kimi(),
            "Your membership has expired. Renew to continue.",
            ReasonCode::SubscriptionUnusable,
        ),
        (
            "kimi payment declined, bare",
            kimi(),
            "Payment was declined.",
            ReasonCode::BillingPastDue,
        ),
        (
            "kimi subscription inactive, bare",
            kimi(),
            "Your subscription is inactive.",
            ReasonCode::SubscriptionUnusable,
        ),
        (
            "agy subscription cancelled, bare",
            DriverKind::Antigravity,
            "Your Google AI subscription was cancelled.",
            ReasonCode::SubscriptionUnusable,
        ),
    ]
}

/// A test run's output quoting billing and sign-in words, each piece as a runner prints it.
const TEST_OUTPUT: &[(&str, &str)] = &[
    (
        "jest cross",
        "  \u{2715} shows a banner when payment is past due (4 ms)",
    ),
    (
        "jest cross, unindented",
        "\u{2715} shows a banner when payment is past due",
    ),
    (
        "jest bullet",
        "  \u{25cf} Billing \u{203a} shows a banner when payment is past due",
    ),
    (
        "mocha",
        "  1) Billing\n       shows a banner when payment is past due:\n\n      AssertionError: expected 'Your subscription has expired' to equal 'ok'",
    ),
    (
        "vitest diff",
        "-   \"message\": \"Your payment is past due\",\n+   \"message\": \"ok\",",
    ),
    (
        "rust assert",
        "  left: \"Your subscription has expired\"\n right: \"Your membership has expired\"",
    ),
    (
        "check mark",
        "\u{2713} marks the account as subscription cancelled",
    ),
    (
        "cargo",
        "error: test failed, to rerun pass -p billing --lib",
    ),
    (
        "pytest",
        "E   AssertionError: assert 'Your payment is past due' == 'ok'",
    ),
    (
        "node stack",
        "Error: Your payment is past due\n    at Billing.check (src/billing.js:12:11)\n    at Object.<anonymous> (src/billing.test.js:8:5)",
    ),
    (
        "cargo, quota words",
        "error: test failed: quota module",
    ),
    // Other tools' lowercase `error:` (Review of #904): only the CLI's own sign-in sentences
    // are its errors.
    ("lowercase past due", "error: payment is past due"),
    (
        "lowercase subscription expired",
        "error: your subscription has expired",
    ),
    (
        "git pathspec",
        "error: pathspec 'subscription expired' did not match any file(s) known to git",
    ),
    (
        "gh not logged in",
        "error: you are not logged in to any hosts",
    ),
    (
        "git push auth",
        "error: authentication required to push",
    ),
    (
        "publish token expired",
        "error: failed to publish: token has expired",
    ),
    (
        "lowercase membership expired",
        "error: Your membership has expired. Renew to continue.",
    ),
    // A tool's "Authentication required" is not agy's sign-in prompt.
    (
        "npm registry auth",
        "Authentication required for registry https://registry.npmjs.org/",
    ),
    ("bare auth required", "Authentication required"),
    // Trade-off, pinned: a refusal thrown with its stack is read as code that ran, so a
    // Node CLI that throws on a refusal is no longer set aside on its stderr alone.
    (
        "thrown refusal",
        "Error: Your subscription has expired\n    at Client.request (src/client.js:4:2)",
    ),
    (
        "node stack, sign-in words",
        "Error: authentication timed out.\n    at Session.login (src/session.js:40:9)",
    ),
];

/// One whole test run: every piece of [`TEST_OUTPUT`].
fn test_run() -> String {
    TEST_OUTPUT
        .iter()
        .map(|(_, t)| *t)
        .collect::<Vec<_>>()
        .join("\n")
}

fn ctx_for(f: &Fixture, kind: &DriverKind) -> DriverContext {
    let mut ctx = f.ctx.clone();
    if matches!(kind, DriverKind::AcpRegistry(_)) {
        let bin = f.root.join("kimi-bin");
        std::fs::write(&bin, "").unwrap();
        ctx.instance.config = json!({"binary": bin.to_string_lossy()});
    }
    ctx
}

fn driver_name(kind: &DriverKind) -> String {
    match kind {
        DriverKind::AcpRegistry(slug) => format!("acpRegistry:{slug}"),
        _ => "antigravity".into(),
    }
}

/// The error of a turn whose agent prints `stderr` and exits once the prompt is sent.
fn mid_turn(kind: &DriverKind, stderr: &str) -> ProviderError {
    let f = fixture(&driver_name(kind), json!({}));
    let ctx = ctx_for(&f, kind);
    let launcher = MockLauncher::with_stderr(
        vec![script(|a| {
            acp_handshake(&a, json!({}));
            let new = a.expect("session/new");
            a.reply(&new, json!({"sessionId": "s-1"}));
            a.expect("session/prompt");
        })],
        vec![stderr.to_owned()],
    );
    let driver = acp(kind.clone(), &launcher);
    let e = driver.run_turn(&ctx, &turn("", "hi")).unwrap_err();
    drop(driver);
    launcher.join();
    e
}

/// The error of a turn whose agent prints `stderr` and exits before it opens a session.
fn at_setup(kind: &DriverKind, stderr: &str) -> ProviderError {
    let f = fixture(&driver_name(kind), json!({}));
    let ctx = ctx_for(&f, kind);
    let launcher = MockLauncher::with_stderr(
        vec![script(|a| {
            acp_handshake(&a, json!({}));
            a.expect("session/new");
        })],
        vec![stderr.to_owned()],
    );
    let driver = acp(kind.clone(), &launcher);
    let e = driver.run_turn(&ctx, &turn("", "hi")).unwrap_err();
    drop(driver);
    launcher.join();
    e
}

fn assert_refusal(label: &str, e: &ProviderError, code: ReasonCode) {
    assert_eq!(e.code, Some(code), "{label}");
    assert_eq!(e.kind, ProviderError::refused(code, "").kind, "{label}");
}

fn assert_no_refusal(label: &str, e: &ProviderError) {
    assert_eq!(e.code, None, "{label}");
    // Nothing of the account's at all: not signed out, not set aside, not a spent plan.
    assert!(
        matches!(e.kind, ErrorKind::Unknown | ErrorKind::Unavailable),
        "{label}: {:?}",
        e.kind
    );
}

#[test]
fn kimi_and_agy_refusals_on_stderr_set_the_account_aside() {
    for (label, kind, text, code) in refusals() {
        assert_refusal(label, &mid_turn(&kind, text), code);
        assert_refusal(label, &at_setup(&kind, text), code);
    }
}

#[test]
fn kimi_and_agy_bare_refusals_count_alone() {
    for (label, kind, text, code) in bare_refusals() {
        assert_refusal(label, &mid_turn(&kind, text), code);
        assert_refusal(label, &at_setup(&kind, text), code);
    }
}

#[test]
fn kimi_and_agy_refusals_count_among_a_test_runs_output() {
    let run = test_run();
    for (label, kind, text, code) in refusals() {
        // A refusal is one of the CLI's own error lines, so it still counts when the test
        // run printed before it, after it, or both.
        for stderr in [
            format!("{run}\n{text}"),
            format!("{text}\n{run}"),
            format!("{run}\n{text}\n{run}"),
        ] {
            assert_refusal(label, &mid_turn(&kind, &stderr), code);
        }
    }
}

#[test]
fn a_test_runs_output_on_kimi_or_agy_stderr_is_no_refusal() {
    for kind in [
        DriverKind::AcpRegistry("kimi-code".into()),
        DriverKind::Antigravity,
    ] {
        for (label, text) in TEST_OUTPUT {
            assert_no_refusal(label, &mid_turn(&kind, text));
            assert_no_refusal(label, &at_setup(&kind, text));
        }
        assert_no_refusal("whole test run", &mid_turn(&kind, &test_run()));
    }
}

#[test]
fn kimis_acp_info_log_is_no_sign_in_failure() {
    let kimi = DriverKind::AcpRegistry("kimi-code".into());
    let e = mid_turn(&kimi, KIMI_ACP_INFO_LOG);
    assert_no_refusal("kimi acp info log", &e);
    // The agent died mid-turn and said nothing of its own: it is unavailable, not signed out.
    assert_eq!(e.kind, ErrorKind::Unavailable);
}
