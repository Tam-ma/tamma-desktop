//! `tamma-sensitive-paths` — the one shared list of files that should not be in git.
//!
//! Everything here works on path names only. Nothing opens, stats or reads a file.
//!
//! * [`is_secret_path`] — secret files (`.env`, private keys, credential files). The rules are
//!   the shared H16 list, copied verbatim from the approval matcher, plus one change: public
//!   keys (`*.pub`) are not secret.
//! * [`classify`] — `secret`, `generated` (build output and dependencies) or `local` (editor and
//!   OS files, logs, local databases).
//! * [`STACKS`] — extra `.gitignore` rules for a project stack, keyed by the manifest file that
//!   identifies it. Detection checks only whether the manifest exists and never runs it.
//! * [`spec_json`] — the published `docs/spec/secret-paths.v1.json`, which the Tamma side and
//!   the GitHub Action check against.

use std::path::{Component, Path};

/// Why a path should stay out of git.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    /// Holds a secret (keys, tokens, passwords).
    Secret,
    /// Build output or installed dependencies.
    Generated,
    /// Editor, OS and other machine-local files.
    Local,
}

impl Category {
    pub const ALL: [Category; 3] = [Category::Secret, Category::Generated, Category::Local];

    pub fn as_str(self) -> &'static str {
        match self {
            Category::Secret => "secret",
            Category::Generated => "generated",
            Category::Local => "local",
        }
    }
}

/// How a generated or local entry matches a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// A directory with this exact name, anywhere in the path.
    Dir(&'static str),
    /// A file with this exact name (ASCII case-insensitive), anywhere.
    Name(&'static str),
    /// A file name ending with this suffix (ASCII case-insensitive).
    Suffix(&'static str),
}

/// One generated or local rule and the `.gitignore` line that covers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub category: Category,
    pub matches: Match,
    pub gitignore: &'static str,
}

const fn entry(category: Category, matches: Match, gitignore: &'static str) -> Entry {
    Entry {
        category,
        matches,
        gitignore,
    }
}

/// Generated and local rules, in the order they are checked (secrets are checked first).
pub const ENTRIES: &[Entry] = &[
    entry(
        Category::Generated,
        Match::Dir("node_modules"),
        "node_modules/",
    ),
    entry(Category::Generated, Match::Dir("target"), "target/"),
    entry(Category::Generated, Match::Dir("dist"), "dist/"),
    entry(Category::Generated, Match::Dir("build"), "build/"),
    entry(
        Category::Generated,
        Match::Dir("__pycache__"),
        "__pycache__/",
    ),
    entry(Category::Generated, Match::Dir(".venv"), ".venv/"),
    entry(Category::Local, Match::Name(".DS_Store"), ".DS_Store"),
    entry(Category::Local, Match::Dir(".idea"), ".idea/"),
    entry(Category::Local, Match::Dir(".vscode"), ".vscode/"),
    entry(Category::Local, Match::Suffix(".log"), "*.log"),
    entry(Category::Local, Match::Suffix(".sqlite"), "*.sqlite"),
    entry(Category::Local, Match::Suffix(".db"), "*.db"),
];

/// A project stack: the manifest that identifies it and the rules it adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stack {
    pub manifest: &'static str,
    pub gitignore: &'static [&'static str],
}

/// Stack rules, keyed by a manifest at the repository root.
pub const STACKS: &[Stack] = &[
    Stack {
        manifest: "Cargo.toml",
        gitignore: &["/target"],
    },
    Stack {
        manifest: "package.json",
        gitignore: &["node_modules/", "dist/", ".next/"],
    },
    Stack {
        manifest: "pyproject.toml",
        gitignore: &["__pycache__/", ".venv/"],
    },
    Stack {
        manifest: "go.mod",
        gitignore: &["/bin"],
    },
];

/// `.gitignore` lines that cover the secret list, for proposals and the published spec.
pub const SECRET_GITIGNORE: &[&str] = &[
    ".env",
    ".env.*",
    "*.env",
    "!.env.example",
    "!.env.sample",
    "!.env.template",
    ".envrc",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "*.jks",
    "*.keystore",
    "*.kdbx",
    "*.secret",
    "id_rsa*",
    "id_ed25519*",
    "id_ecdsa*",
    "id_dsa*",
    "!*.pub",
    "service-account*.json",
];

