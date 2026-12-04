//! The reviewed table of secret formats and the hosts each one belongs to.
//!
//! Compiled in; never read from disk, the environment, a project or a worktree. A change here
//! is a change to what Tamma lets a command send without asking, so it is reviewed like the
//! action matrix. Each row: a closed id (it is the `secret_kind` events carry), a pattern for
//! the value, and the hosts the value is meant for. A host that starts with `.` is a suffix
//! (for example, `.slack.com` covers its workspace hosts). Cloud hosts are listed individually.

use regex::Regex;
use std::sync::OnceLock;

/// What a format belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// A vendor's credential: it may go to `hosts` (55); anywhere else always asks (101).
    Vendor(&'static [&'static str]),
    /// One of Tamma's own tokens: never sent anywhere by a command (refused, locked).
    Tamma,
}

/// One row of the table.
#[derive(Debug, Clone, Copy)]
pub struct SecretFormat {
    /// Closed id; the `secret_kind` code.
    pub id: &'static str,
    /// The value, as a regex body. Matched at a word start (see [`find_formats`]).
    pattern: &'static str,
    pub owner: Owner,
}

const GITHUB: &[&str] = &[
    "api.github.com",
    "github.com",
    "uploads.github.com",
    "codeload.github.com",
];

/// The table. Order matters only for display; every row is tried.
pub const SECRET_FORMATS: &[SecretFormat] = &[
    SecretFormat {
        id: "github.pat",
        pattern: r"ghp_[A-Za-z0-9]{36}",
        owner: Owner::Vendor(GITHUB),
    },
    SecretFormat {
        id: "github.fine_grained_pat",
        pattern: r"github_pat_[A-Za-z0-9_]{50,}",
        owner: Owner::Vendor(GITHUB),
    },
    SecretFormat {
        id: "github.oauth",
        pattern: r"gh[ousr]_[A-Za-z0-9]{36}",
        owner: Owner::Vendor(GITHUB),
    },
    SecretFormat {
        id: "gitlab.pat",
        pattern: r"glpat-[A-Za-z0-9_\-]{20,}",
        owner: Owner::Vendor(&["gitlab.com"]),
    },
    SecretFormat {
        id: "anthropic.api_key",
        pattern: concat!("sk-", "ant-", r"[A-Za-z0-9_\-]{20,}"),
        owner: Owner::Vendor(&["api.anthropic.com"]),
    },
    SecretFormat {
        id: "openrouter.api_key",
        pattern: r"sk-or-v1-[a-f0-9]{64}",
        owner: Owner::Vendor(&["openrouter.ai"]),
    },
    SecretFormat {
        id: "openai.api_key",
        pattern: r"sk-(?:proj|svcacct|admin)-[A-Za-z0-9_\-]{20,}|sk-[A-Za-z0-9]{32,}",
        owner: Owner::Vendor(&["api.openai.com"]),
    },
    SecretFormat {
        id: "stripe.secret_key",
        pattern: r"(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{20,}",
        owner: Owner::Vendor(&["api.stripe.com", "files.stripe.com"]),
    },
    SecretFormat {
        id: "slack.token",
        pattern: r"xox[abposr]-[A-Za-z0-9\-]{10,}",
        owner: Owner::Vendor(&["slack.com", ".slack.com"]),
    },
    SecretFormat {
        id: "npm.token",
        pattern: r"npm_[A-Za-z0-9]{36}",
        owner: Owner::Vendor(&["registry.npmjs.org"]),
    },
    SecretFormat {
        id: "pypi.token",
        pattern: r"pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_\-]{50,}",
        owner: Owner::Vendor(&["upload.pypi.org"]),
    },
    SecretFormat {
        id: "aws.access_key_id",
        pattern: r"(?:AKIA|ASIA)[A-Z0-9]{16}",
        owner: Owner::Vendor(&["sts.amazonaws.com", "iam.amazonaws.com"]),
    },
    SecretFormat {
        id: "google.api_key",
        pattern: r"AIza[A-Za-z0-9_\-]{35}",
        owner: Owner::Vendor(&["www.googleapis.com", "oauth2.googleapis.com"]),
    },
    SecretFormat {
        id: "huggingface.token",
        pattern: r"hf_[A-Za-z0-9]{34,}",
        owner: Owner::Vendor(&["huggingface.co"]),
    },
    SecretFormat {
        id: "sendgrid.api_key",
        pattern: r"SG\.[A-Za-z0-9_\-]{22}\.[A-Za-z0-9_\-]{43}",
        owner: Owner::Vendor(&["api.sendgrid.com"]),
    },
    SecretFormat {
        id: "digitalocean.token",
        pattern: r"do[por]_v1_[a-f0-9]{64}",
        owner: Owner::Vendor(&["api.digitalocean.com"]),
    },
    SecretFormat {
        id: "linear.api_key",
        pattern: concat!("lin_", "api_", r"[A-Za-z0-9]{40}"),
        owner: Owner::Vendor(&["api.linear.app"]),
    },
    SecretFormat {
        id: "groq.api_key",
        pattern: r"gsk_[A-Za-z0-9]{48,}",
        owner: Owner::Vendor(&["api.groq.com"]),
    },
    SecretFormat {
        id: "xai.api_key",
        pattern: r"xai-[A-Za-z0-9]{70,}",
        owner: Owner::Vendor(&["api.x.ai"]),
    },
    SecretFormat {
        id: "tamma.agent_token",
        pattern: r"tamma_agent_[a-f0-9]{64}",
        owner: Owner::Tamma,
    },
];

