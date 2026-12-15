//! The issue sources connected to a project, and the one router every flow goes through.
//!
//! [`IssueSources`] holds one [`IssueTracker`] backend per [`Tracker`]. Flows never name a
//! backend:
//!
//! * `read` and `update` go to the reference's own tracker, and `create` with a parent to the
//!   parent's. A bare number (`#12`) means GitHub when the project's GitHub `origin` is
//!   connected, otherwise the local tracker ([`IssueSources::bare_target`]).
//! * `create` without a parent goes to [`IssueSources::create_target`]: a Linear account bound
//!   to the project, else the GitHub `origin`, else the local tracker.
//! * `find` asks every connected source, merges the answers newest first and applies the shared
//!   rules from [`crate::issues`]. A source that fails is noted, not fatal.
//!
//! Which sources a project has is each backend's own answer ([`IssueTracker::serves`]): the
//! local tracker always (once it is registered), GitHub when the project has a GitHub `origin`
//! the connectors can serve, and Linear when an account is bound to the project.
//!
//! Security alerts carry no labels, so Tamma keeps its own triage state for them in the
//! workflow database (`alert_triage`, see [`Workflows::alert_triage_mark`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use rusqlite::{params, OptionalExtension};
use serde_json::Value;

use crate::error::{Result, WorkflowError};
use crate::issues::{
    alert_is_untriaged, AlertQuery, AlertRef, AlertTriageState, FindKind, FindQuery, FindResult,
    Issue, IssueChange, IssueContext, IssueRef, IssueTracker, NewIssue, NoIssueTracker, SourceNote,
    Tracker, WorkItem, MAX_FIND,
};
use crate::ports::PortError;
use crate::service::Workflows;

/// The order `find` asks sources in (and notes failures in).
const ALL: [Tracker; 3] = [Tracker::Github, Tracker::Linear, Tracker::Local];

/// The backends connected to a project, keyed by tracker. A tracker with no backend behaves
/// like [`NoIssueTracker`]: it serves nothing and explains how to connect one.
#[derive(Debug, Clone, Default)]
pub struct IssueSources {
    backends: BTreeMap<Tracker, Arc<dyn IssueTracker>>,
}

fn invalid(message: &str) -> PortError {
    PortError {
        reason: Some("invalid".into()),
        message: message.to_owned(),
        retryable: false,
        outcome_unknown: false,
        data: None,
    }
}

impl IssueSources {
    pub fn new() -> Self {
        Self::default()
    }

    /// One backend for GitHub and Linear (no local tracker yet).
    pub fn single(backend: Arc<dyn IssueTracker>) -> Self {
        Self::new()
            .with(Tracker::Github, backend.clone())
            .with(Tracker::Linear, backend)
    }

    /// Registers `backend` for `tracker` (replacing any earlier one).
    pub fn with(mut self, tracker: Tracker, backend: Arc<dyn IssueTracker>) -> Self {
        self.register(tracker, backend);
        self
    }

    pub fn register(&mut self, tracker: Tracker, backend: Arc<dyn IssueTracker>) {
        self.backends.insert(tracker, backend);
    }

    fn backend(&self, tracker: Tracker) -> Arc<dyn IssueTracker> {
        self.backends
            .get(&tracker)
            .cloned()
            .unwrap_or_else(|| Arc::new(NoIssueTracker))
    }

    /// Whether `tracker` is connected for this project.
    pub fn serves(&self, ctx: &IssueContext, tracker: Tracker) -> bool {
        self.backends
            .get(&tracker)
            .is_some_and(|b| b.serves(ctx, tracker))
    }

    /// The trackers connected for this project, in a fixed order.
    pub fn connected(&self, ctx: &IssueContext) -> Vec<Tracker> {
        ALL.into_iter().filter(|t| self.serves(ctx, *t)).collect()
    }

    /// Where a new issue without a parent goes: a Linear account bound to the project, else
    /// the project's GitHub `origin`, else the local tracker.
    pub fn create_target(&self, ctx: &IssueContext) -> Tracker {
        if self.serves(ctx, Tracker::Linear) {
            Tracker::Linear
        } else if self.serves(ctx, Tracker::Github) {
            Tracker::Github
        } else {
            Tracker::Local
        }
    }

