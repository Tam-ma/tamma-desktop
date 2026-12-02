use super::command::{classify_with, read_only_sql};
use super::store::{kube_from, ssh_hosts_from};
use super::*;
use crate::decision::{ActionRef, DecisionModule, DecisionOutcome, DIAL_MAX};
use std::path::Path;

use EnvAction as A;
use Environment as E;

fn none() -> FloorContext {
    FloorContext::default()
}

#[test]
fn floor_table_across_all_actions_and_environments() {
    // Unconditional cells (no profile flags, outside the deploy flow).
    #[rustfmt::skip]
    let expected: [(EnvAction, [Floor; 5]); 7] = [
        (A::ObserveRead,  [Auto, Auto, Auto, Auto,  Human]),
        (A::Shell,        [Auto, Auto, Ask,  Human, Never]),
        (A::DebugAttach,  [Auto, Auto, Ask,  Human, Never]),
        (A::DbRead,       [Auto, Auto, Auto, Auto,  Human]),
        (A::DbWrite,      [Auto, Auto, Auto, Ask,   Never]),
        (A::UserDataRead, [Auto, Auto, Auto, Human, Never]),
        (A::ConfigChange, [Auto, Ask,  Ask,  Human, Human]),
    ];
    for (action, row) in expected {
        for (env, want) in Environment::ALL.into_iter().zip(row) {
            assert_eq!(floor(action, env, none()), want, "{action:?} in {env:?}");
        }
    }
    // Conditional prod cells.
    let ro = FloorContext {
        read_only_role: true,
        ..none()
    };
    let red = FloorContext {
        redacting: true,
        ..none()
    };
    let deploy = FloorContext {
        in_deploy_flow: true,
        ..none()
    };
    assert_eq!(floor(A::ObserveRead, E::Prod, red), Auto);
    assert_eq!(floor(A::ObserveRead, E::Prod, ro), Human);
    assert_eq!(floor(A::Shell, E::Prod, ro), Human);
    assert_eq!(floor(A::Shell, E::Prod, red), Never);
    assert_eq!(floor(A::DbRead, E::Prod, ro), Auto);
    assert_eq!(floor(A::DbWrite, E::Prod, deploy), Human);
    assert_eq!(floor(A::DbWrite, E::Prod, ro), Never);
    // Flags never matter outside prod's conditional cells.
    for action in EnvAction::ALL {
        for env in [E::Local, E::Dev, E::Qa, E::Staging] {
            for ctx in [ro, red, deploy] {
                assert_eq!(floor(action, env, ctx), floor(action, env, none()));
            }
        }
    }
}

#[test]
fn prod_user_data_is_denied_even_with_every_flag() {
    let all = FloorContext {
        read_only_role: true,
        redacting: true,
        in_deploy_flow: true,
    };
    assert_eq!(floor(A::UserDataRead, E::Prod, all), Never);
    let entry = Never.entry(A::UserDataRead).unwrap();
    let d = DecisionModule::with_rules(DIAL_MAX).preview(&crate::decision::DecisionRequest {
        action: ActionRef::multiple(vec![
            crate::decision::ActionEntry::known("tool:shell_execute", "Run", 0),
            entry,
        ]),
        ..test_request()
    });
    assert_eq!(d.outcome, DecisionOutcome::Refuse);
}

fn test_request() -> crate::decision::DecisionRequest {
    use crate::decision::*;
    DecisionRequest {
        project_id: String::new(),
        run_id: String::new(),
        kind: DecisionKind::ToolApproval,
        action: ActionRef::single("tool:shell_execute", "Run", 0),
        concrete: LocalContext::default(),
        abstract_view: AbstractContext::new("tool:shell_execute", ActionCategory::Other, 0),
        choices: ChoiceSet::tool_approval(),
    }
}

