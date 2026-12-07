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
#![cfg_attr(test, allow(clippy::disallowed_types))]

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
/// A secret file name by its prefix and its suffix together (`service-account-prod.json`).
pub const SECRET_SERVICE_ACCOUNT: [&str; 2] = ["service-account", ".json"];
/// Template names that are never secret.
pub const SECRET_TEMPLATES: &[&str] = &[".env.example", ".env.sample", ".env.template"];
/// Directories whose whole content is secret.
pub const SECRET_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg", ".password-store", ".azure"];
/// Files that are secret only inside their folder, as path parts (`.kube/config`); a trailing
/// `*` is the folder and anything in it (`.config/gcloud`). The one list of these rules: the
/// matcher loops over it and [`spec_json`] prints it.
pub const SECRET_DIR_FILES: &[&[&str]] = &[
    &[".docker", "config.json"],
    &[".kube", "config"],
    &[".config", "gcloud", "*"],
    &[".config", "gh", "hosts.yml"],
];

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

/// The `.gitignore` lines that cover one finding (a repository-relative path, `dir/` for a
/// folder). Shared rules (`*.pem`, `node_modules/`) are preferred; anything else gets an
/// anchored, escaped path.
pub fn gitignore_rules(path: &str) -> Vec<String> {
    let owned = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let norm = path.replace('\\', "/");
    let is_dir = norm.ends_with('/');
    let parts: Vec<&str> = norm.split('/').filter(|p| !p.is_empty()).collect();
    let Some(last) = parts.last().copied() else {
        return Vec::new();
    };
    match classify(Path::new(&norm)) {
        Some(Category::Secret) => {
            let lower = last.to_ascii_lowercase();
            if let Some(dir) = parts
                .iter()
                .find(|p| SECRET_DIRS.contains(&p.to_ascii_lowercase().as_str()))
            {
                return vec![format!("{}/", escape(dir))];
            }
            if is_dir {
                return vec![anchored(&norm)];
            }
            if last == ".env" {
                return owned(&[".env"]);
            }
            if last.starts_with(".env.") {
                return owned(&[".env.*", "!.env.example", "!.env.sample", "!.env.template"]);
            }
            if last.starts_with("service-account") && last.ends_with(".json") {
                return owned(&["service-account*.json"]);
            }
            for prefix in ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"] {
                if last.starts_with(prefix) {
                    return vec![format!("{prefix}*"), "!*.pub".to_owned()];
                }
            }
            if SECRET_NAMES.contains(&lower.as_str()) {
                return vec![escape(last)];
            }
            if let Some(suffix) = SECRET_SUFFIXES.iter().find(|s| last.ends_with(*s)) {
                return vec![format!("*{suffix}")];
            }
            vec![anchored(&norm)]
        }
        Some(_) => {
            for e in ENTRIES {
                let hit = match e.matches {
                    Match::Dir(d) => parts[..parts.len() - 1].contains(&d) || (is_dir && last == d),
                    Match::Name(n) => !is_dir && last == n,
                    Match::Suffix(x) => !is_dir && last.ends_with(x),
                };
                if hit {
                    return vec![e.gitignore.to_owned()];
                }
            }
            vec![anchored(&norm)]
        }
        None => vec![anchored(&norm)],
    }
}

#[cfg(test)]
#[test]
fn mixed_case_local_files_use_the_exact_escaped_path() {
    assert_eq!(
        gitignore_rules("logs/build[1].LOG"),
        [r"/logs/build\[1\].LOG"]
    );
    assert_eq!(gitignore_rules("logs/.ds_store"), ["/logs/.ds_store"]);
    assert_eq!(gitignore_rules("logs/build.log"), ["*.log"]);
    assert_eq!(gitignore_rules(".ENV"), [".ENV"]);
    assert_eq!(
        gitignore_rules("config/.ENV.production"),
        ["/config/.ENV.production"]
    );
    assert_eq!(gitignore_rules("certs/tls.KEY"), ["/certs/tls.KEY"]);
}