    /// What a bare number (`#12`) means in this project: the create target, except that a
    /// Linear issue always has a team key, so with Linear as the target a bare number still
    /// means the GitHub `origin` when there is one, else the local tracker.
    ///
    /// Either way that is the GitHub `origin` when it is connected, else the local tracker.
    pub fn bare_target(&self, ctx: &IssueContext) -> Tracker {
        if self.serves(ctx, Tracker::Github) {
            Tracker::Github
        } else {
            Tracker::Local
        }
    }

    /// `issue` with a bare number pointed at the project's own tracker.
    pub fn resolve(&self, ctx: &IssueContext, issue: &IssueRef) -> IssueRef {
        if issue.is_bare() {
            issue.clone().with_bare_target(self.bare_target(ctx))
        } else {
            issue.clone()
        }
    }

    /// Parses what a person or agent typed, for this project.
    pub fn parse(&self, ctx: &IssueContext, raw: &str) -> Result<IssueRef> {
        Ok(self.resolve(ctx, &IssueRef::parse(raw)?))
    }

    /// [`Self::resolve`] for a call. A bare number that lands on a tracker this project does
    /// not have, while some tracker is connected (say GitHub, but the folder has no GitHub
    /// `origin`), gets its own answer: "connect a tracker" would ask for what is already done.
    fn route(
        &self,
        ctx: &IssueContext,
        issue: &IssueRef,
    ) -> std::result::Result<IssueRef, PortError> {
        let resolved = self.resolve(ctx, issue);
        if !issue.is_bare() || self.serves(ctx, resolved.tracker) {
            return Ok(resolved);
        }
        let shown = issue.display();
        if self.backends.values().any(|b| b.has_github_origin(ctx)) {
            return Err(invalid(&format!(
                "Connect GitHub in Settings → Connectors to look up {shown}."
            )));
        }
        if self.backends.iter().any(|(t, b)| b.has_account(ctx, *t)) {
            return Err(invalid(&format!(
                "This project folder has no GitHub origin, so {shown} can't be looked up. Use the full issue link or key."
            )));
        }
        Ok(resolved)
    }

    pub fn read(
        &self,
        ctx: &IssueContext,
        issue: &IssueRef,
    ) -> std::result::Result<Issue, PortError> {
        let issue = self.route(ctx, issue)?;
        self.backend(issue.tracker).read(ctx, &issue)
    }

    pub fn update(
        &self,
        ctx: &IssueContext,
        issue: &IssueRef,
        change: &IssueChange,
        command_id: &str,
        confirmed: bool,
    ) -> std::result::Result<Value, PortError> {
        let issue = self.route(ctx, issue)?;
        let mut change = change.clone();
        if let Some(parent) = &change.set_parent {
            let parent = self.route(ctx, parent)?;
            if parent.tracker != issue.tracker {
                return Err(invalid(
                    "An issue and its parent must be in the same tracker.",
                ));
            }
            change.set_parent = Some(parent);
        }
        self.backend(issue.tracker)
            .update(ctx, &issue, &change, command_id, confirmed)
    }

    /// Files `new` in its parent's tracker, or in the project's create target.
    pub fn create(
        &self,
        ctx: &IssueContext,
        new: &NewIssue,
        command_id: &str,
        confirmed: bool,
    ) -> std::result::Result<Issue, PortError> {
        let mut new = new.clone();
        let tracker = match &new.parent {
            Some(parent) => {
                let parent = self.route(ctx, parent)?;
                let tracker = parent.tracker;
                new.parent = Some(parent);
                tracker
            }
            None => self.create_target(ctx),
        };
        self.backend(tracker)
            .create(ctx, tracker, &new, command_id, confirmed)
    }

    /// The open issue in the project's create target carrying `label` whose title is exactly
    /// `title`, and that tracker.
    pub fn find_open_titled(
        &self,
        ctx: &IssueContext,
        label: &str,
        title: &str,
    ) -> std::result::Result<(Tracker, Option<crate::issues::FoundIssue>), PortError> {
        let tracker = self.create_target(ctx);
        self.backend(tracker)
            .find_open_titled(ctx, tracker, label, title)
            .map(|f| (tracker, f))
    }