/// Exact secret file names (lower case), as listed in [`is_sensitive_filename`].
pub const SECRET_NAMES: &[&str] = &[
    ".env",
    ".envrc",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".htpasswd",
    ".git-credentials",
    "credentials",
    "credentials.json",
    "credentials.toml",
    "secrets.yml",
    "secrets.yaml",
    "secrets.json",
    "master.key",
    "kubeconfig",
    "hosts.yml",
];
/// Secret file-name prefixes (lower case).
pub const SECRET_PREFIXES: &[&str] = &[".env.", "id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"];
/// Secret file-name suffixes (lower case).
pub const SECRET_SUFFIXES: &[&str] = &[
    ".env",
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".keystore",
    ".kdbx",
    ".secret",
];
/// Template names that are never secret.
pub const SECRET_TEMPLATES: &[&str] = &[".env.example", ".env.sample", ".env.template"];
/// Directories whose whole content is secret.
pub const SECRET_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg", ".password-store", ".azure"];

/// `true` when the path names a secret file. Public keys (`*.pub`) and `.env` templates are
/// not secret.
pub fn is_secret_path(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".pub"))
    {
        return false;
    }
    is_sensitive_file_path(path)
}

/// The category of a repository-relative path, or `None` when it may be committed.
///
/// A path that ends with `/` is a directory (as `git ls-files --directory` prints it).
pub fn classify(path: &Path) -> Option<Category> {
    if is_secret_path(path) {
        return Some(Category::Secret);
    }
    let text = path.to_string_lossy().replace('\\', "/");
    let is_dir = text.ends_with('/');
    let parts: Vec<&str> = text.split('/').filter(|p| !p.is_empty()).collect();
    let (last, dirs) = match parts.split_last() {
        Some((last, dirs)) => (*last, dirs),
        None => return None,
    };
    for e in ENTRIES {
        let hit = match e.matches {
            Match::Dir(name) => dirs.contains(&name) || (is_dir && last == name),
            Match::Name(name) => !is_dir && last.eq_ignore_ascii_case(name),
            Match::Suffix(suffix) => {
                !is_dir && last.to_ascii_lowercase().ends_with(suffix) && last.len() > suffix.len()
            }
        };
        if hit {
            return Some(e.category);
        }
    }
    None
}

/// For a path inside a generated or local directory, the directory part up to and including
/// that directory (with a trailing `/`), so a folder is counted once.
pub fn collapse_root(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let dir_count = if path.ends_with('/') {
        parts.len()
    } else {
        parts.len().saturating_sub(1)
    };
    for (i, part) in parts.iter().take(dir_count).enumerate() {
        if ENTRIES
            .iter()
            .any(|e| matches!(e.matches, Match::Dir(d) if d == *part))
        {
            return Some(format!("{}/", parts[..=i].join("/")));
        }
    }
    None
}