/// Escapes glob and comment characters so a name matches only itself.
fn escape(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') || (i == 0 && matches!(c, '!' | '#')) {
            out.push('\\');
        }
        out.push(c);
    }
    if out.ends_with(' ') {
        out.pop();
        out.push_str("\\ ");
    }
    out
}

/// One exact repository-relative path, anchored at the root.
fn anchored(path: &str) -> String {
    let parts: Vec<String> = path
        .split('/')
        .filter(|p| !p.is_empty())
        .map(escape)
        .collect();
    let mut out = format!("/{}", parts.join("/"));
    if path.ends_with('/') {
        out.push('/');
    }
    out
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
    let dir_files: Vec<String> = SECRET_DIR_FILES.iter().map(|f| list(f)).collect();
    out.push_str(&format!("    \"dir_files\": [{}],\n", dir_files.join(", ")));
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
        || (lower.starts_with(SECRET_SERVICE_ACCOUNT[0])
            && lower.ends_with(SECRET_SERVICE_ACCOUNT[1]))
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
    secret_place(path)
}

/// The glob wildcards that make a path's part a pattern (`credentials*`, `.env?`, `[.]ssh`).
pub const PATTERN_WILDCARDS: &[char] = &['*', '?', '['];

/// Whether a path lies in a secret folder ([`SECRET_DIRS`]) or names a folder's secret file
/// ([`SECRET_DIR_FILES`]), or holds a part that is a pattern (a glob wildcard in it) with a
/// secret name in it by the token rule ([`pattern_secret_token`]): `src/credentials*/x`,
/// `src/.env*/x`. A literal part keeps the folder rules alone, so `src/credentials/index.ts`
/// is no secret place. The one way in to the folder rules: [`is_secret_path`] and the approval
/// matcher both call this.
pub fn secret_place(path: &Path) -> bool {
    in_a_secret_folder(path)
        || path.components().any(|c| match c {
            Component::Normal(part) => {
                let part = part.to_string_lossy();
                part.contains(PATTERN_WILDCARDS) && token_rule(&part, false).is_some()
            }
            _ => false,
        })
}

/// Whether a path lies in a secret folder ([`SECRET_DIRS`]) or names a folder's secret file
/// ([`SECRET_DIR_FILES`]), matched without regard to ASCII case. The folder rules live here
/// only: [`secret_place`] and [`secret_token`] read the same lists.
fn in_a_secret_folder(path: &Path) -> bool {
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    (0..comps.len()).any(|idx| {
        SECRET_DIRS.contains(&comps[idx].as_str())
            || SECRET_DIR_FILES
                .iter()
                .any(|file| opens_with_dir_file(&comps[idx..], file))
    })
}

/// Whether lower-case path parts open with a [`SECRET_DIR_FILES`] entry: its folders, then its
/// file or a literal `*` for it (`.kube/*`, a glob an approval sees). An entry that ends in `*`
/// is its folder and anything in it (`.config/gcloud`, `.config/gcloud/x`).
fn opens_with_dir_file(comps: &[String], file: &[&str]) -> bool {
    let (parts, any) = match file.split_last() {
        Some((&"*", folder)) => (folder, true),
        _ => (file, false),
    };
    comps.len() >= parts.len()
        && parts
            .iter()
            .zip(comps)
            .enumerate()
            .all(|(i, (part, comp))| comp == part || (!any && i + 1 == parts.len() && comp == "*"))
}

/// One name in a path or a text pattern, for [`secret_token`]: a path's part, or a run of name
/// characters in a pattern with its regex syntax stripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    /// The name, without trailing dots (empty for a regex escape such as `\b`).
    pub name: &'a str,
    /// A name right after a backslash (`\.key`). Every secret suffix opens with a dot, so only
    /// an escaped dot-name can be an extension to find as much as a file.
    pub escaped: bool,
    /// A dot-name after the name before it with only a backslash or glob wildcards between,
    /// which it extends (`id_rsa\.pub`, `id_rsa*.pub`).
    pub continues: bool,
}

/// The extension of a public key, which the allow-list excuses (`id_rsa.pub`, `id_rsa\.pub`).
pub const PUBLIC_KEY_EXTENSION: &str = ".pub";