/// Tamma's own service hosts. A request to one is `host_class = tamma`.
pub const TAMMA_HOSTS: &[&str] = &["tamma.dev", ".tamma.dev"];

fn compiled() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        SECRET_FORMATS
            .iter()
            .map(|f| {
                // A format starts a word: the text start, or after a byte that is not a letter
                // or digit (so `x` + `ghp_…` in a longer identifier does not match by accident,
                // while `token=ghp_…`, `Bearer ghp_…` and `%20ghp_…` do).
                Regex::new(&format!(r"(?:^|[^A-Za-z0-9])({})", f.pattern))
                    .expect("secret format pattern compiles")
            })
            .collect()
    })
}

/// The formats found in `text`, in table order, each once.
pub fn find_formats(text: &str) -> Vec<&'static SecretFormat> {
    let mut out = Vec::new();
    for (format, re) in SECRET_FORMATS.iter().zip(compiled()) {
        if re.is_match(text) {
            out.push(format);
        }
    }
    // A fine-grained or Anthropic key also matches a looser row (`gh?_`, `sk-…`): keep the
    // most specific one only.
    let ids: Vec<&str> = out.iter().map(|f| f.id).collect();
    out.retain(|f| {
        !(f.id == "openai.api_key"
            && (ids.contains(&"anthropic.api_key") || ids.contains(&"openrouter.api_key"))
            && !openai_alone(text))
    });
    out
}

/// Byte ranges of credentials, excluding each match's leading delimiter.
pub(super) fn format_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans: Vec<_> = compiled()
        .iter()
        .flat_map(|re| re.captures_iter(text))
        .map(|capture| capture.get(1).expect("format is captured").range())
        .collect();
    spans.sort_unstable_by_key(|span| span.start);
    spans
}

/// Whether `text` holds an OpenAI-shaped key besides the Anthropic or OpenRouter one.
fn openai_alone(text: &str) -> bool {
    let stripped = compiled()[index_of("anthropic.api_key")].replace_all(text, " ");
    let stripped = compiled()[index_of("openrouter.api_key")].replace_all(&stripped, " ");
    compiled()[index_of("openai.api_key")].is_match(&stripped)
}

fn index_of(id: &str) -> usize {
    SECRET_FORMATS
        .iter()
        .position(|f| f.id == id)
        .expect("format id in table")
}

/// Whether `host` (lowercase) is one of `hosts` (a `.suffix` entry covers its subdomains).
pub fn host_in(host: &str, hosts: &[&str]) -> bool {
    hosts.iter().any(|h| match h.strip_prefix('.') {
        Some(suffix) => host
            .strip_suffix(suffix)
            .is_some_and(|rest| rest.ends_with('.')),
        None => host == *h,
    })
}

/// Whether `host` is any vendor host in the table (for credentials that ride along: a host
/// the table knows is a "known" host).
pub fn host_is_known(host: &str) -> bool {
    SECRET_FORMATS.iter().any(|f| match f.owner {
        Owner::Vendor(hosts) => host_in(host, hosts),
        Owner::Tamma => false,
    })
}

/// Whether `host` is one of Tamma's own service hosts.
pub fn host_is_tamma(host: &str) -> bool {
    host == "tamma.dev" || host_in(host, TAMMA_HOSTS)
}

/// Every format id, for the closed list of codes.
pub fn format_ids() -> impl Iterator<Item = &'static str> {
    SECRET_FORMATS.iter().map(|f| f.id)
}
