//! Tenant-local authorization: roles, actors and effective project levels.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::error::{LawhError, Result};

/// Ordered roles (tenant roles and project grant levels share the ladder).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Commenter,
    Decider,
    Manager,
    Admin,
    Owner,
}

impl Role {
    pub fn parse(s: &str) -> Result<Role> {
        Ok(match s {
            "viewer" => Role::Viewer,
            "commenter" => Role::Commenter,
            "decider" => Role::Decider,
            "manager" => Role::Manager,
            "admin" => Role::Admin,
            "owner" => Role::Owner,
            _ => return Err(LawhError::invalid("unknown role")),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Commenter => "commenter",
            Role::Decider => "decider",
            Role::Manager => "manager",
            Role::Admin => "admin",
            Role::Owner => "owner",
        }
    }
}

/// What an operation needs on a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    Read,
    Comment,
    Decide,
    Publish,
    Admin,
}

impl Need {
    pub fn role(self) -> Role {
        match self {
            Need::Read => Role::Viewer,
            Need::Comment => Role::Commenter,
            Need::Decide => Role::Decider,
            Need::Publish => Role::Manager,
            Need::Admin => Role::Admin,
        }
    }

    /// Agent scope covering this need (`None`: human-only).
    pub fn agent_scope(self) -> Option<&'static str> {
        match self {
            Need::Read => Some("read"),
            Need::Comment => Some("reply"),
            Need::Publish => Some("publish"),
            Need::Decide | Need::Admin => None,
        }
    }
}

/// Agent scopes that may be granted.
pub const AGENT_SCOPES: &[&str] = &["read", "reply", "publish"];

/// A verified agent credential's live grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentGrant {
    pub key_id: String,
    pub sponsor: String,
    pub projects: Vec<String>,
    pub scopes: Vec<String>,
    pub grant_generation: i64,
}

/// The authenticated caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    Human(String),
    Agent(AgentGrant),
}

impl Actor {
    pub fn id(&self) -> String {
        match self {
            Actor::Human(a) => a.clone(),
            Actor::Agent(g) => format!("agent:{}", g.key_id),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Actor::Human(_) => "human",
            Actor::Agent(_) => "agent",
        }
    }

    pub fn human(&self) -> Result<&str> {
        match self {
            Actor::Human(a) => Ok(a),
            Actor::Agent(_) => Err(LawhError::unauthenticated("LAWH.AUTH.CREDENTIAL_CLASS")),
        }
    }
}

/// A resolved tenant row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tenant {
    pub tenant_id: String,
    pub short: String,
    pub slug: String,
    pub kind: String,
    pub owner_account: String,
    pub generation: i64,
    pub sign_epoch: i64,
    pub verify_epoch: i64,
    pub grant_generation: i64,
    #[serde(skip)]
    pub fts_table: String,
    pub state: String,
}

pub(crate) const TENANT_COLS: &str = "tenant_id, short, slug, kind, owner_account, generation, sign_epoch, verify_epoch, grant_generation, fts_table, state";

pub(crate) fn tenant_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Tenant> {
    Ok(Tenant {
        tenant_id: r.get(0)?,
        short: r.get(1)?,
        slug: r.get(2)?,
        kind: r.get(3)?,
        owner_account: r.get(4)?,
        generation: r.get(5)?,
        sign_epoch: r.get(6)?,
        verify_epoch: r.get(7)?,
        grant_generation: r.get(8)?,
        fts_table: r.get(9)?,
        state: r.get(10)?,
    })
}

/// One operation's context: exactly one tenant and one actor.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub tenant: Tenant,
    pub actor: Actor,
}

impl Ctx {
    pub fn tid(&self) -> &str {
        &self.tenant.tenant_id
    }
}

/// A resolved project row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Project {
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub visibility: String,
    pub agreement_threshold: i64,
    pub event_seq: i64,
}

pub(crate) fn tenant_role(
    conn: &Connection,
    tenant_id: &str,
    account: &str,
) -> Result<Option<Role>> {
    let r: Option<String> = conn
        .query_row(
            "SELECT role FROM memberships WHERE tenant_id = ?1 AND account_id = ?2",
            params![tenant_id, account],
            |r| r.get(0),
        )
        .optional()?;
    r.map(|s| Role::parse(&s)).transpose()
}