/// The extension of a backup the allow-list excuses after a secret suffix (`*.key.bak`).
const BACKUP_EXTENSION: &str = ".bak";

/// The letters and digits a regex escapes (`\b`, `\d`, `\w`, `\1`).
pub const ESCAPE_LETTERS: &str = "bBdDwWsSnrtfv0123456789";

/// The token rule for a text pattern or a path's pattern part: the first secret name or folder
/// its names hold ([`secret_token`], with its allow-list), read once as written and once with
/// an escape letter glued to a name dropped (`\bid_rsa` is `id_rsa` to a regex).
pub fn pattern_secret_token(pattern: &str) -> Option<String> {
    token_rule(pattern, true)
}

/// The token rule, with a backslash escaping the dot-name after it only when `escapes`, as in
/// a regex. A path never escapes a name: a POSIX glob reads `\.` as a literal `.`, so
/// `src/*\.key*` matches `server.key` and is no escaped extension.
fn token_rule(pattern: &str, escapes: bool) -> Option<String> {
    [false, true].into_iter().find_map(|strip| {
        let mut tokens = pattern_tokens(pattern, strip);
        for token in &mut tokens {
            token.escaped &= escapes;
        }
        secret_token(&tokens)
    })
}

/// A pattern's names with its regex and glob syntax stripped: each run of name characters
/// (letters, digits, `.`, `_`, `-`) is one, split at `\`, `/`, every operator and wildcard and
/// whitespace, with its trailing dots dropped (`.env.*` and `.env*` hold `.env`). A lone escape
/// letter (`\b`, `\w+`, `\d{4}`) is no name; one glued to a name (`\bcert`) is dropped when
/// `strip_glued`. A name right after a backslash is escaped (`\.key`). A dot-name extends
/// the name before it when only a backslash or glob wildcards stand between (`id_rsa\.pub`,
/// `id_rsa*.pub`, `id_rsa.*\.pub`).
fn pattern_tokens(pattern: &str, strip_glued: bool) -> Vec<Token<'_>> {
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-');
    let mut tokens = Vec::new();
    let mut start = None;
    let mut last_end = None;
    for (i, c) in pattern
        .char_indices()
        .chain(std::iter::once((pattern.len(), ' ')))
    {
        match start {
            None if name_char(c) => start = Some(i),
            Some(s) if !name_char(c) => {
                let raw = pattern[s..i].trim_end_matches('.');
                let after_backslash = pattern[..s].ends_with('\\');
                let escape =
                    after_backslash && raw.starts_with(|l: char| ESCAPE_LETTERS.contains(l));
                let name = match raw.len() {
                    1 if escape => "",
                    _ if escape && strip_glued => &raw[1..],
                    _ => raw,
                };
                let joined = last_end.is_some_and(|end: usize| {
                    pattern[end..s]
                        .chars()
                        .all(|c| matches!(c, '\\' | '*' | '?'))
                });
                tokens.push(Token {
                    name,
                    escaped: after_backslash,
                    continues: raw.starts_with('.') && joined,
                });
                last_end = Some(i);
                start = None;
            }
            _ => {}
        }
    }
    tokens
}

/// How a name matched the shared lists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// A whole name ([`SECRET_NAMES`]).
    Name,
    /// A prefix ([`SECRET_PREFIXES`]).
    Prefix,
    /// A suffix ([`SECRET_SUFFIXES`]) of a name that is not a whole secret name.
    Suffix,
}

/// The list entry a lower-case file name matches, and how.
fn file_entry(name: &str) -> Option<(String, Hit)> {
    whole_entry(name).or_else(|| {
        if let Some(p) = SECRET_PREFIXES.iter().find(|p| name.starts_with(**p)) {
            Some(((*p).to_owned(), Hit::Prefix))
        } else {
            let s = SECRET_SUFFIXES.iter().find(|s| name.ends_with(**s))?;
            Some(((*s).to_owned(), Hit::Suffix))
        }
    })
}

