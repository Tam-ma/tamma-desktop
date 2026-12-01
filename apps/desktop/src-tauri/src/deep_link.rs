//! `tamma://` deep-link validation (D5-1 AC8, D1-5 AC7–8).
//!
//! Deep links are *route requests*, never commands. Every URL is parsed against
//! a closed schema: unknown routes/params, duplicates, oversized values,
//! embedded credentials, ports, fragments and secret-looking values are
//! rejected before anything reaches the webview. External `new` links only
//! prefill a Composer draft and always require user confirmation.

use serde::Serialize;
use std::collections::BTreeSet;
use url::Url;

pub const SCHEME: &str = "tamma";
pub const MAX_URL_LEN: usize = 2048;
pub const MAX_PROMPT_CHARS: usize = 4000;
pub const MAX_ID_LEN: usize = 128;
pub const MAX_SOURCE_LEN: usize = 64;
pub const AUTONOMY_MIN: u8 = 0;
pub const AUTONOMY_MAX: u8 = 100;

/// Prefill for an externally requested new workflow. Never auto-executed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewWorkflowPrefill {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowView {
    Thread,
    Pr,
}

/// Canvas mode requested by a live handoff (`tamma://workflow/<id>?tab=<mode>`, D1-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTab {
    Thread,
    Pr,
    Diff,
    Lawh,
    Terminal,
}

impl WorkflowTab {
    fn parse(v: &str) -> Result<Self, DeepLinkError> {
        match v {
            "thread" => Ok(Self::Thread),
            "pr" => Ok(Self::Pr),
            "diff" => Ok(Self::Diff),
            "lawh" => Ok(Self::Lawh),
            "terminal" => Ok(Self::Terminal),
            _ => Err(DeepLinkError::InvalidValue(
                "tab",
                "must be thread, pr, diff, lawh or terminal",
            )),
        }
    }
}

/// Largest accepted handoff cursor: JavaScript-safe integers only, so the webview never
/// rounds a sequence number.
pub const MAX_CURSOR: u64 = (1 << 53) - 1;

fn parse_cursor(v: &str) -> Result<u64, DeepLinkError> {
    if v.is_empty() || v.len() > 16 || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DeepLinkError::InvalidValue(
            "cursor",
            "must be a sequence number",
        ));
    }
    v.parse::<u64>()
        .ok()
        .filter(|c| *c <= MAX_CURSOR)
        .ok_or(DeepLinkError::InvalidValue("cursor", "is out of range"))
}

/// The closed set of routes a `tamma://` URL may request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "route",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum DeepLinkRoute {
    New {
        prefill: NewWorkflowPrefill,
    },
    Workflow {
        workflow_id: String,
        view: WorkflowView,
        /// Last sequence the handing-off surface rendered; Desktop resumes after it.
        #[serde(skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
        /// Canvas mode to focus.
        #[serde(skip_serializing_if = "Option::is_none")]
        tab: Option<WorkflowTab>,
    },
    Inbox {
        #[serde(skip_serializing_if = "Option::is_none")]
        decision_id: Option<String>,
    },
    Decision {
        decision_id: String,
    },
    Pair {
        session_id: String,
    },
    Settings,
}

