//! Smart HTTP receive-pack for a single managed branch. Credentials stay in the
//! connector transport. Git packs exactly the objects missing from the advertised base.
use std::{collections::BTreeMap, path::Path};

use super::{AccessKind, Connectors};
use crate::{
    error::{ConnectorError, Result},
    http::{Api, Auth},
    ids::ConnectorKind,
};
use tamma_git::runner::{is_full_oid, Git};

fn packets(mut bytes: &[u8]) -> Result<Vec<&[u8]>> {
    let mut lines = Vec::new();
    while !bytes.is_empty() {
        let size = bytes
            .get(..4)
            .and_then(|p| std::str::from_utf8(p).ok())
            .and_then(|s| usize::from_str_radix(s, 16).ok())
            .ok_or_else(|| ConnectorError::invalid("malformed git packet length"))?;
        if size == 0 {
            bytes = &bytes[4..];
            continue;
        }
        let data = bytes
            .get(4..size)
            .ok_or_else(|| ConnectorError::invalid("truncated git packet"))?;
        lines.push(data);
        bytes = &bytes[size..];
    }
    Ok(lines)
}

fn publish(
    api: &Api<'_>,
    git: &Git,
    wt: &Path,
    branch: &str,
    head: &str,
    base: &str,
) -> Result<()> {
    let raw = api.send_bytes(
        "GET",
        "/info/refs?service=git-receive-pack",
        "application/x-git-receive-pack-advertisement",
        None,
        None,
    )?;
    let mut refs = BTreeMap::new();
    for line in packets(&raw.body)? {
        let record = line.split(|b| *b == 0).next().unwrap_or_default();
        if let Some((oid, name)) = std::str::from_utf8(record)
            .ok()
            .and_then(|v| v.trim_end().split_once(' '))
        {
            if is_full_oid(oid) {
                refs.insert(name, oid);
            }
        }
    }
    let old = refs.get(branch).copied();
    if old == Some(head) {
        return Ok(());
    }
    if let Some(old) = old {
        if !git.is_ancestor(wt, old, head)? {
            return Err(ConnectorError::invalid("remote workflow branch diverged"));
        }
    }
    let base = refs
        .get(format!("refs/heads/{base}").as_str())
        .ok_or_else(|| ConnectorError::invalid("remote base branch is missing"))?;
    let exclude = old.unwrap_or(base);
    // A missing remote base object requires fetching first. Never upload unrelated history.
    if !git.is_ancestor(wt, exclude, head)? {
        return Err(ConnectorError::invalid(
            "fetch and integrate the remote base first",
        ));
    }
    // Exactly what the pack carries, commit by commit, through the staged-secret guard before
    // anything is sent.
    tamma_git::hygiene::guard(
        &tamma_git::hygiene::range_changes(git, wt, Some(exclude), head)?,
        tamma_git::hygiene::Guarded::Push,
    )?;
    let pack = git
        .cmd(wt)
        .args(["pack-objects", "--stdout", "--revs"])
        .stdin(format!("{head}\n^{exclude}\n").into_bytes())
        .run()?;
    let zero = "0".repeat(head.len());
    let command = format!("{} {head} {branch}\0report-status\n", old.unwrap_or(&zero));
    let mut body = format!("{:04x}{command}0000", command.len() + 4).into_bytes();
    body.extend(pack.stdout);
    let raw = api.send_bytes(
        "POST",
        "/git-receive-pack",
        "application/x-git-receive-pack-result",
        Some("application/x-git-receive-pack-request"),
        Some(body),
    )?;
    let status = packets(&raw.body)?;
    if !status.contains(&b"unpack ok\n".as_slice())
        || !status.contains(&format!("ok {branch}\n").as_bytes())
    {
        return Err(ConnectorError::invalid(
            "remote did not accept the workflow branch",
        ));
    }
    Ok(())
}