/// The list entry a lower-case name matches as a whole: a secret name, or a service account's
/// prefix and suffix together. A name with the dot-names that extend it is judged by these
/// only ([`run_entry`]): its own parts carry the prefix and suffix.
fn whole_entry(name: &str) -> Option<(String, Hit)> {
    let [account, json] = SECRET_SERVICE_ACCOUNT;
    if let Some(n) = SECRET_NAMES.iter().find(|n| **n == name) {
        Some(((*n).to_owned(), Hit::Name))
    } else if name.starts_with(account) && name.ends_with(json) {
        Some((format!("{account}*{json}"), Hit::Name))
    } else {
        None
    }
}

/// The list entry a run of lower-case names matches as a whole ([`whole_entry`]): a name with
/// the dot-names that extend it, joined one more at a time (`secrets\.yml\.bak` is
/// `secrets.yml`, `service-account\.prod\.json`). A join is read no further than the longest
/// secret name unless it opens as a service account, so a long run costs linear time.
fn run_entry(run: &[String]) -> Option<(String, Hit)> {
    let longest = SECRET_NAMES.iter().map(|n| n.len()).fold(0, usize::max);
    let mut joined = String::new();
    for name in run {
        joined.push_str(name);
        if let Some(hit) = whole_entry(&joined) {
            return Some(hit);
        }
        if joined.len() > longest && !joined.starts_with(SECRET_SERVICE_ACCOUNT[0]) {
            return None;
        }
    }
    None
}