#[test]
fn unlabeled_targets_are_prod() {
    let labels = EnvLabels {
        targets: vec![EnvLabel {
            kind: TargetKind::Ssh,
            name: "dev-box".into(),
            environment: E::Dev,
            read_only_role: false,
            redacting: false,
        }],
    };
    assert_eq!(labels.resolve(TargetKind::Ssh, Some("other")).0, E::Prod);
    assert_eq!(labels.resolve(TargetKind::Ssh, None).0, E::Prod);
    // Same name, different kind: still unlabeled.
    assert_eq!(labels.resolve(TargetKind::Kube, Some("dev-box")).0, E::Prod);
    assert_eq!(labels.resolve(TargetKind::Ssh, Some("DEV-BOX")).0, E::Dev);
    assert_eq!(
        EnvLabels::default().resolve(TargetKind::Db, Some("x")).0,
        E::Prod
    );
}

#[test]
fn the_floor_never_lowers_a_level() {
    for action in EnvAction::ALL {
        for env in Environment::ALL {
            for bits in 0..8u8 {
                let ctx = FloorContext {
                    read_only_role: bits & 1 != 0,
                    redacting: bits & 2 != 0,
                    in_deploy_flow: bits & 4 != 0,
                };
                let f = floor(action, env, ctx);
                for level in 0..=ALWAYS_HUMAN {
                    let raised = f.raise(Some(level)).unwrap();
                    assert!(raised >= level, "{action:?} {env:?} {level}");
                    if f != Auto {
                        assert!(raised >= ASK_LEVEL);
                    }
                }
                assert_eq!(f.raise(None), None, "unknown stays unknown");
                // Merging with any other floor (part B's custom rules) never lowers it.
                for other in [Auto, Ask, Human, Never] {
                    assert!(f.max(other) >= f && f.max(other) >= other);
                }
                // The decision engine agrees: adding the floor entry never loosens an outcome.
                for level in [0u8, 50, 75, 85, 100, ALWAYS_HUMAN] {
                    for dial in [0u8, 50, 75, 85, 100] {
                        let base = ActionRef::single("tool:shell_execute", "Run", level);
                        let mut with = base.clone();
                        with.additional.extend(f.entry(action));
                        let m = DecisionModule::with_rules(dial);
                        let a = m.preview(&crate::decision::DecisionRequest {
                            action: base,
                            ..test_request()
                        });
                        let b = m.preview(&crate::decision::DecisionRequest {
                            action: with,
                            ..test_request()
                        });
                        assert!(b.level >= a.level);
                        assert!(!(b.is_proceed() && !a.is_proceed()));
                    }
                }
            }
        }
    }
}

#[test]
fn assignments_match_the_cloud_shape() {
    let rows = floor_assignments();
    let user_prod = rows
        .iter()
        .find(|r| r.action_key == "effect:env.userdata.read" && r.environment == E::Prod)
        .unwrap();
    assert_eq!(user_prod.enabled, Some(false));
    assert_eq!(user_prod.min_autonomy, None);
    let qa_shell = rows
        .iter()
        .find(|r| r.action_key == "effect:env.shell" && r.environment == E::Qa)
        .unwrap();
    assert_eq!(qa_shell.min_autonomy, Some(85));
    let json = serde_json::to_value(qa_shell).unwrap();
    assert_eq!(json["environment"], "qa");
    for a in EnvAction::ALL {
        assert_eq!(EnvAction::from_action_key(a.action_key()), Some(a));
    }
}

fn hits(cmd: &str) -> Vec<(EnvAction, TargetKind, Option<String>)> {
    classify_with(cmd, Some(Path::new("/home/dev/app")), &|| {
        Some("kind-dev".to_owned())
    })
    .into_iter()
    .map(|h| (h.action, h.target.kind, h.target.name))
    .collect()
}

fn one(
    action: EnvAction,
    kind: TargetKind,
    name: Option<&str>,
) -> Vec<(EnvAction, TargetKind, Option<String>)> {
    vec![(action, kind, name.map(str::to_owned))]
}

