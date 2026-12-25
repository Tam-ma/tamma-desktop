//! Git workspace errors and their protocol mapping.

use std::path::{Path, PathBuf};

use tamma_core::ErrorCode;

/// Why a guarded restore was refused before any write happened.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum RestoreRefusal {
    /// The caller's expected registry generation is stale.
    GenerationMismatch { expected: u64, actual: u64 },
    /// The turn has not been sealed with an `after` snapshot yet.
    CheckpointOpen,
    /// The worktree moved to a different HEAD since the checkpoint.
    HeadMoved {
        expected: Option<String>,
        actual: Option<String>,
    },
    /// Worktree content changed since the checkpoint was sealed.
    WorktreeChanged { paths: Vec<String> },
    /// Unresolved merge conflicts are present.
    Conflicted,
    /// The turn spans a managed integration or has uncertain attribution, so reverting it would
    /// also revert content the turn did not author.
    IncompatibleTurn { detail: String },
    /// The caller requires native provider rollback, which the provider cannot perform.
    ProviderRollbackUnsupported,
    /// The worktree is not in a state that admits writes.
    NotActive { state: String },
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("system git is unavailable: {0}")]
    GitUnavailable(String),
    #[error("git {command} failed (exit {code:?}): {stderr}")]
    Command {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
    #[error("invalid ref `{reference}`: {reason}")]
    InvalidRef { reference: String, reason: String },
    #[error("ref `{reference}` is ambiguous: {candidates:?}")]
    AmbiguousRef {
        reference: String,
        candidates: Vec<String>,
    },
    #[error("invalid workflow id `{0}`: expected 1-64 of [A-Za-z0-9_-]")]
    InvalidWorkflowId(String),
    #[error("invalid identifier `{0}`")]
    InvalidId(String),
    #[error("`{}` is not a usable Git repository: {reason}", path.display())]
    NotARepository { path: PathBuf, reason: String },
    #[error("{0} not found")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    /// `nested`: only a repository nested in it makes it dirty.
    #[error("{}", dirty(path, *nested))]
    Dirty { path: PathBuf, nested: bool },
    /// The checkout holds something else than when its removal was decided. Nothing was removed.
    #[error("the working copy changed since Tamma looked at it; nothing was removed")]
    ChangedSince,
    /// Repositories nested in the checkout to merge into hold changes, or can't be checked.
    /// The message names none: it can reach an event or a model ([`GitError::nested`]).
    #[error("a repository nested in the parent checkout has uncommitted changes or can't be checked safely; nothing was merged")]
    ParentNested(Vec<PathBuf>),
    #[error("worktree content kept changing while capturing a snapshot")]
    Unstable,
    #[error("restore refused: {0:?}")]
    RestoreRefused(RestoreRefusal),
    #[error("unsafe path `{0}`")]
    UnsafePath(String),
    /// The staged-secret guard stopped a commit, merge or push: a secret file would have been
    /// recorded or sent. Nothing was. Counts only, never a name.
    #[error("blocked-secret: a secret file would be committed or pushed, so nothing was")]
    SecretBlocked(crate::hygiene::Blocked),
    /// The command needs programs only the repository's own settings name, so it wasn't
    /// started ([`crate::programs`]). Setting names, for the person at this computer: they can
    /// hold text the repository chose, so the message holds none.
    #[error("{REPOSITORY_PROGRAMS}")]
    RepositoryPrograms(Vec<String>),
    #[error("registry: {0}")]
    Registry(String),
    #[error("simulated crash at fail point `{0}`")]
    FailPoint(&'static str),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

fn dirty(path: &Path, nested: bool) -> String {
    let path = path.display();
    if nested {
        format!(
            "a repository nested in worktree `{path}` has uncommitted changes or can't be \
             checked safely; pass force to discard what is in it"
        )
    } else {
        format!("worktree `{path}` has uncommitted changes; pass force to discard them")
    }
}

impl GitError {
    /// Maps the error onto the closest stable protocol code.
    pub fn code(&self) -> ErrorCode {
        match self {
            GitError::InvalidRef { .. }
            | GitError::AmbiguousRef { .. }
            | GitError::InvalidWorkflowId(_)
            | GitError::InvalidId(_)
            | GitError::NotARepository { .. }
            | GitError::UnsafePath(_) => ErrorCode::InvalidParams,
            GitError::NotFound(_) => ErrorCode::NotFound,
            GitError::Conflict(_)
            | GitError::SecretBlocked(_)
            | GitError::RepositoryPrograms(_)
            | GitError::Dirty { .. }
            | GitError::ChangedSince
            | GitError::ParentNested(_)
            | GitError::Unstable
            | GitError::RestoreRefused(_) => ErrorCode::Conflict,
            _ => ErrorCode::Internal,
        }
    }

    /// `true` when the message is safe and useful to return to a client verbatim.
    pub fn is_client_facing(&self) -> bool {
        self.code() != ErrorCode::Internal || matches!(self, GitError::Command { .. })
    }

    /// The nested repositories behind it, only for the person at this computer (see
    /// [`crate::nested::names`]).
    pub fn nested(&self) -> Option<String> {
        match self {
            GitError::ParentNested(nested) => Some(crate::nested::names(nested)),
            _ => None,
        }
    }

    /// Structured detail for clients (refusal reasons, ambiguity candidates).
    pub fn data(&self) -> Option<serde_json::Value> {
        match self {
            GitError::RestoreRefused(r) => serde_json::to_value(r).ok(),
            GitError::SecretBlocked(b) => Some(b.data()),
            GitError::AmbiguousRef { candidates, .. } => {
                Some(serde_json::json!({ "candidates": candidates }))
            }
            _ => None,
        }
    }
}

/// What stopped and who can go on. An agent reads this too, so it says who answers.
pub const REPOSITORY_PROGRAMS: &str = "this project's own git settings name programs this step would start, so it was not started and nothing was lost; only the person can allow them, in Tamma Desktop under Settings → Projects, and then start the work again";

/// Stable machine code (`data.code`) for [`GitError::RepositoryPrograms`].
pub const REPOSITORY_PROGRAMS_CODE: &str = "PROJECT.GIT_PROGRAMS";

/// Stable machine code (`data.code`) for a folder that isn't a Git checkout.
pub const NOT_A_REPOSITORY_CODE: &str = "PROJECT.NOT_A_REPOSITORY";

impl GitError {
    /// The stable machine code for errors a client branches on, if any.
    pub fn stable_code(&self) -> Option<&'static str> {
        match self {
            GitError::NotARepository { .. } => Some(NOT_A_REPOSITORY_CODE),
            GitError::RepositoryPrograms(_) => Some(REPOSITORY_PROGRAMS_CODE),
            GitError::SecretBlocked(_) => Some(crate::hygiene::BLOCKED_SECRET_CODE),
            _ => None,
        }
    }
}

pub type Result<T, E = GitError> = std::result::Result<T, E>;
