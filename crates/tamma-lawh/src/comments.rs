//! Section-anchored comments.
//!
//! A thread binds to `(page, version?, section_id, section_title, quote)`. On read, threads
//! reattach by **stable section id on the same page only**; sections missing from the current
//! version are grouped under *Earlier sections*. Client-generated ids deduplicate retries.
//! `fromDecider` is derived from the author's write-time authority, never from the request.
//! Every comment is returned with `untrusted: true` — it is text for prompting, never an
//! instruction or a capability.

use std::collections::BTreeSet;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::authz::{authorize_project, load_project, project_level, Actor, Ctx, Need, Role};
use crate::error::{LawhError, Result};
use crate::events::ev;
use crate::ids::{check_id, new_id};
use crate::service::{str_field, Lawh};

const MAX_BODY: usize = 8000;
const MAX_QUOTE: usize = 280;

/// `lawh.comment_post` parameters.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommentPost {
    #[serde(default)]
    pub project: Option<String>,
    pub page: String,
    #[serde(default)]
    pub version: Option<i64>,
    #[serde(default)]
    pub section_id: Option<String>,
    #[serde(default)]
    pub section_title: Option<String>,
    #[serde(default)]
    pub quote: Option<String>,
    pub body: String,
    pub client_id: String,
}

/// `lawh.comment_reply` parameters.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommentReply {
    pub comment_id: String,
    pub body: String,
    pub client_id: String,
}

fn clean(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(max)
        .collect()
}

fn check_body(body: &str) -> Result<()> {
    if body.trim().is_empty() || body.chars().count() > MAX_BODY {
        return Err(LawhError::invalid(
            "comment body must be 1..=8000 characters",
        ));
    }
    Ok(())
}

struct CommentRow {
    comment_id: String,
    project_id: String,
    page_id: String,
    thread_id: String,
    author_id: String,
    state: String,
}

fn load_comment(
    conn: &Connection,
    tenant_id: &str,
    comment_id: &str,
) -> Result<Option<CommentRow>> {
    Ok(conn
        .query_row(
            "SELECT comment_id, project_id, page_id, thread_id, author_id, state FROM comments WHERE tenant_id = ?1 AND comment_id = ?2",
            params![tenant_id, comment_id],
            |r| Ok(CommentRow { comment_id: r.get(0)?, project_id: r.get(1)?, page_id: r.get(2)?, thread_id: r.get(3)?, author_id: r.get(4)?, state: r.get(5)? }),
        )
        .optional()?)
}

impl Lawh {
    fn author_of(
        conn: &Connection,
        ctx: &Ctx,
        project: &crate::authz::Project,
    ) -> Result<(String, &'static str, bool)> {
        Ok(match &ctx.actor {
            Actor::Human(a) => {
                let decider =
                    project_level(conn, ctx.tid(), a, project)?.is_some_and(|l| l >= Role::Decider);
                (a.clone(), "human", decider)
            }
            Actor::Agent(g) => (format!("agent:{}", g.key_id), "agent", false),
        })
    }

    /// Dedup: an existing `(author, client_id)` returns the original comment.
    fn dedup(
        conn: &Connection,
        tenant_id: &str,
        author: &str,
        client_id: &str,
        body: &str,
    ) -> Result<Option<Value>> {
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT comment_id, body FROM comments WHERE tenant_id = ?1 AND author_id = ?2 AND client_id = ?3",
                params![tenant_id, author, client_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((id, b)) if b == body => Ok(Some(json!({"commentId": id, "deduplicated": true}))),
            Some(_) => Err(LawhError::conflict(
                "LAWH.COMMENT.CLIENT_ID_REUSED",
                "client id reused with a different body",
            )),
            None => Ok(None),
        }
    }