/// The published spec (`docs/spec/secret-paths.v1.json`), as pretty JSON.
pub fn spec_json() -> String {
    fn list(items: &[&str]) -> String {
        let quoted: Vec<String> = items.iter().map(|s| format!("\"{s}\"")).collect();
        format!("[{}]", quoted.join(", "))
    }
    let mut out = String::from("{\n  \"version\": 1,\n  \"secret\": {\n");
    out.push_str("    \"note\": \"Match the file name (ASCII case-insensitive) unless stated. Templates and *.pub are never secret.\",\n");
    out.push_str(&format!("    \"templates\": {},\n", list(SECRET_TEMPLATES)));
    out.push_str("    \"never_secret_suffixes\": [\".pub\"],\n");
    out.push_str(&format!("    \"names\": {},\n", list(SECRET_NAMES)));
    out.push_str(&format!("    \"prefixes\": {},\n", list(SECRET_PREFIXES)));
    out.push_str(&format!("    \"suffixes\": {},\n", list(SECRET_SUFFIXES)));
    out.push_str(
        "    \"service_account\": {\"prefix\": \"service-account\", \"suffix\": \".json\"},\n",
    );
    out.push_str(&format!("    \"dirs\": {},\n", list(SECRET_DIRS)));
    out.push_str("    \"dir_files\": [[\".docker\", \"config.json\"], [\".kube\", \"config\"], [\".config\", \"gcloud\", \"*\"], [\".config\", \"gh\", \"hosts.yml\"]],\n");
    out.push_str(&format!("    \"gitignore\": {}\n", list(SECRET_GITIGNORE)));
    out.push_str("  },\n  \"entries\": [\n");
    let rows: Vec<String> = ENTRIES
        .iter()
        .map(|e| {
            let (kind, value) = match e.matches {
                Match::Dir(v) => ("dir", v),
                Match::Name(v) => ("name", v),
                Match::Suffix(v) => ("suffix", v),
            };
            format!(
                "    {{\"category\": \"{}\", \"{kind}\": \"{value}\", \"gitignore\": \"{}\"}}",
                e.category.as_str(),
                e.gitignore
            )
        })
        .collect();
    out.push_str(&rows.join(",\n"));
    out.push_str("\n  ],\n  \"stacks\": [\n");
    let rows: Vec<String> = STACKS
        .iter()
        .map(|s| {
            format!(
                "    {{\"manifest\": \"{}\", \"gitignore\": {}}}",
                s.manifest,
                list(s.gitignore)
            )
        })
        .collect();
    out.push_str(&rows.join(",\n"));
    out.push_str("\n  ]\n}\n");
    out
}

// ---- Copied verbatim from the approval matcher (PR #155, `tamma-decide` matcher.rs). ----

/// Returns `true` for `.env.example`, `.env.sample`, and `.env.template` (§6 & §15 note 3).
fn is_env_example_file(path_str: &str) -> bool {
    let norm = path_str.replace('\\', "/");
    let base = norm
        .rsplit('/')
        .next()
        .unwrap_or(&norm)
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    )
}

/// Fast pre-filter for filenames that match the shared H16 sensitive-file list (`.env*`, `.envrc`,
/// private keys, keystores, service-account JSONs, and credential files).
/// `.env.example`/`.env.sample`/`.env.template` are excluded per Decision 13.
fn is_sensitive_filename(name: &str) -> bool {
    if is_env_example_file(name) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".env")
        || lower == ".envrc"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".jks")
        || lower.ends_with(".keystore")
        || lower.ends_with(".kdbx")
        || lower.ends_with(".secret")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.starts_with("id_ecdsa")
        || lower.starts_with("id_dsa")
        || (lower.starts_with("service-account") && lower.ends_with(".json"))
        || matches!(
            lower.as_str(),
            ".netrc"
                | ".npmrc"
                | ".pypirc"
                | ".pgpass"
                | ".htpasswd"
                | ".git-credentials"
                | "credentials"
                | "credentials.json"
                | "credentials.toml"
                | "secrets.yml"
                | "secrets.yaml"
                | "secrets.json"
                | "master.key"
                | "kubeconfig"
                | "hosts.yml"
        )
}

/// Shared H16 sensitive-path predicate used uniformly by direct reads (`classify_read_single`),
/// recursive search/archive walks, `git show <rev>:path`, and git-index checks.
fn is_sensitive_file_path(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_env_example_file(name) {
            return false;
        }
        if is_sensitive_filename(name) {
            return true;
        }
    }
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if comps.is_empty() {
        return false;
    }
    for (idx, comp) in comps.iter().enumerate() {
        let next = comps.get(idx + 1).map(String::as_str);
        match comp.as_str() {
            ".ssh" | ".aws" | ".gnupg" | ".password-store" | ".azure" => return true,
            ".docker" if next.is_some_and(|n| n == "config.json" || n == "*") => return true,
            ".kube" if next.is_some_and(|n| n == "config" || n == "*") => return true,
            ".config" if next == Some("gcloud") => return true,
            ".config"
                if next == Some("gh")
                    && comps.get(idx + 2).map(String::as_str) == Some("hosts.yml") =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}