    /// An alert watcher's query goes to Linear when it names Linear, otherwise to GitHub.
    fn query_backend(query: &AlertQuery) -> Tracker {
        match query.tracker {
            Some(Tracker::Linear) => Tracker::Linear,
            _ => Tracker::Github,
        }
    }

    pub fn search(
        &self,
        ctx: &IssueContext,
        query: &AlertQuery,
    ) -> std::result::Result<Vec<crate::issues::AlertItem>, PortError> {
        self.backend(Self::query_backend(query)).search(ctx, query)
    }

    pub fn check_query(
        &self,
        ctx: &IssueContext,
        query: &AlertQuery,
    ) -> std::result::Result<(), PortError> {
        self.backend(Self::query_backend(query))
            .check_query(ctx, query)
    }

    /// Asks every connected source and applies the shared rules (see the module docs).
    /// `alert_state` is Tamma's own record of an alert (see [`Workflows::alert_triage`]).
    pub fn find(
        &self,
        ctx: &IssueContext,
        query: &FindQuery,
        alert_state: &dyn Fn(&AlertRef) -> Option<AlertTriageState>,
        blocked: &dyn Fn(&str) -> bool,
    ) -> FindResult {
        let query = FindQuery {
            kind: query.kind,
            limit: query.limit.clamp(1, MAX_FIND),
        };
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let note = |notes: &mut Vec<SourceNote>, tracker, e: PortError| {
            notes.push(SourceNote {
                tracker,
                error: tamma_core::redact::sanitize(&e.message, 300),
            });
        };
        for tracker in self.connected(ctx) {
            let backend = self.backend(tracker);
            let mut failed = false;
            match backend.find(ctx, tracker, &query) {
                Ok(found) => {
                    for mut summary in found {
                        // A backend answers for its own tracker only.
                        if summary.tracker != tracker {
                            continue;
                        }
                        // Work handed to another project holds the issue back.
                        summary.blocked |= blocked(&summary.reference);
                        let facts = summary.facts();
                        let keep = match query.kind {
                            FindKind::Ready => facts.is_ready(),
                            FindKind::Untriaged => facts.is_untriaged(),
                        };
                        if keep {
                            items.push(WorkItem::Issue(summary));
                        }
                    }
                }
                Err(e) => {
                    failed = true;
                    note(&mut notes, tracker, e);
                }
            }
            // Security alerts come from the GitHub repository and are only ever untriaged
            // work: they are triaged into issues before anything works on them.
            if tracker == Tracker::Github && query.kind == FindKind::Untriaged {
                match backend.find_alerts(ctx, query.limit) {
                    Ok(alerts) => {
                        for mut alert in alerts {
                            alert.triage = alert_state(&alert.alert);
                            if alert_is_untriaged(alert.open, alert.triage) {
                                items.push(WorkItem::Alert(alert));
                            }
                        }
                    }
                    // One note per source: the issue list's failure already says it.
                    Err(e) if !failed => note(&mut notes, tracker, e),
                    Err(_) => {}
                }
            }
        }
        // Backends return whole pages; only now, after the rules and Tamma's alert records
        // have filtered them, is the list cut to the limit. Newest first; ties keep the
        // source order. (A pick order that weighs people's labels,
        // with `blocked` and `wontfix` lowering priority, comes in a later change.)
        items.sort_by(|a, b| b.updated_at().cmp(a.updated_at()));
        items.truncate(query.limit);
        FindResult { items, notes }
    }
}