#[test]
fn ssh_is_a_server_shell_on_the_named_host() {
    use TargetKind::Ssh;
    assert_eq!(hits("ssh web-1"), one(A::Shell, Ssh, Some("web-1")));
    assert_eq!(
        hits("ssh deploy@web-1 uptime"),
        one(A::Shell, Ssh, Some("web-1"))
    );
    assert_eq!(
        hits("ssh -p 2222 -i key.pem web-1"),
        one(A::Shell, Ssh, Some("web-1"))
    );
    assert_eq!(
        hits("ssh -p2222 -tt WEB-1"),
        one(A::Shell, Ssh, Some("web-1"))
    );
    assert_eq!(
        hits("ssh ssh://me@web-1:22"),
        one(A::Shell, Ssh, Some("web-1"))
    );
    assert_eq!(
        hits("cd /tmp && sudo -u ops ssh web-1 'ls'"),
        one(A::Shell, Ssh, Some("web-1"))
    );
    assert_eq!(
        hits("bash -c 'ssh web-2 ls'"),
        one(A::Shell, Ssh, Some("web-2"))
    );
    assert_eq!(hits("ssh -V"), vec![]);
    // Unparseable command naming ssh: unknown target (so prod).
    assert_eq!(hits("ssh 'web-1"), one(A::Shell, Ssh, None));
    assert_eq!(hits("ls -la && git status"), vec![]);
}

#[test]
fn kubectl_exec_logs_and_context() {
    use TargetKind::Kube;
    assert_eq!(
        hits("kubectl --context prod-eu exec -it api-0 -- sh"),
        one(A::Shell, Kube, Some("prod-eu"))
    );
    assert_eq!(
        hits("kubectl exec --context=staging api-0 -- ls"),
        one(A::Shell, Kube, Some("staging"))
    );
    assert_eq!(
        hits("kubectl -n web logs api-0 --tail 10"),
        one(A::ObserveRead, Kube, Some("kind-dev"))
    );
    assert_eq!(
        hits("kubectl exec api-0 -- ls"),
        one(A::Shell, Kube, Some("kind-dev"))
    );
    // Another kube config: the context can't be told, so prod.
    assert_eq!(
        hits("kubectl --kubeconfig other.yaml exec api-0 -- ls"),
        one(A::Shell, Kube, None)
    );
    assert_eq!(
        hits("KUBECONFIG=x kubectl logs api-0"),
        one(A::ObserveRead, Kube, None)
    );
    assert_eq!(hits("kubectl get pods"), vec![]);
    // No current context at all: prod.
    let h = classify_with("kubectl exec api-0 -- ls", None, &|| None);
    assert_eq!(h[0].target.name, None);
}

#[test]
fn psql_reads_only_when_clearly_reading() {
    use TargetKind::Db;
    assert_eq!(
        hits("psql -h db.prod.internal -c 'select count(*) from users'"),
        one(A::DbRead, Db, Some("db.prod.internal"))
    );
    assert_eq!(
        hits("psql postgres://app@db.qa:5432/app -c 'SELECT 1;'"),
        one(A::DbRead, Db, Some("db.qa"))
    );
    assert_eq!(
        hits("psql 'host=db.dev dbname=app' -c 'delete from users'"),
        one(A::DbWrite, Db, Some("db.dev"))
    );
    assert_eq!(hits("psql -h db.dev"), one(A::DbWrite, Db, Some("db.dev")));
    assert_eq!(
        hits("psql -f migrate.sql"),
        one(A::DbWrite, Db, Some("localhost"))
    );
    assert_eq!(
        hits("psql --host=db.dev -l"),
        one(A::DbRead, Db, Some("db.dev"))
    );
    assert_eq!(
        hits("psql -h db -c 'select 1; drop table x'"),
        one(A::DbWrite, Db, Some("db"))
    );
    assert_eq!(
        hits("mysql -hdb.qa -e 'show tables'"),
        one(A::DbRead, Db, Some("db.qa"))
    );
    assert_eq!(
        hits("redis-cli -h cache get k"),
        one(A::DbRead, Db, Some("cache"))
    );
    assert_eq!(
        hits("redis-cli -h cache flushall"),
        one(A::DbWrite, Db, Some("cache"))
    );
    assert_eq!(
        hits("mongosh mongodb://m.prod/app --eval 'db.users.find()'"),
        one(A::DbRead, Db, Some("m.prod"))
    );
    assert_eq!(hits("sqlite3 app.db 'select 1'"), vec![]);
    assert_eq!(
        hits("sqlite3 /srv/data/app.db 'select 1'"),
        one(A::DbRead, Db, Some("/srv/data/app.db"))
    );
    assert_eq!(
        hits("sqlite3 /srv/data/app.db"),
        one(A::DbWrite, Db, Some("/srv/data/app.db"))
    );
    assert_eq!(hits("sqlite3 /home/dev/app/local.db"), vec![]);
}