/// The token rule: the first name that is a secret folder ([`SECRET_DIRS`]), opens a folder's
/// secret file ([`SECRET_DIR_FILES`]) or is a secret file name (whole, by prefix or by suffix,
/// alone or with the dot-names that extend it: `secrets\.yml`), compared without regard
/// to ASCII case. It is returned as the list entry it matched, never as written, so a record of
/// it holds no part of the path or pattern.
///
/// The allow-list excuses a file name (never a folder) in four forms:
/// - a public key: the name with what extends it ends in `.pub` (`id_rsa.pub`, `id_rsa*.pub`,
///   `.key\.pub`);
/// - an `.env` template ([`SECRET_TEMPLATES`]): `.env.example`, `.env\.example`;
/// - a backup of a secret suffix: `.key\.bak`;
/// - an escaped extension: an escaped bare suffix that is no secret name itself, with no name
///   after it (`\w+\.prod\.key\b`, `\.key$`). A path never escapes a name.
///
/// One pass over the tokens, each compared with lists of fixed length.
pub fn secret_token(tokens: &[Token<'_>]) -> Option<String> {
    let lower: Vec<String> = tokens.iter().map(|t| t.name.to_ascii_lowercase()).collect();
    // The last token of the run of dot-names that extends each token.
    let mut run_end: Vec<usize> = (0..tokens.len()).collect();
    for i in (1..tokens.len()).rev() {
        // A dot-name that continues has a name: only a lone escape letter is empty.
        if tokens[i].continues {
            run_end[i - 1] = run_end[i];
        }
    }
    // Each run's names joined (`config\.json` is `config.json`), so a folder's secret file is
    // found however its dots are written, and the run each token stands in. The first token
    // opens a run, as `run_end` reads it.
    let mut joined: Vec<String> = Vec::new();
    let mut run_of = Vec::with_capacity(tokens.len());
    for (i, token) in tokens.iter().enumerate() {
        if i == 0 || !token.continues {
            joined.push(lower[i..=run_end[i]].concat());
        }
        run_of.push(joined.len() - 1);
    }
    let last_name = lower.iter().rposition(|name| !name.is_empty());
    for (i, name) in lower.iter().enumerate() {
        if name.is_empty() {
            continue;
        }
        if let Some(dir) = SECRET_DIRS.iter().find(|dir| **dir == name.as_str()) {
            return Some((*dir).to_owned());
        }
        // The folder is this name as written (`\.a\.docker` holds `.docker`), and its file the
        // runs after its own.
        if let Some(file) = SECRET_DIR_FILES.iter().find(|file| {
            opens_with_dir_file(&lower[i..], file)
                || (file[0] == name.as_str()
                    && opens_with_dir_file(&joined[run_of[i] + 1..], &file[1..]))
        }) {
            return Some(file.join("/"));
        }
        let Some((entry, hit)) = file_entry(name).or_else(|| run_entry(&lower[i..=run_end[i]]))
        else {
            continue;
        };
        let whole = match run_end[i] - i {
            0 => Some(name.clone()),
            1 => Some(format!("{name}{}", lower[i + 1])),
            _ => None,
        };
        let public_key = lower[run_end[i]].ends_with(PUBLIC_KEY_EXTENSION);
        let template = whole.is_some_and(|w| SECRET_TEMPLATES.contains(&w.as_str()));
        let backup = hit == Hit::Suffix && run_end[i] == i + 1 && lower[i + 1] == BACKUP_EXTENSION;
        let escaped_extension = hit == Hit::Suffix
            && tokens[i].escaped
            && SECRET_SUFFIXES.contains(&name.as_str())
            && last_name == Some(i);
        if !(public_key || template || backup || escaped_extension) {
            return Some(entry);
        }
    }
    None
}

#[cfg(test)]
#[test]
fn every_secret_dir_file_is_a_secret_path() {
    for parts in SECRET_DIR_FILES {
        assert!(is_secret_path(Path::new(&parts.join("/"))), "{parts:?}");
    }
}

/// The folder rules name no folder of their own: each comes from [`SECRET_DIRS`] or
/// [`SECRET_DIR_FILES`], which the approval matcher and the spec read too, so a rule cannot be
/// added in one place only.
#[cfg(test)]
#[test]
fn the_folder_rules_name_no_folder() {
    let src = include_str!("lib.rs");
    for name in [
        "fn is_sensitive_file_path",
        "fn in_a_secret_folder",
        "pub fn secret_place",
        "fn opens_with_dir_file",
        "fn file_entry",
        "fn whole_entry",
        "fn run_entry",
        "pub fn secret_token",
    ] {
        let start = src.find(name).expect(name);
        let body = &src[start..start + src[start..].find("\n}\n").expect("end")];
        assert!(
            !body.contains("\"."),
            "{name} names a folder: use the shared lists"
        );
    }
}

/// The only string a folder
/// rule may hold is the literal `*`, so a rule cannot hide in the matcher (`comp == "foo"`).
#[cfg(test)]
#[test]
fn the_folder_rules_hold_no_literal_but_a_star() {
    let src = include_str!("lib.rs");
    for name in [
        "fn is_sensitive_file_path",
        "fn in_a_secret_folder",
        "fn opens_with_dir_file",
    ] {
        let start = src.find(name).expect(name);
        let body = &src[start..start + src[start..].find("\n}\n").expect("end")];
        for literal in body.split('"').skip(1).step_by(2) {
            assert_eq!(
                literal, "*",
                "{name} names `{literal}`: use the shared lists"
            );
        }
    }
}

#[cfg(test)]
#[test]
fn catalog_entries_connect_classification_to_shared_ignore_rules() {
    for (rule, sample) in [
        (
            entry(Category::Generated, Match::Dir("dist"), "dist/"),
            "pkg/dist/index.js",
        ),
        (
            entry(Category::Local, Match::Name(".DS_Store"), ".DS_Store"),
            "a/.DS_Store",
        ),
        (
            entry(Category::Local, Match::Suffix(".log"), "*.log"),
            "app/server.log",
        ),
    ] {
        assert!(ENTRIES.contains(&rule));
        assert_eq!(classify(Path::new(sample)), Some(rule.category));
        assert_eq!(gitignore_rules(sample), [rule.gitignore]);
    }
}

#[cfg(test)]
#[test]
fn example_environment_files_and_github_configuration_have_distinct_classifications() {
    for example in [".env.example", ".ENV.SAMPLE", ".env.template"] {
        assert!(!is_sensitive_filename(example));
        assert_eq!(classify(Path::new(example)), None);
    }
    assert_eq!(
        classify(Path::new(".config/gh/hosts.yml/entry")),
        Some(Category::Secret)
    );
    assert_eq!(classify(Path::new(".config/gh/preferences/entry")), None);
}