impl Workflows {
    /// Records Tamma's triage state for one alert of `project_id` (`issue` is the issue made
    /// from it, when converted).
    pub fn alert_triage_mark(
        &self,
        project_id: &str,
        alert: &AlertRef,
        state: AlertTriageState,
        issue: Option<&str>,
    ) -> Result<()> {
        crate::service::stable_id("project_id", project_id)?;
        if issue.is_some_and(|i| i.is_empty() || i.len() > 300) {
            return Err(WorkflowError::invalid("the issue reference is not valid"));
        }
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "INSERT INTO alert_triage (project_id, alert_key, state, issue, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (project_id, alert_key) DO UPDATE SET
                    state = excluded.state,
                    issue = COALESCE(excluded.issue, alert_triage.issue),
                    updated_at = excluded.updated_at",
                params![project_id, alert.key(), state.as_str(), issue, now],
            )?;
            Ok(())
        })
    }

    /// Tamma's triage record of one alert: its state, the issue made from it and when it
    /// changed.
    pub fn alert_triage(
        &self,
        project_id: &str,
        alert: &AlertRef,
    ) -> Result<Option<(AlertTriageState, Option<String>, String)>> {
        self.read(|c| {
            let row: Option<(String, Option<String>, String)> = c
                .query_row(
                    "SELECT state, issue, updated_at FROM alert_triage
                     WHERE project_id = ?1 AND alert_key = ?2",
                    params![project_id, alert.key()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok(row
                .and_then(|(state, issue, at)| Some((AlertTriageState::parse(&state)?, issue, at))))
        })
    }

    /// Every alert state recorded for `project_id`, by alert key.
    fn alert_triage_states(&self, project_id: &str) -> Result<HashMap<String, AlertTriageState>> {
        self.read(|c| {
            let mut stmt =
                c.prepare("SELECT alert_key, state FROM alert_triage WHERE project_id = ?1")?;
            let rows = stmt
                .query_map([project_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(k, s)| Some((k, AlertTriageState::parse(&s)?)))
                .collect())
        })
    }

    /// `find` across the project's sources, with alerts' triage state from its records.
    pub fn issue_find(&self, ctx: &IssueContext, query: &FindQuery) -> Result<FindResult> {
        let states = self.alert_triage_states(&ctx.project_id)?;
        let waiting = self.read(|c| crate::handoff::blocked_issues(c, &ctx.project_id))?;
        let sources = self.issue_sources();
        let blocked = |reference: &str| {
            waiting
                .iter()
                .any(|w| crate::handoff::same_issue(&sources, ctx, w, reference))
        };
        Ok(sources.find(ctx, query, &|a| states.get(&a.key()).copied(), &blocked))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issues::{
        AlertKind, AlertSummary, IssueSummary, RecordingIssues, AUTO_LABEL, TRIAGING_LABEL,
    };

    fn ctx() -> IssueContext {
        IssueContext {
            project_id: "p1".into(),
            repo_path: None,
            tracked_repos: Vec::new(),
        }
    }

    fn issue(tracker: Tracker, reference: &str, labels: &[&str], updated_at: &str) -> Issue {
        Issue {
            tracker,
            reference: reference.into(),
            title: format!("Title of {reference}"),
            body: "BODY_CANARY".into(),
            state: "open".into(),
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
            comments: vec![],
            linked_prs: vec![],
            url: String::new(),
            updated_at: updated_at.into(),
            parent: None,
            children: vec![],
            triaging: false,
            blocked: false,
            source_alert: None,
        }
    }

    /// GitHub, Linear and local fakes, each serving only its own tracker.
    fn three() -> (
        IssueSources,
        Arc<RecordingIssues>,
        Arc<RecordingIssues>,
        Arc<RecordingIssues>,
    ) {
        let gh = RecordingIssues::new();
        let lin = RecordingIssues::new();
        let local = RecordingIssues::new();
        let sources = IssueSources::new()
            .with(Tracker::Github, gh.clone())
            .with(Tracker::Linear, lin.clone())
            .with(Tracker::Local, local.clone());
        (sources, gh, lin, local)
    }

    fn refs(result: &FindResult) -> Vec<String> {
        result
            .items
            .iter()
            .map(|i| match i {
                WorkItem::Issue(s) => s.reference.clone(),
                WorkItem::Alert(a) => a.alert.key(),
            })
            .collect()
    }

    #[test]
    fn reads_and_updates_go_to_the_reference_tracker() {
        let (sources, gh, lin, local) = three();
        gh.add(issue(Tracker::Github, "acme/app#7", &[], "1"));
        lin.add(issue(Tracker::Linear, "ENG-3", &[], "1"));
        local.add(issue(Tracker::Local, "local#2", &[], "1"));
        let c = ctx();
        assert_eq!(
            sources
                .read(&c, &IssueRef::parse("#7").unwrap())
                .unwrap()
                .reference,
            "acme/app#7"
        );
        assert_eq!(
            sources
                .read(&c, &IssueRef::parse("ENG-3").unwrap())
                .unwrap()
                .reference,
            "ENG-3"
        );
        assert_eq!(
            sources
                .read(&c, &IssueRef::parse("local#2").unwrap())
                .unwrap()
                .reference,
            "local#2"
        );
        let change = IssueChange {
            triaging: Some(true),
            ..IssueChange::default()
        };
        sources
            .update(
                &c,
                &IssueRef::parse("local#2").unwrap(),
                &change,
                "c1",
                false,
            )
            .unwrap();
        assert!(local.issue("local#2").unwrap().triaging);
        assert!(gh.updates().is_empty() && lin.updates().is_empty());
        // A parent in another tracker is refused before any backend is asked.
        let cross = IssueChange {
            set_parent: Some(IssueRef::parse("ENG-3").unwrap()),
            ..IssueChange::default()
        };
        assert!(sources
            .update(
                &c,
                &IssueRef::parse("local#2").unwrap(),
                &cross,
                "c2",
                false
            )
            .is_err());
        assert_eq!(local.updates().len(), 1);
    }

    #[test]
    fn the_create_target_is_linear_then_github_then_local() {
        let (sources, gh, lin, local) = three();
        let c = ctx();
        let new = NewIssue {
            title: "New".into(),
            ..NewIssue::default()
        };
        // Linear bound: Linear. A bare number still means the GitHub origin.
        assert_eq!(sources.create_target(&c), Tracker::Linear);
        assert_eq!(sources.bare_target(&c), Tracker::Github);
        let made = sources.create(&c, &new, "k1", false).unwrap();
        assert_eq!(
            (made.tracker, made.reference.as_str()),
            (Tracker::Linear, "ENG-1")
        );
        // Linear bound, no GitHub: a bare number is local.
        gh.set_serves(Tracker::Github, false);
        assert_eq!(sources.create_target(&c), Tracker::Linear);
        assert_eq!(sources.bare_target(&c), Tracker::Local);
        // No Linear: the GitHub origin.
        gh.set_serves(Tracker::Github, true);
        lin.set_serves(Tracker::Linear, false);
        assert_eq!(sources.create_target(&c), Tracker::Github);
        assert_eq!(sources.bare_target(&c), Tracker::Github);
        assert_eq!(
            sources.create(&c, &new, "k2", false).unwrap().reference,
            "acme/app#1"
        );
        // Neither: local, and a bare number is local too.
        gh.set_serves(Tracker::Github, false);
        assert_eq!(sources.create_target(&c), Tracker::Local);
        assert_eq!(sources.bare_target(&c), Tracker::Local);
        assert_eq!(
            sources.create(&c, &new, "k3", false).unwrap().reference,
            "local#1"
        );
        let bare = sources.parse(&c, "#4").unwrap();
        assert_eq!(
            (bare.tracker, bare.display()),
            (Tracker::Local, "local#4".into())
        );
        // Retrying with the same command id files nothing new.
        assert_eq!(
            sources.create(&c, &new, "k3", false).unwrap().reference,
            "local#1"
        );
        assert_eq!(local.creates().len(), 1);
        // A parent decides the tracker, whatever the target.
        let child = NewIssue {
            parent: Some(IssueRef::parse("ENG-1").unwrap()),
            ..new.clone()
        };
        let made = sources.create(&c, &child, "k4", false).unwrap();
        assert_eq!(
            (made.tracker, made.parent.as_deref()),
            (Tracker::Linear, Some("ENG-1"))
        );
    }

    #[test]
    fn create_on_a_tracker_that_cannot_yet_says_so() {
        let sources = IssueSources::single(Arc::new(NoIssueTracker))
            .with(Tracker::Local, Arc::new(NoIssueTracker));
        let e = sources
            .create(&ctx(), &NewIssue::default(), "k", false)
            .unwrap_err();
        assert!(
            e.message.contains("can't create issues yet"),
            "{}",
            e.message
        );
    }

    #[test]
    fn find_merges_every_source_newest_first() {
        let (sources, gh, lin, _local) = three();
        gh.add(issue(
            Tracker::Github,
            "acme/app#1",
            &["bug"],
            "2026-11-01T00:00:00Z",
        ));
        gh.add(issue(
            Tracker::Github,
            "acme/app#2",
            &["tamma:docs", AUTO_LABEL],
            "2026-11-03T00:00:00Z",
        ));
        lin.add(issue(Tracker::Linear, "ENG-1", &[], "2026-11-02T00:00:00Z"));
        lin.add(issue(
            Tracker::Linear,
            "ENG-2",
            &["Frontend", "tamma:ui-bug", AUTO_LABEL],
            "2026-11-04T00:00:00Z",
        ));
        gh.add_alert(AlertSummary {
            alert: AlertRef {
                source: AlertKind::Dependabot,
                repo: "acme/app".into(),
                number: 5,
            },
            title: "lodash prototype pollution".into(),
            severity: Some("high".into()),
            open: true,
            updated_at: "2026-11-05T00:00:00Z".into(),
            url: String::new(),
            triage: None,
        });
        let c = ctx();
        let untriaged = sources.find(
            &c,
            &FindQuery {
                kind: FindKind::Untriaged,
                limit: 10,
            },
            &|_| None,
            &|_| false,
        );
        assert_eq!(
            refs(&untriaged),
            ["dependabot:acme/app#5", "ENG-1", "acme/app#1"]
        );
        assert!(untriaged.notes.is_empty());
        let ready = sources.find(
            &c,
            &FindQuery {
                kind: FindKind::Ready,
                limit: 10,
            },
            &|_| None,
            &|_| false,
        );
        // Linear being bound hides no GitHub item.
        assert_eq!(refs(&ready), ["ENG-2", "acme/app#2"]);
        // People's labels stay on the item, in order.
        let WorkItem::Issue(first) = &ready.items[0] else {
            panic!()
        };
        assert_eq!(first.labels, ["Frontend", "tamma:ui-bug", AUTO_LABEL]);
        // No body text in a summary.
        assert!(!serde_json::to_string(&ready)
            .unwrap()
            .contains("BODY_CANARY"));
        // A converted alert is no longer untriaged.
        let again = sources.find(
            &c,
            &FindQuery {
                kind: FindKind::Untriaged,
                limit: 2,
            },
            &|a| (a.number == 5).then_some(AlertTriageState::Converted),
            &|_| false,
        );
        assert_eq!(refs(&again), ["ENG-1", "acme/app#1"]);
    }

    #[test]
    fn a_failing_source_is_noted_and_the_others_still_answer() {
        let (sources, gh, lin, _local) = three();
        gh.fail_finds(Some("GitHub is unreachable"));
        lin.add(issue(Tracker::Linear, "ENG-1", &[], "1"));
        let out = sources.find(
            &ctx(),
            &FindQuery {
                kind: FindKind::Untriaged,
                limit: 10,
            },
            &|_| None,
            &|_| false,
        );
        assert_eq!(refs(&out), ["ENG-1"]);
        // Issues and alerts both failed: one note for the source, not two.
        assert_eq!(out.notes.len(), 1, "{:?}", out.notes);
        assert_eq!(out.notes[0].tracker, Tracker::Github);
        assert!(out.notes[0].error.contains("unreachable"));
    }

    fn alert(number: u64, updated_at: &str) -> AlertSummary {
        AlertSummary {
            alert: AlertRef {
                source: AlertKind::Dependabot,
                repo: "acme/app".into(),
                number,
            },
            title: format!("Alert {number}"),
            severity: None,
            open: true,
            updated_at: updated_at.into(),
            url: String::new(),
            triage: None,
        }
    }

    #[test]
    fn handled_alerts_never_hide_newer_untriaged_ones() {
        let (sources, gh, _lin, _local) = three();
        // `limit` alerts Tamma already handled, newest first, then one nobody has triaged.
        for n in 1..=3 {
            gh.add_alert(alert(n, &format!("2026-11-0{}T00:00:00Z", 9 - n)));
        }
        gh.add_alert(alert(4, "2026-11-01T00:00:00Z"));
        let handled = |a: &AlertRef| match a.number {
            1 => Some(AlertTriageState::Converted),
            2 => Some(AlertTriageState::Dismissed),
            3 => Some(AlertTriageState::Triaging),
            _ => None,
        };
        let out = sources.find(
            &ctx(),
            &FindQuery {
                kind: FindKind::Untriaged,
                limit: 3,
            },
            &handled,
            &|_| false,
        );
        assert_eq!(refs(&out), ["dependabot:acme/app#4"]);
    }

    #[test]
    fn a_bare_number_without_a_github_origin_says_so() {
        let (sources, gh, lin, local) = three();
        // GitHub is connected but the folder has no GitHub origin, and there is no local
        // tracker yet: `#12` cannot be looked up, and asking to connect a tracker would be
        // wrong.
        gh.set_serves(Tracker::Github, false);
        local.set_serves(Tracker::Local, false);
        lin.set_serves(Tracker::Linear, false);
        let e = sources
            .read(&ctx(), &IssueRef::parse("#12").unwrap())
            .unwrap_err();
        assert!(
            e.message
                .contains("no GitHub origin, so #12 can't be looked up"),
            "{}",
            e.message
        );
        assert!(local.reads().is_empty() && gh.reads().is_empty());
        // The folder has a GitHub origin but GitHub can't serve it: connect GitHub.
        gh.set_github_origin(true);
        let e = sources
            .read(&ctx(), &IssueRef::parse("#12").unwrap())
            .unwrap_err();
        assert_eq!(
            e.message,
            "Connect GitHub in Settings → Connectors to look up #12."
        );
        gh.set_github_origin(false);
        // Explicit references still go where they say.
        gh.add(issue(Tracker::Github, "acme/app#12", &[], "1"));
        assert!(sources
            .read(&ctx(), &IssueRef::parse("acme/app#12").unwrap())
            .is_ok());
        // With nothing connected at all, the answer is to connect a tracker.
        let none = IssueSources::single(Arc::new(NoIssueTracker))
            .with(Tracker::Local, Arc::new(NoIssueTracker));
        let e = none
            .read(&ctx(), &IssueRef::parse("#12").unwrap())
            .unwrap_err();
        assert!(
            e.message.contains("Connect GitHub or Linear"),
            "{}",
            e.message
        );
    }

    #[test]
    fn sources_that_do_not_serve_the_project_are_not_asked() {
        let (sources, gh, lin, local) = three();
        lin.set_serves(Tracker::Linear, false);
        local.set_serves(Tracker::Local, false);
        lin.fail_finds(Some("never asked"));
        let mut marked = issue(Tracker::Github, "acme/app#9", &[], "1");
        marked.labels.push(TRIAGING_LABEL.into());
        gh.add(marked);
        let out = sources.find(
            &ctx(),
            &FindQuery {
                kind: FindKind::Untriaged,
                limit: 10,
            },
            &|_| None,
            &|_| false,
        );
        assert!(out.items.is_empty(), "the triaging marker skips it");
        assert!(out.notes.is_empty());
        assert_eq!(sources.connected(&ctx()), [Tracker::Github]);
    }

    #[test]
    fn summaries_from_another_tracker_are_dropped() {
        let (sources, gh, _lin, _local) = three();
        gh.add(issue(Tracker::Linear, "ENG-9", &[], "1"));
        let s: Vec<IssueSummary> = gh
            .find(
                &ctx(),
                Tracker::Linear,
                &FindQuery {
                    kind: FindKind::Untriaged,
                    limit: 5,
                },
            )
            .unwrap();
        assert_eq!(s.len(), 1);
        // The router asks the Linear backend for Linear, never the GitHub one.
        let out = sources.find(
            &ctx(),
            &FindQuery {
                kind: FindKind::Untriaged,
                limit: 10,
            },
            &|_| None,
            &|_| false,
        );
        assert!(out.items.is_empty());
    }
}