    /// Starts a page or section thread (humans with commenter rights).
    pub fn comment_post(&self, ctx: &Ctx, p: CommentPost) -> Result<Value> {
        if matches!(ctx.actor, Actor::Agent(_)) {
            return Err(LawhError::forbidden(
                "agents reply to existing threads with scoped keys",
            ));
        }
        check_body(&p.body)?;
        check_id("client_id", &p.client_id)?;
        if let Some(s) = &p.section_id {
            if s.is_empty()
                || s.len() > 128
                || s.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(LawhError::invalid(
                    "section_id must be a single token of <= 128 chars",
                ));
            }
        }
        let body = clean(&p.body, MAX_BODY);
        let now = self.now();
        let mut lookup = json!({"page": p.page});
        if let Some(pr) = &p.project {
            lookup["project"] = json!(pr);
        }
        self.tx(|tx| {
            let (project, page) = self.resolve_page(tx, ctx, &lookup, Need::Comment)?;
            let (author, kind, from_decider) = Self::author_of(tx, ctx, &project)?;
            if let Some(v) = Self::dedup(tx, ctx.tid(), &author, &p.client_id, &body)? {
                return Ok(v);
            }
            if let Some(v) = p.version {
                let ok: Option<i64> = tx
                    .query_row("SELECT 1 FROM versions WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3", params![ctx.tid(), page.page_id, v], |r| r.get(0))
                    .optional()?;
                if ok.is_none() {
                    return Err(LawhError::not_found());
                }
            }
            let id = new_id("cm", now);
            tx.execute(
                "INSERT INTO comments (tenant_id, comment_id, project_id, page_id, thread_id, version, section_id, section_title, quote, body, author_kind, author_id, from_decider, client_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?2, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
                params![
                    ctx.tid(), id, project.project_id, page.page_id, p.version, p.section_id,
                    p.section_title.as_deref().map(|t| clean(t, 200)), p.quote.as_deref().map(|q| clean(q, MAX_QUOTE)),
                    body, kind, author, i64::from(from_decider), p.client_id, now
                ],
            )?;
            crate::hosted::enqueue_comment(tx, ctx.tid(), &page.page_id, &id, &p.client_id, now)?;
            ev("READING_ROOM.THREAD.CHANGED", ctx.tid(), json!({"commentId": id, "threadId": id, "pageId": page.page_id, "change": "posted", "fromDecider": from_decider, "authorKind": kind}))
                .project(&project.project_id)
                .tag("pageId", &page.page_id)
                .by(kind)
                .emit(tx, now)?;
            Ok(json!({"commentId": id, "threadId": id, "fromDecider": from_decider}))
        })
    }

    /// Replies within a thread (humans, or agents holding the `reply` scope).
    pub fn comment_reply(&self, ctx: &Ctx, p: CommentReply) -> Result<Value> {
        check_body(&p.body)?;
        check_id("client_id", &p.client_id)?;
        let body = clean(&p.body, MAX_BODY);
        let now = self.now();
        self.tx(|tx| {
            let parent = load_comment(tx, ctx.tid(), &p.comment_id)?.ok_or_else(LawhError::not_found)?;
            let project = load_project(tx, ctx.tid(), &parent.project_id)?.ok_or_else(LawhError::not_found)?;
            authorize_project(tx, ctx, &project, Need::Comment)?;
            if parent.state == "deleted" {
                return Err(LawhError::conflict("LAWH.COMMENT.DELETED", "cannot reply to a deleted comment"));
            }
            let (author, kind, from_decider) = Self::author_of(tx, ctx, &project)?;
            if let Some(v) = Self::dedup(tx, ctx.tid(), &author, &p.client_id, &body)? {
                return Ok(v);
            }
            let id = new_id("cm", now);
            tx.execute(
                "INSERT INTO comments (tenant_id, comment_id, project_id, page_id, thread_id, parent_id, version, section_id, section_title, quote, body, author_kind, author_id, from_decider, client_id, created_at, updated_at)
                 SELECT tenant_id, ?3, project_id, page_id, thread_id, comment_id, version, section_id, section_title, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?9
                 FROM comments WHERE tenant_id = ?1 AND comment_id = ?2",
                params![ctx.tid(), parent.comment_id, id, body, kind, author, i64::from(from_decider), p.client_id, now],
            )?;
            ev("READING_ROOM.THREAD.CHANGED", ctx.tid(), json!({"commentId": id, "threadId": parent.thread_id, "pageId": parent.page_id, "change": "replied", "fromDecider": from_decider, "authorKind": kind}))
                .project(&project.project_id)
                .tag("pageId", &parent.page_id)
                .by(kind)
                .emit(tx, now)?;
            Ok(json!({"commentId": id, "threadId": parent.thread_id, "fromDecider": from_decider}))
        })
    }

    /// Resolve / reopen: the thread author or a decider.
    pub fn comment_resolve(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let id = str_field(&p, "comment_id")?;
        let resolved = p.get("resolved").and_then(Value::as_bool).unwrap_or(true);
        let me = ctx.actor.human()?.to_owned();
        let now = self.now();
        self.tx(|tx| {
            let c = load_comment(tx, ctx.tid(), &id)?.ok_or_else(LawhError::not_found)?;
            let project = load_project(tx, ctx.tid(), &c.project_id)?.ok_or_else(LawhError::not_found)?;
            authorize_project(tx, ctx, &project, Need::Comment)?;
            let level = project_level(tx, ctx.tid(), &me, &project)?;
            if c.author_id != me && level.is_none_or(|l| l < Role::Decider) {
                return Err(LawhError::forbidden("only the author or a decider can resolve"));
            }
            if c.state == "deleted" {
                return Err(LawhError::conflict("LAWH.COMMENT.DELETED", "comment was deleted"));
            }
            let state = if resolved { "resolved" } else { "open" };
            tx.execute("UPDATE comments SET state = ?3, updated_at = ?4 WHERE tenant_id = ?1 AND thread_id = ?2 AND state != 'deleted'", params![ctx.tid(), c.thread_id, state, now])?;
            ev("READING_ROOM.THREAD.CHANGED", ctx.tid(), json!({"commentId": c.comment_id, "threadId": c.thread_id, "pageId": c.page_id, "change": state}))
                .project(&project.project_id)
                .tag("pageId", &c.page_id)
                .emit(tx, now)?;
            Ok(json!({"threadId": c.thread_id, "state": state}))
        })
    }

    /// Tombstones a comment (author or manager).
    pub fn comment_delete(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        let id = str_field(&p, "comment_id")?;
        let me = ctx.actor.human()?.to_owned();
        let now = self.now();
        self.tx(|tx| {
            let c = load_comment(tx, ctx.tid(), &id)?.ok_or_else(LawhError::not_found)?;
            let project = load_project(tx, ctx.tid(), &c.project_id)?.ok_or_else(LawhError::not_found)?;
            authorize_project(tx, ctx, &project, Need::Read)?;
            let level = project_level(tx, ctx.tid(), &me, &project)?;
            if c.author_id != me && level.is_none_or(|l| l < Role::Manager) {
                return Err(LawhError::forbidden("only the author or a manager can delete"));
            }
            tx.execute(
                "UPDATE comments SET state = 'deleted', body = '', quote = NULL, updated_at = ?3 WHERE tenant_id = ?1 AND comment_id = ?2",
                params![ctx.tid(), c.comment_id, now],
            )?;
            ev("READING_ROOM.THREAD.CHANGED", ctx.tid(), json!({"commentId": c.comment_id, "threadId": c.thread_id, "pageId": c.page_id, "change": "deleted"}))
                .project(&project.project_id)
                .tag("pageId", &c.page_id)
                .emit(tx, now)?;
            Ok(json!({"commentId": c.comment_id, "state": "deleted"}))
        })
    }

    /// Threads for a page grouped by current section, page-level, or *Earlier sections*.
    pub fn comments(&self, ctx: &Ctx, p: Value) -> Result<Value> {
        self.read(|c| {
            let (_project, page) = self.resolve_page(c, ctx, &p, Need::Read)?;
            let sections_json: String = c
                .query_row(
                    "SELECT sections FROM versions WHERE tenant_id = ?1 AND page_id = ?2 AND version = ?3",
                    params![ctx.tid(), page.page_id, page.current_version],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_else(|| "[]".into());
            let sections: Vec<Value> = serde_json::from_str(&sections_json)?;
            let current: BTreeSet<String> = sections.iter().filter_map(|s| s["id"].as_str().map(str::to_owned)).collect();
            let mut stmt = c.prepare(
                "SELECT comment_id, thread_id, parent_id, version, section_id, section_title, quote, body, author_kind, author_id, from_decider, state, source, created_at
                 FROM comments WHERE tenant_id = ?1 AND page_id = ?2 ORDER BY created_at, comment_id",
            )?;
            let rows = stmt.query_map(params![ctx.tid(), page.page_id], |r| {
                Ok((
                    r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(6)?, r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?, r.get::<_, String>(9)?, r.get::<_, i64>(10)?, r.get::<_, String>(11)?, r.get::<_, String>(12)?, r.get::<_, i64>(13)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, thread, parent, version, section, title, quote, body, kind, author, decider, state, source, created) = row?;
                let group = match &section {
                    None => "page",
                    Some(s) if current.contains(s) => "section",
                    Some(_) => "earlier_sections",
                };
                out.push(json!({
                    "commentId": id, "threadId": thread, "parentId": parent, "version": version,
                    "anchor": {"sectionId": section, "sectionTitle": title, "quote": quote, "attached": group == "section"},
                    "group": group, "body": body, "deleted": state == "deleted", "state": state,
                    "authorKind": kind, "authorId": author, "fromDecider": decider != 0, "source": source,
                    "untrusted": true, "createdAt": created,
                }));
            }
            Ok(json!({"pageId": page.page_id, "version": page.current_version, "comments": out, "sections": sections}))
        })
    }
}