#[test]
fn read_only_sql_is_strict() {
    assert!(read_only_sql("select * from t"));
    assert!(read_only_sql("\\dt"));
    assert!(!read_only_sql("select * into x from t"));
    assert!(!read_only_sql("explain analyze delete from t"));
    assert!(!read_only_sql(
        "with d as (delete from t returning *) select 1"
    ));
    assert!(!read_only_sql(""));
}

#[test]
fn command_floor_takes_the_highest_hit() {
    let labels = EnvLabels {
        targets: vec![EnvLabel {
            kind: TargetKind::Ssh,
            name: "dev-box".into(),
            environment: E::Dev,
            read_only_role: false,
            redacting: false,
        }],
    };
    assert_eq!(
        command_floor("ssh dev-box ls", None, &labels),
        Some((A::Shell, Auto))
    );
    assert_eq!(
        command_floor("ssh prod-box ls", None, &labels),
        Some((A::Shell, Never))
    );
    assert_eq!(
        command_floor("ssh dev-box ls; ssh other ls", None, &labels),
        Some((A::Shell, Never))
    );
    assert_eq!(command_floor("cargo test", None, &labels), None);
}

#[test]
fn connector_floor_covers_only_environment_actions() {
    let labels = EnvLabels::default();
    assert_eq!(
        connector_floor("effect:forge.pr.create", "acct", &labels),
        Auto
    );
    assert_eq!(
        connector_floor("effect:env.config.change", "acct", &labels),
        Human
    );
}

#[test]
fn discovery_keeps_only_names() {
    let ssh = "Host web-1 web-2\n  HostName 10.0.0.1\n  IdentityFile ~/.ssh/secret\nHost *\n  User x\nhost=bastion\n";
    assert_eq!(ssh_hosts_from(ssh), vec!["web-1", "web-2", "bastion"]);
    let kube = "apiVersion: v1\nclusters:\n- cluster:\n    server: https://x\n  name: c1\ncontexts:\n- context:\n    cluster: c1\n    user: u1\n  name: prod-eu\n- name: \"kind-dev\"\n  context:\n    cluster: c2\ncurrent-context: kind-dev\nusers:\n- name: u1\n  user:\n    token: SECRET\n";
    let (ctx, cur) = kube_from(kube);
    assert_eq!(ctx, vec!["prod-eu", "kind-dev"]);
    assert_eq!(cur.as_deref(), Some("kind-dev"));
}

#[test]
fn labels_round_trip_and_bad_files_mean_prod() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(LABELS_FILE);
    assert_eq!(load_labels(&path), EnvLabels::default());
    let saved = save_labels(
        &path,
        &EnvLabels {
            targets: vec![
                EnvLabel {
                    kind: TargetKind::Kube,
                    name: " kind-dev ".into(),
                    environment: E::Local,
                    read_only_role: false,
                    redacting: true,
                },
                EnvLabel {
                    kind: TargetKind::Kube,
                    name: "KIND-DEV".into(),
                    environment: E::Dev,
                    read_only_role: false,
                    redacting: false,
                },
            ],
        },
    )
    .unwrap();
    assert_eq!(saved.targets.len(), 1);
    assert_eq!(load_labels(&path), saved);
    assert!(save_labels(
        &path,
        &EnvLabels {
            targets: vec![EnvLabel {
                kind: TargetKind::Db,
                name: "bad\nname".into(),
                environment: E::Dev,
                read_only_role: false,
                redacting: false,
            }]
        }
    )
    .is_err());
    std::fs::write(&path, b"{not json").unwrap();
    assert_eq!(load_labels(&path), EnvLabels::default());
}