/// Effective project level for a human account (None: no access).
pub(crate) fn project_level(
    conn: &Connection,
    tenant_id: &str,
    account: &str,
    project: &Project,
) -> Result<Option<Role>> {
    let Some(role) = tenant_role(conn, tenant_id, account)? else {
        return Ok(None);
    };
    if role >= Role::Admin {
        return Ok(Some(Role::Admin));
    }
    let mut stmt = conn.prepare_cached(
        "SELECT level FROM project_grants g WHERE g.tenant_id = ?1 AND g.project_id = ?2 AND (
            (g.subject_kind = 'account' AND g.subject_id = ?3) OR
            (g.subject_kind = 'group' AND g.subject_id IN (
                SELECT group_id FROM group_members WHERE tenant_id = ?1 AND account_id = ?3)))",
    )?;
    let mut best: Option<Role> = None;
    for level in stmt.query_map(params![tenant_id, project.project_id, account], |r| {
        r.get::<_, String>(0)
    })? {
        let l = Role::parse(&level?)?;
        best = Some(best.map_or(l, |b| b.max(l)));
    }
    if project.visibility == "members" {
        best = Some(best.map_or(role, |b| b.max(role)));
    }
    Ok(best)
}

pub(crate) const PROJECT_COLS: &str =
    "project_id, slug, title, visibility, agreement_threshold, event_seq";

pub(crate) fn project_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        project_id: r.get(0)?,
        slug: r.get(1)?,
        title: r.get(2)?,
        visibility: r.get(3)?,
        agreement_threshold: r.get(4)?,
        event_seq: r.get(5)?,
    })
}

/// Loads a project by id or slug **inside the tenant** (no authorization).
pub(crate) fn load_project(
    conn: &Connection,
    tenant_id: &str,
    reference: &str,
) -> Result<Option<Project>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {PROJECT_COLS} FROM projects WHERE tenant_id = ?1 AND (project_id = ?2 OR slug = ?2)
                 ORDER BY project_id = ?2 DESC LIMIT 1"
            ),
            params![tenant_id, reference],
            project_row,
        )
        .optional()?)
}

/// Authorizes `need` on a project; unknown and invisible projects are the same 404.
pub(crate) fn authorize_project(
    conn: &Connection,
    ctx: &Ctx,
    project: &Project,
    need: Need,
) -> Result<()> {
    match &ctx.actor {
        Actor::Human(account) => {
            let Some(level) = project_level(conn, ctx.tid(), account, project)? else {
                return Err(LawhError::not_found());
            };
            if level < need.role() {
                return Err(LawhError::forbidden("insufficient project role"));
            }
            Ok(())
        }
        Actor::Agent(grant) => {
            if !grant.projects.iter().any(|p| p == &project.project_id) {
                return Err(LawhError::not_found());
            }
            let Some(scope) = need.agent_scope() else {
                return Err(LawhError::unauthenticated("LAWH.AUTH.CREDENTIAL_CLASS"));
            };
            if !grant.scopes.iter().any(|s| s == scope) {
                return Err(LawhError::forbidden(
                    "agent scope does not cover this operation",
                ));
            }
            // Live sponsor authority: the sponsor must still hold the level now.
            let sponsor_level = project_level(conn, ctx.tid(), &grant.sponsor, project)?;
            if sponsor_level.is_none_or(|l| l < need.role()) {
                return Err(LawhError::unauthenticated("LAWH.AGENT.SPONSOR_REVOKED"));
            }
            Ok(())
        }
    }
}

/// Resolves and authorizes a project reference.
pub(crate) fn project_for(
    conn: &Connection,
    ctx: &Ctx,
    reference: &str,
    need: Need,
) -> Result<Project> {
    let project = load_project(conn, ctx.tid(), reference)?.ok_or_else(LawhError::not_found)?;
    authorize_project(conn, ctx, &project, need)?;
    Ok(project)
}

/// Project ids the actor may read (applied before any ranking, count or limit).
pub(crate) fn readable_projects(conn: &Connection, ctx: &Ctx) -> Result<Vec<Project>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {PROJECT_COLS} FROM projects WHERE tenant_id = ?1 ORDER BY project_id"
    ))?;
    let all: Vec<Project> = stmt
        .query_map([ctx.tid()], project_row)?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for p in all {
        if authorize_project(conn, ctx, &p, Need::Read).is_ok() {
            out.push(p);
        }
    }
    Ok(out)
}