impl DeepLinkRoute {
    /// External input that could start work must be confirmed by the user.
    pub fn requires_confirmation(&self) -> bool {
        matches!(self, DeepLinkRoute::New { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkError {
    TooLong,
    Malformed,
    WrongScheme,
    EmbeddedCredentials,
    PortNotAllowed,
    FragmentNotAllowed,
    UnknownRoute(String),
    UnexpectedPath,
    UnknownParam(String),
    DuplicateParam(String),
    InvalidId(&'static str),
    InvalidValue(&'static str, &'static str),
    SecretLikeValue(&'static str),
}

impl DeepLinkError {
    pub fn code(&self) -> &'static str {
        match self {
            DeepLinkError::TooLong => "DEEPLINK.TOO_LONG",
            DeepLinkError::Malformed => "DEEPLINK.MALFORMED",
            DeepLinkError::WrongScheme => "DEEPLINK.WRONG_SCHEME",
            DeepLinkError::EmbeddedCredentials => "DEEPLINK.EMBEDDED_CREDENTIALS",
            DeepLinkError::PortNotAllowed => "DEEPLINK.PORT_NOT_ALLOWED",
            DeepLinkError::FragmentNotAllowed => "DEEPLINK.FRAGMENT_NOT_ALLOWED",
            DeepLinkError::UnknownRoute(_) => "DEEPLINK.UNKNOWN_ROUTE",
            DeepLinkError::UnexpectedPath => "DEEPLINK.UNEXPECTED_PATH",
            DeepLinkError::UnknownParam(_) => "DEEPLINK.UNKNOWN_PARAM",
            DeepLinkError::DuplicateParam(_) => "DEEPLINK.DUPLICATE_PARAM",
            DeepLinkError::InvalidId(_) => "DEEPLINK.INVALID_ID",
            DeepLinkError::InvalidValue(_, _) => "DEEPLINK.INVALID_VALUE",
            DeepLinkError::SecretLikeValue(_) => "DEEPLINK.SECRET_LIKE_VALUE",
        }
    }
}

impl std::fmt::Display for DeepLinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never echo the raw URL or parameter values back: they may carry secrets.
        match self {
            DeepLinkError::TooLong => write!(f, "deep link exceeds {MAX_URL_LEN} bytes"),
            DeepLinkError::Malformed => write!(f, "deep link is not a valid URL"),
            DeepLinkError::WrongScheme => write!(f, "only {SCHEME}:// links are accepted"),
            DeepLinkError::EmbeddedCredentials => write!(f, "deep links may not embed credentials"),
            DeepLinkError::PortNotAllowed => write!(f, "deep links may not specify a port"),
            DeepLinkError::FragmentNotAllowed => write!(f, "deep links may not carry a fragment"),
            DeepLinkError::UnknownRoute(r) => write!(f, "unknown route '{}'", truncate(r, 32)),
            DeepLinkError::UnexpectedPath => write!(f, "route does not accept this path"),
            DeepLinkError::UnknownParam(p) => write!(f, "unknown parameter '{}'", truncate(p, 32)),
            DeepLinkError::DuplicateParam(p) => {
                write!(f, "parameter '{}' given twice", truncate(p, 32))
            }
            DeepLinkError::InvalidId(p) => write!(f, "'{p}' is not a valid identifier"),
            DeepLinkError::InvalidValue(p, why) => write!(f, "'{p}' is invalid: {why}"),
            DeepLinkError::SecretLikeValue(p) => {
                write!(
                    f,
                    "'{p}' looks like a credential; secrets are prohibited in links"
                )
            }
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Opaque route identifiers: `[A-Za-z0-9][A-Za-z0-9._-]{0,127}`, no `..`.
pub fn is_valid_id(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    s.len() <= MAX_ID_LEN
        && first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !s.contains("..")
}

/// Well-known credential prefixes. Assembled from parts so this source file
/// never itself contains a token-shaped literal that secret scanners flag.
fn secret_prefixes() -> [String; 7] {
    [
        ["sk", "-ant-"].concat(),
        ["sk", "-proj-"].concat(),
        ["gh", "p_"].concat(),
        ["gh", "o_"].concat(),
        ["github", "_pat_"].concat(),
        ["lin", "_api_"].concat(),
        ["xox", "b-"].concat(),
    ]
}

pub fn looks_secret(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    secret_prefixes().iter().any(|p| lower.contains(p.as_str()))
        || lower.contains("-----begin")
        || lower.contains("password=")
        || lower.contains("bearer ")
}

fn id_param(name: &'static str, value: &str) -> Result<String, DeepLinkError> {
    if looks_secret(value) {
        return Err(DeepLinkError::SecretLikeValue(name));
    }
    if !is_valid_id(value) {
        return Err(DeepLinkError::InvalidId(name));
    }
    Ok(value.to_owned())
}

struct Params {
    pairs: Vec<(String, String)>,
}

impl Params {
    fn parse(url: &Url, allowed: &[&str]) -> Result<Self, DeepLinkError> {
        let mut seen = BTreeSet::new();
        let mut pairs = Vec::new();
        for (k, v) in url.query_pairs() {
            if !allowed.contains(&k.as_ref()) {
                return Err(DeepLinkError::UnknownParam(k.into_owned()));
            }
            if !seen.insert(k.to_string()) {
                return Err(DeepLinkError::DuplicateParam(k.into_owned()));
            }
            pairs.push((k.into_owned(), v.into_owned()));
        }
        Ok(Self { pairs })
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

fn path_segments(url: &Url) -> Vec<String> {
    url.path()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn no_path(url: &Url) -> Result<(), DeepLinkError> {
    if path_segments(url).is_empty() {
        Ok(())
    } else {
        Err(DeepLinkError::UnexpectedPath)
    }
}

fn parse_prompt(value: &str) -> Result<String, DeepLinkError> {
    if value.chars().count() > MAX_PROMPT_CHARS {
        return Err(DeepLinkError::InvalidValue("prompt", "too long"));
    }
    if value
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(DeepLinkError::InvalidValue(
            "prompt",
            "contains control characters",
        ));
    }
    if looks_secret(value) {
        return Err(DeepLinkError::SecretLikeValue("prompt"));
    }
    Ok(value.to_owned())
}

fn parse_new(url: &Url) -> Result<DeepLinkRoute, DeepLinkError> {
    no_path(url)?;
    let p = Params::parse(
        url,
        &[
            "repo", "issue", "workflow", "prompt", "provider", "autonomy", "source",
        ],
    )?;
    let mut prefill = NewWorkflowPrefill::default();
    if let Some(v) = p.get("repo") {
        prefill.repo = Some(id_param("repo", v)?);
    }
    if let Some(v) = p.get("issue") {
        prefill.issue = Some(id_param("issue", v)?);
    }
    if let Some(v) = p.get("workflow") {
        prefill.workflow = Some(id_param("workflow", v)?);
    }
    if let Some(v) = p.get("provider") {
        prefill.provider = Some(id_param("provider", v)?);
    }
    if let Some(v) = p.get("prompt") {
        prefill.prompt = Some(parse_prompt(v)?);
    }
    if let Some(v) = p.get("autonomy") {
        let n: u8 = v
            .parse()
            .map_err(|_| DeepLinkError::InvalidValue("autonomy", "must be an integer"))?;
        if !(AUTONOMY_MIN..=AUTONOMY_MAX).contains(&n) {
            return Err(DeepLinkError::InvalidValue(
                "autonomy",
                "must be within 0-100",
            ));
        }
        prefill.autonomy = Some(n);
    }
    if let Some(v) = p.get("source") {
        let ok = !v.is_empty()
            && v.len() <= MAX_SOURCE_LEN
            && v.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'));
        if !ok {
            return Err(DeepLinkError::InvalidValue(
                "source",
                "must be a short plain label",
            ));
        }
        prefill.source = Some(v.to_owned());
    }
    Ok(DeepLinkRoute::New { prefill })
}

/// Parse and validate a `tamma://` URL into a [`DeepLinkRoute`].
pub fn parse(raw: &str) -> Result<DeepLinkRoute, DeepLinkError> {
    if raw.len() > MAX_URL_LEN {
        return Err(DeepLinkError::TooLong);
    }
    let url = Url::parse(raw.trim()).map_err(|_| DeepLinkError::Malformed)?;
    if url.scheme() != SCHEME {
        return Err(DeepLinkError::WrongScheme);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(DeepLinkError::EmbeddedCredentials);
    }
    if url.port().is_some() {
        return Err(DeepLinkError::PortNotAllowed);
    }
    if url.fragment().is_some() {
        return Err(DeepLinkError::FragmentNotAllowed);
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    match host.as_str() {
        "new" => parse_new(&url),
        "workflow" => {
            let p = Params::parse(&url, &["cursor", "tab"])?;
            let segs = path_segments(&url);
            let (id, mut view) = match segs.as_slice() {
                [id] => (id, WorkflowView::Thread),
                [id, v] if v == "pr" => (id, WorkflowView::Pr),
                _ => return Err(DeepLinkError::UnexpectedPath),
            };
            let cursor = p.get("cursor").map(parse_cursor).transpose()?;
            let tab = p.get("tab").map(WorkflowTab::parse).transpose()?;
            if tab == Some(WorkflowTab::Pr) {
                view = WorkflowView::Pr;
            }
            Ok(DeepLinkRoute::Workflow {
                workflow_id: id_param("workflow", id)?,
                view,
                cursor,
                tab,
            })
        }
        "inbox" => {
            no_path(&url)?;
            let p = Params::parse(&url, &["decision"])?;
            let decision_id = p
                .get("decision")
                .map(|v| id_param("decision", v))
                .transpose()?;
            Ok(DeepLinkRoute::Inbox { decision_id })
        }
        "decision" => {
            Params::parse(&url, &[])?;
            match path_segments(&url).as_slice() {
                [id] => Ok(DeepLinkRoute::Decision {
                    decision_id: id_param("decision", id)?,
                }),
                _ => Err(DeepLinkError::UnexpectedPath),
            }
        }
        "pair" => {
            no_path(&url)?;
            let p = Params::parse(&url, &["session"])?;
            let session = p
                .get("session")
                .ok_or(DeepLinkError::InvalidValue("session", "is required"))?;
            Ok(DeepLinkRoute::Pair {
                session_id: id_param("session", session)?,
            })
        }
        "settings" => {
            no_path(&url)?;
            Params::parse(&url, &[])?;
            Ok(DeepLinkRoute::Settings)
        }
        other => Err(DeepLinkError::UnknownRoute(other.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workflow_routes() {
        assert_eq!(
            parse("tamma://workflow/wf-8f2").unwrap(),
            DeepLinkRoute::Workflow {
                workflow_id: "wf-8f2".into(),
                view: WorkflowView::Thread,
                cursor: None,
                tab: None,
            }
        );
        assert_eq!(
            parse("tamma://workflow/wf-8f2/pr").unwrap(),
            DeepLinkRoute::Workflow {
                workflow_id: "wf-8f2".into(),
                view: WorkflowView::Pr,
                cursor: None,
                tab: None,
            }
        );
        assert_eq!(
            parse("tamma://workflow/wf/other"),
            Err(DeepLinkError::UnexpectedPath)
        );
    }

    #[test]
    fn parses_live_handoff_routes() {
        assert_eq!(
            parse("tamma://workflow/wf-1?cursor=42&tab=diff").unwrap(),
            DeepLinkRoute::Workflow {
                workflow_id: "wf-1".into(),
                view: WorkflowView::Thread,
                cursor: Some(42),
                tab: Some(WorkflowTab::Diff),
            }
        );
        assert_eq!(
            parse("tamma://workflow/wf-1?tab=pr&cursor=0").unwrap(),
            DeepLinkRoute::Workflow {
                workflow_id: "wf-1".into(),
                view: WorkflowView::Pr,
                cursor: Some(0),
                tab: Some(WorkflowTab::Pr),
            }
        );
        let json =
            serde_json::to_value(parse("tamma://workflow/wf-1?cursor=7&tab=terminal").unwrap())
                .unwrap();
        assert_eq!(json["cursor"], 7);
        assert_eq!(json["tab"], "terminal");
        for bad in [
            "tamma://workflow/wf-1?cursor=-1",
            "tamma://workflow/wf-1?cursor=1e3",
            "tamma://workflow/wf-1?cursor=",
            "tamma://workflow/wf-1?cursor=9007199254740992",
            "tamma://workflow/wf-1?tab=settings",
            "tamma://workflow/wf-1?cursor=1&cursor=2",
            "tamma://workflow/wf-1?cursor=1&run=rm",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse("tamma://workflow/wf-1?cursor=9007199254740991").is_ok());
    }

    #[test]
    fn parses_inbox_decision_settings_and_pair() {
        assert_eq!(
            parse("tamma://inbox").unwrap(),
            DeepLinkRoute::Inbox { decision_id: None }
        );
        assert_eq!(
            parse("tamma://inbox?decision=d-12").unwrap(),
            DeepLinkRoute::Inbox {
                decision_id: Some("d-12".into())
            }
        );
        assert_eq!(
            parse("tamma://decision/d-9").unwrap(),
            DeepLinkRoute::Decision {
                decision_id: "d-9".into()
            }
        );
        assert_eq!(parse("tamma://settings").unwrap(), DeepLinkRoute::Settings);
        assert_eq!(
            parse("tamma://pair?session=ps_01").unwrap(),
            DeepLinkRoute::Pair {
                session_id: "ps_01".into()
            }
        );
        assert!(matches!(
            parse("tamma://pair"),
            Err(DeepLinkError::InvalidValue("session", _))
        ));
    }

    #[test]
    fn new_route_prefills_and_requires_confirmation() {
        let route = parse(
            "tamma://new?repo=tamma-desktop&prompt=fix%20the%20flaky%20test&autonomy=80&source=cli",
        )
        .unwrap();
        let DeepLinkRoute::New { prefill } = &route else {
            panic!("expected new route");
        };
        assert_eq!(prefill.repo.as_deref(), Some("tamma-desktop"));
        assert_eq!(prefill.prompt.as_deref(), Some("fix the flaky test"));
        assert_eq!(prefill.autonomy, Some(80));
        assert!(route.requires_confirmation());
        assert!(!parse("tamma://inbox").unwrap().requires_confirmation());
    }

    #[test]
    fn rejects_out_of_range_autonomy() {
        let DeepLinkRoute::New { prefill } = parse("tamma://new?autonomy=0").unwrap() else {
            panic!("expected new route");
        };
        assert_eq!(prefill.autonomy, Some(0));
        for bad in ["101", "-1", "eighty"] {
            assert!(
                matches!(
                    parse(&format!("tamma://new?autonomy={bad}")),
                    Err(DeepLinkError::InvalidValue("autonomy", _))
                ),
                "autonomy={bad} must be rejected"
            );
        }
    }

    #[test]
    fn rejects_structural_attacks() {
        assert_eq!(
            parse("https://evil.example/workflow/x"),
            Err(DeepLinkError::WrongScheme)
        );
        assert_eq!(
            parse("tamma://user:pw@workflow/x"),
            Err(DeepLinkError::EmbeddedCredentials)
        );
        assert_eq!(
            parse("tamma://workflow:8080/x"),
            Err(DeepLinkError::PortNotAllowed)
        );
        assert_eq!(
            parse("tamma://inbox#frag"),
            Err(DeepLinkError::FragmentNotAllowed)
        );
        assert_eq!(
            parse("tamma://shell/rm"),
            Err(DeepLinkError::UnknownRoute("shell".into()))
        );
        assert_eq!(
            parse("tamma://new?autoApprove=true"),
            Err(DeepLinkError::UnknownParam("autoApprove".into()))
        );
        assert_eq!(
            parse("tamma://inbox?decision=a&decision=b"),
            Err(DeepLinkError::DuplicateParam("decision".into()))
        );
        assert_eq!(parse("not a url"), Err(DeepLinkError::Malformed));
        let long = format!("tamma://new?prompt={}", "a".repeat(MAX_URL_LEN));
        assert_eq!(parse(&long), Err(DeepLinkError::TooLong));
    }

    #[test]
    fn rejects_path_traversal_and_bad_ids() {
        assert_eq!(
            parse("tamma://workflow/..%2F..%2Fetc"),
            Err(DeepLinkError::InvalidId("workflow"))
        );
        assert_eq!(
            parse("tamma://new?repo=..%2Fhome"),
            Err(DeepLinkError::InvalidId("repo"))
        );
        assert!(!is_valid_id(""));
        assert!(!is_valid_id("-leading"));
        assert!(!is_valid_id(&"a".repeat(MAX_ID_LEN + 1)));
        assert!(is_valid_id("wf-8f2.v2_x"));
    }

    #[test]
    fn rejects_secret_like_values() {
        let token = ["sk", "-ant-", "abc123"].concat();
        assert_eq!(
            parse(&format!("tamma://new?prompt=use%20{token}")),
            Err(DeepLinkError::SecretLikeValue("prompt"))
        );
        let gh = ["gh", "p_", "0123456789abcdef"].concat();
        assert_eq!(
            parse(&format!("tamma://workflow/{gh}")),
            Err(DeepLinkError::SecretLikeValue("workflow"))
        );
    }

    #[test]
    fn rejects_control_chars_in_prompt() {
        assert!(matches!(
            parse("tamma://new?prompt=hi%07there"),
            Err(DeepLinkError::InvalidValue("prompt", _))
        ));
        assert!(parse("tamma://new?prompt=line1%0Aline2").is_ok());
    }

    #[test]
    fn errors_never_echo_values() {
        let token = ["sk", "-ant-", "SECRETVALUE"].concat();
        let err = parse(&format!("tamma://new?prompt={token}")).unwrap_err();
        assert!(!err.to_string().contains("SECRETVALUE"));
    }

    #[test]
    fn route_serializes_with_tag_and_camel_case_fields() {
        let json = serde_json::to_value(parse("tamma://inbox?decision=d-1").unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "route": "inbox", "decisionId": "d-1" })
        );
        let json = serde_json::to_value(parse("tamma://workflow/wf-1/pr").unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "route": "workflow", "workflowId": "wf-1", "view": "pr" })
        );
    }
}