impl Connectors {
    /// Publish a reviewed local commit through the bound GitHub account and HTTPS transport.
    /// `git` is the run worktree's guarded git (its settings as recorded, no hook, no filter).
    #[allow(clippy::too_many_arguments)]
    pub fn push_workflow_branch(
        &self,
        account: &str,
        project_id: &str,
        run_id: Option<&str>,
        slug: &str,
        git: &Git,
        wt: &Path,
        branch: &str,
        head: &str,
        base: &str,
    ) -> Result<()> {
        crate::ids::validate_repo(slug)?;
        if slug.split('/').count() != 2
            || !slug.split('/').all(|p| {
                p != "."
                    && p != ".."
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
            || !is_full_oid(head)
            || !branch.starts_with("refs/heads/tamma/")
        {
            return Err(ConnectorError::invalid("invalid workflow push target"));
        }
        tamma_git::runner::validate_user_ref(branch)?;
        let account = self.require_account(account)?;
        if account.kind != ConnectorKind::Github
            || account.host != "github.com"
            || account.status != "active"
        {
            return Err(ConnectorError::invalid(
                "push requires an active github.com binding",
            ));
        }
        let proof = self.guard_repo_access(
            &account,
            Some(project_id),
            run_id,
            slug,
            None,
            "git.push",
            AccessKind::Write,
        )?;
        // Never push a secret: the commits being published pass the secret commit guard.
        tamma_git::secret_guard::guard_range(
            git,
            wt,
            (!base.is_empty() && is_full_oid(base)).then_some(base),
            head,
        )?;
        self.with_api(
            &account,
            Some(&format!("https://github.com/{slug}.git")),
            proof,
            |api| {
                let api = Api {
                    auth: Auth::Basic {
                        username: "x-access-token".into(),
                    },
                    base: api.base.clone(),
                    budget_key: api.budget_key.clone(),
                    ..*api
                };
                publish(&api, git, wt, branch, head, base)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::{Budgets, HttpRequest, HttpResponse, HttpTransport, TransportError},
        vault::Secret,
    };
    use std::path::PathBuf;

    #[derive(Debug)]
    struct ReceivePack(PathBuf);
    impl HttpTransport for ReceivePack {
        fn send(&self, req: &HttpRequest) -> std::result::Result<HttpResponse, TransportError> {
            assert!(req.header("authorization").unwrap().starts_with("Basic "));
            let git = Git::system().unwrap();
            let mut cmd = git.cmd(&self.0).args(["receive-pack", "--stateless-rpc"]);
            if req.method == "GET" {
                cmd = cmd.arg("--advertise-refs");
            }
            if let Some(body) = &req.body {
                cmd = cmd.stdin(body.clone());
            }
            Ok(HttpResponse::new(200, cmd.arg(".").run().unwrap().stdout))
        }
    }

    #[test]
    fn git_advertisement_error_redacts_credentials() {
        let git = Git::system().unwrap();
        crate::testing::assert_redacted_failure(
            &crate::testing::Scripted::new(),
            "GET",
            "/info/refs",
            |api| publish(api, &git, Path::new("."), "refs/heads/topic", "", "main"),
        );
    }

    #[test]
    fn git_receive_error_redacts_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let git = Git::system().unwrap();
        git.cmd(repo).args(["init", "-b", "main"]).run().unwrap();
        git.cmd(repo)
            .checkpoint_identity()
            .args([
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ])
            .run()
            .unwrap();
        let head = git.head(repo).unwrap().unwrap();
        let line = format!("{head} refs/heads/main\n");
        let advertisement = format!("{:04x}{line}0000", line.len() + 4);
        let transport = crate::testing::Scripted::new();
        transport.on(
            "GET",
            "/info/refs",
            HttpResponse::new(200, advertisement.into_bytes()),
        );
        crate::testing::assert_redacted_failure(&transport, "POST", "/git-receive-pack", |api| {
            publish(api, &git, repo, "refs/heads/topic", &head, "main")
        });
    }

    #[test]
    fn receives_reviewed_commit_and_replays_without_force() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let git = Git::system().unwrap();
        git.cmd(repo).args(["init", "-b", "main"]).run().unwrap();
        let commit = |msg: &str| {
            git.cmd(repo)
                .checkpoint_identity()
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-m",
                    msg,
                ])
                .run()
                .unwrap()
        };
        commit("base");
        git.cmd(repo)
            .args(["clone", "--bare", ".", "remote.git"])
            .run()
            .unwrap();
        commit("reviewed");
        let head = git.head(repo).unwrap().unwrap();
        let remote = ReceivePack(repo.join("remote.git"));
        let api = Api {
            transport: &remote,
            base: "https://github.com/example/repo.git".into(),
            auth: Auth::Basic {
                username: "fixture".into(),
            },
            secret: &Secret::new("fixture-push-token-0001").unwrap(),
            budgets: &Budgets::new(),
            budget_key: "fixture".into(),
        };
        let branch = "refs/heads/tamma/example";
        for _ in 0..2 {
            publish(&api, &git, repo, branch, &head, "main").unwrap();
        }
        assert_eq!(git.resolve_commit(&remote.0, branch).unwrap().oid, head);
        let base = git.resolve_commit(&remote.0, "main").unwrap().oid;
        assert!(publish(&api, &git, repo, branch, &base, "main").is_err());
    }

    #[test]
    fn a_secret_anywhere_in_the_push_range_is_never_sent() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let git = Git::system().unwrap();
        git.cmd(repo).args(["init", "-b", "main"]).run().unwrap();
        // Plain git, as a person might commit outside Tamma: Tamma's own commits are already
        // refused by the commit guard, so only the push check stands between this and the remote.
        let commit = |msg: &str| {
            let ok = tamma_core::process::Cmd::new("git")
                .current_dir(repo)
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                ])
                .args(["-c", "commit.gpgsign=false", "commit", "--no-verify", "-q"])
                .args(["--allow-empty", "-m", msg])
                .status()
                .unwrap()
                .success();
            assert!(ok, "commit {msg}");
        };
        commit("base");
        git.cmd(repo)
            .args(["clone", "--bare", ".", "remote.git"])
            .run()
            .unwrap();
        // Committed, then deleted again: the commit that added it is still in the range.
        std::fs::write(repo.join(".env"), "TOKEN=canary-value\n").unwrap();
        git.cmd(repo).args(["add", "--", ".env"]).run().unwrap();
        commit("add");
        git.cmd(repo)
            .args(["rm", "-q", "--", ".env"])
            .run()
            .unwrap();
        commit("remove");
        let head = git.head(repo).unwrap().unwrap();
        let remote = ReceivePack(repo.join("remote.git"));
        let api = Api {
            transport: &remote,
            base: "https://github.com/example/repo.git".into(),
            auth: Auth::Basic {
                username: "fixture".into(),
            },
            secret: &Secret::new("git-push-fixture-token-8806").unwrap(),
            budgets: &Budgets::new(),
            budget_key: "fixture".into(),
        };
        let branch = "refs/heads/tamma/example";
        let err = publish(&api, &git, repo, branch, &head, "main").unwrap_err();
        assert_eq!(err.stable_code(), Some("REPO.BLOCKED_SECRET"));
        let data = err.data.clone().unwrap();
        assert_eq!(data["step_id"], "push");
        assert_eq!(data["outcome"], "blocked-secret");
        assert_eq!(data["counts"]["secret"], 1);
        assert!(!format!("{err} {data}").contains(".env"));
        assert!(
            git.resolve_commit(&remote.0, branch).is_err(),
            "nothing was sent"
        );
    }
}
