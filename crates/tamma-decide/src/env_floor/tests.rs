use super::command::{classify_with, simple_argv, strict_read_mongo, strict_read_sql};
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

const PROJECT: &str = "/home/dev/app";

fn ambient() -> Ambient {
    Ambient {
        current_context: Some("kind-dev".to_owned()),
        kube_env: false,
        db_env: false,
    }
}

fn place() -> Place<'static> {
    Place {
        project: Some(Path::new(PROJECT)),
        cwd: Some(Path::new(PROJECT)),
    }
}

fn hits_in(cmd: &str, amb: &Ambient) -> Vec<(EnvAction, TargetKind, Option<String>)> {
    classify_with(cmd, place(), amb)
        .into_iter()
        .map(|h| (h.action, h.target.kind, h.target.name))
        .collect()
}

fn hits(cmd: &str) -> Vec<(EnvAction, TargetKind, Option<String>)> {
    hits_in(cmd, &ambient())
}

fn one(
    action: EnvAction,
    kind: TargetKind,
    name: Option<&str>,
) -> Vec<(EnvAction, TargetKind, Option<String>)> {
    vec![(action, kind, name.map(str::to_owned))]
}

/// Labels that would let every bypass below reach a non-prod environment if it leaked.
fn dev_labels() -> EnvLabels {
    let l = |kind, name: &str| EnvLabel {
        kind,
        name: name.into(),
        environment: E::Local,
        read_only_role: false,
        redacting: false,
    };
    EnvLabels {
        targets: vec![
            l(TargetKind::Ssh, "dev-box"),
            l(TargetKind::Kube, "kind-dev"),
            l(TargetKind::Db, "localhost"),
            l(TargetKind::Db, "db.dev"),
            l(TargetKind::Db, "cache.dev"),
        ],
    }
}

fn floor_of(cmd: &str) -> Option<(EnvAction, Floor)> {
    command_floor(cmd, place(), &ambient(), &dev_labels())
}

#[test]
fn exact_forms_reach_the_named_target() {
    use TargetKind::{Db, Kube, Ssh};
    assert_eq!(hits("ssh dev-box"), one(A::Shell, Ssh, Some("dev-box")));
    assert_eq!(
        hits("ssh -p 2222 -l ops deploy@Dev-Box uptime"),
        one(A::Shell, Ssh, Some("dev-box"))
    );
    assert_eq!(
        hits("kubectl --context prod-eu exec -it api-0 -- sh"),
        one(A::Shell, Kube, Some("prod-eu"))
    );
    assert_eq!(
        hits("kubectl --context=staging logs api-0 --tail 10"),
        one(A::ObserveRead, Kube, Some("staging"))
    );
    assert_eq!(
        hits("kubectl exec api-0 -- ls"),
        one(A::Shell, Kube, Some("kind-dev"))
    );
    assert_eq!(
        hits("kubectl debug api-0"),
        one(A::DebugAttach, Kube, Some("kind-dev"))
    );
    assert_eq!(
        hits("psql -h db.prod.internal -c 'select count(*) from users'"),
        one(A::DbRead, Db, Some("db.prod.internal"))
    );
    assert_eq!(
        hits("psql postgres://app@db.qa:5432/app -c 'SELECT 1;'"),
        one(A::DbRead, Db, Some("db.qa"))
    );
    assert_eq!(
        hits("psql -h db.dev -f migrate.sql"),
        one(A::DbWrite, Db, None)
    );
    assert_eq!(hits("psql -h db.dev"), one(A::DbWrite, Db, Some("db.dev")));
    assert_eq!(
        hits("mysql -h db.qa -e 'show tables'"),
        one(A::DbRead, Db, Some("db.qa"))
    );
    assert_eq!(
        hits("redis-cli -h cache.dev get k"),
        one(A::DbRead, Db, Some("cache.dev"))
    );
    assert_eq!(
        hits("redis-cli -h cache.dev flushall"),
        one(A::DbWrite, Db, Some("cache.dev"))
    );
    assert_eq!(
        hits("mongosh mongodb://m.prod/app --eval 'db.users.find({a: 1})'"),
        one(A::DbRead, Db, Some("m.prod"))
    );
    // The target is named by its full path, in the OS's own spelling.
    let db = if cfg!(windows) {
        r"\srv\data\app.db"
    } else {
        "/srv/data/app.db"
    };
    assert_eq!(
        hits("sqlite3 /srv/data/app.db 'select 1'"),
        one(A::DbRead, Db, Some(db))
    );
    assert_eq!(hits("ls -la && git status"), vec![]);
}

#[test]
fn a_project_sqlite_file_is_local() {
    let root = tempfile::tempdir().unwrap();
    let project = tamma_core::paths::canonicalize(root.path()).unwrap();
    let p = Place {
        project: Some(&project),
        cwd: Some(&project),
    };
    let f = |cmd: &str| command_floor(cmd, p, &ambient(), &EnvLabels::default());
    assert_eq!(
        f("sqlite3 app.db 'delete from t'"),
        Some((A::DbWrite, Auto))
    );
    assert_eq!(f("sqlite3 -readonly data/app.db"), Some((A::DbWrite, Auto)));
    // Leaving the project by `..` or an absolute path is prod; a `cd` is not identified.
    assert_eq!(
        f("sqlite3 ../prod.db 'delete from t'"),
        Some((A::DbWrite, Never))
    );
    assert_eq!(f("sqlite3 /srv/data/prod.db"), Some((A::DbWrite, Never)));
    assert_eq!(
        f("cd /srv/data && sqlite3 prod.db 'DROP TABLE users'"),
        Some((A::DbWrite, Human))
    );
    // `ATTACH`, `.open` and other dot commands reach other files: not identified.
    for cmd in [
        "sqlite3 app.db \"ATTACH '/srv/data/prod.db' AS p\"",
        "sqlite3 app.db 'attach database \"/srv/prod.db\" as p; select 1'",
        "sqlite3 app.db '.open /srv/data/prod.db'",
        "sqlite3 app.db .shell",
    ] {
        assert_eq!(f(cmd), Some((A::DbWrite, Human)), "{cmd}");
    }
    assert_eq!(f("sqlite3 ./app.db 'select 1'"), Some((A::DbRead, Auto)));
    // A symlink inside the project pointing out of it is followed.
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("prod.db"), b"").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path().join("prod.db"), project.join("link.db")).unwrap();
    #[cfg(unix)]
    assert_eq!(
        f("sqlite3 link.db 'delete from t'"),
        Some((A::DbWrite, Never))
    );
}

#[test]
fn unlabeled_and_unknown_targets_are_prod() {
    assert_eq!(
        command_floor("ssh web-9 ls", place(), &ambient(), &dev_labels()),
        Some((A::Shell, Never))
    );
    assert_eq!(floor_of("ssh dev-box ls"), Some((A::Shell, Auto)));
    assert_eq!(floor_of("ssh dev-box -- ls -la"), Some((A::Shell, Auto)));
    // No current context (KUBECONFIG unset but nothing readable): prod.
    let no_ctx = Ambient {
        current_context: None,
        ..ambient()
    };
    assert_eq!(
        hits_in("kubectl exec api-0 -- ls", &no_ctx),
        one(A::Shell, TargetKind::Kube, None)
    );
    // A missing database host is not identified (never `localhost`): always a person.
    assert_eq!(
        floor_of("psql -c 'DROP TABLE users'"),
        Some((A::DbWrite, Human))
    );
    assert_eq!(floor_of("redis-cli flushall"), Some((A::DbWrite, Human)));
}

/// Every bypass from the review of #173 lands at `Human` (not identified) or `Never`
/// (identified prod): never below a person.
#[test]
fn review_bypasses_land_at_prod() {
    let never = |cmd: &str| {
        let f = floor_of(cmd).map(|(_, f)| f);
        assert!(matches!(f, Some(Human | Never)), "{cmd}: {f:?}");
    };
    // H2: kubectl overrides next to a dev context.
    never("kubectl --context kind-dev --server https://prod.k8s.internal exec api-0 -- sh");
    never("KUBECONFIG=/tmp/fake.yaml kubectl --context kind-dev exec api-0 -- sh");
    never("kubectl --context kind-dev exec --kubeconfig /tmp/x api-0 -- sh");
    never("kubectl --context kind-dev exec -s https://prod api-0 -- sh");
    never("kubectl --cache-dir . exec api-0 -- sh");
    never("kubectl --as-uid 0 exec api-0 -- sh");
    let kube_env = Ambient {
        kube_env: true,
        ..ambient()
    };
    assert_eq!(
        command_floor(
            "kubectl --context kind-dev exec api-0 -- sh",
            place(),
            &kube_env,
            &dev_labels()
        ),
        Some((A::Shell, Human))
    );
    // H3: database host overrides, env, config files, sockets and bundled flags.
    never("PGHOST=prod.db.internal psql -c 'DROP TABLE users'");
    never("PGDATABASE=postgres://prod.db.internal/app psql -h localhost -c 'select 1'");
    never("PGSERVICE=prod psql -h db.dev -c 'DROP TABLE users'");
    never("psql 'hostaddr=10.0.0.5 dbname=prod' -c 'DROP TABLE users'");
    never("psql 'postgres://db.dev/app?hostaddr=10.0.0.5' -c 'DROP TABLE users'");
    never("MYSQL_HOST=prod.db.internal mysql -e 'DROP TABLE users'");
    never("mysql --defaults-file=/tmp/prod.cnf -e 'DROP TABLE users'");
    never("mysql --login-path=prod -e 'DROP TABLE users'");
    never("mongosh prod.db.internal:27017/app --eval 'db.users.drop()'");
    never("redis-cli -s /var/run/redis-prod.sock flushall");
    never("psql -th prod.db.internal -c 'DROP TABLE users'");
    never("mysql -Nh prod.db.internal -e 'DROP TABLE users'");
    never("redis-cli -ch prod.cache flushall");
    let db_env = Ambient {
        db_env: true,
        ..ambient()
    };
    assert_eq!(
        command_floor(
            "psql -h db.dev -c 'DROP TABLE users'",
            place(),
            &db_env,
            &dev_labels()
        ),
        Some((A::DbWrite, Human))
    );
    // H4: substitutions, compound syntax, wrappers, `-c` strings, xargs and splicing.
    for cmd in [
        "echo \"$(ssh prod id)\"",
        "echo \"`ssh prod id`\"",
        "{ ssh dev-box; }",
        "! ssh dev-box",
        "if true; then ssh dev-box; fi",
        "for h in prod; do ssh $h; done",
        "</dev/null ssh dev-box",
        "bash -ec 'ssh dev-box'",
        "bash -xc 'ssh dev-box'",
        "sh -ce 'ssh dev-box'",
        "bash -c -- 'ssh dev-box'",
        "env -S \"ssh dev-box\"",
        "sudo -h host ssh dev-box",
        "sudo -p prompt ssh dev-box",
        "exec -a fake ssh dev-box",
        "timeout -s KILL 10 ssh dev-box",
        "timeout -k 5 10 ssh dev-box",
        "echo prod | xargs ssh",
        "env X=1 ssh 'prod",
        "s''sh prod",
        "s\\sh prod",
        "/usr/bin/ssh dev-box",
        "SSH dev-box",
        "ssh -o HostName=prod.internal dev-box",
        "ssh -F /tmp/custom.cfg dev-box",
        "ssh -J bastion dev-box",
        "ssh dev-box; ssh prod",
        "ssh dev-box kubectl exec api-0",
    ] {
        never(cmd);
    }
    // H5: writes disguised as reads.
    never("psql -h db.dev -c '\\lo_unlink 12345'");
    never("psql -h db.dev -c 'SELECT 1' -tf migrate.sql");
    never("mysql -h db.dev --init-command='DROP TABLE users' -e 'SELECT 1'");
    never("mongosh --host db.dev --eval 'db.users.find()' evil.js");
    never("sqlite3 -readonly -cmd '.read evil.sql' /srv/data/prod.db");
}

#[test]
fn prod_reads_need_a_strict_read_form() {
    let prod = EnvLabels {
        targets: vec![EnvLabel {
            kind: TargetKind::Db,
            name: "db.prod".into(),
            environment: E::Prod,
            read_only_role: true,
            redacting: false,
        }],
    };
    let f = |cmd: &str| command_floor(cmd, place(), &ambient(), &prod).map(|(_, f)| f);
    assert_eq!(
        f("psql -h db.prod -c 'select id from users where id = 1'"),
        Some(Auto)
    );
    for cmd in [
        "psql -h db.prod -c 'select pg_terminate_backend(1)'",
        "psql -h db.prod -c 'select 1; drop table users'",
        "psql -h db.prod -c 'select * into x from t'",
        "psql -h db.prod -c 'select * from t for update'",
        "psql -h db.prod -c 'with d as (delete from t returning *) select 1'",
        "psql -h db.prod -c 'explain analyze delete from t'",
        "psql -h db.prod",
        "mongosh --host db.prod --eval 'db.users.find(); load(\"evil.js\")'",
        "mongosh --host db.prod --eval 'db.users[\"dr\"+\"op\"]()'",
    ] {
        assert_eq!(f(cmd), Some(Never), "{cmd}");
    }
}

#[test]
fn mentions_that_are_not_identified_need_a_person_not_a_refusal() {
    for cmd in [
        "grep kubectl README",
        // `$` is never a simple command, so a Mongo operator is not identified either.
        "mongosh --host db.prod --eval 'db.users.find({$where: \"1\"})'",
        "git clone ssh://github.com/x/y",
        "echo \"run psql later\"",
        "psql -h db.prod -l",
        "cd /srv/data && sqlite3 prod.db 'DROP TABLE users'",
        // Options after the destination still steer ssh, even to a host labeled local.
        "ssh dev-box -o HostName=prod id",
        "ssh dev-box -F /tmp/cfg id",
        "ssh dev-box -J prod id",
        "ssh -l root dev-box -oProxyCommand=x",
        // A tool named twice is not one simple use of it.
        "ssh dev-box ssh prod uptime",
        "ssh dev-box s'sh' prod uptime",
    ] {
        assert_eq!(floor_of(cmd).map(|(_, f)| f), Some(Human), "{cmd}");
    }
    // Positively identified prod shells and database writes stay refused.
    for cmd in [
        "ssh web-9 uptime",
        "kubectl --context prod-eu exec api-0 -- sh",
        "psql -h db.prod -c 'delete from users'",
        "mysql -h db.prod -e 'drop table users'",
        "sqlite3 /srv/data/prod.db 'delete from t'",
    ] {
        assert_eq!(floor_of(cmd).map(|(_, f)| f), Some(Never), "{cmd}");
    }
}

#[test]
fn strict_reads() {
    assert!(strict_read_sql("select * from t where a = 'x'"));
    assert!(strict_read_sql("SELECT count(*) FROM t;"));
    assert!(strict_read_sql("show tables"));
    assert!(!strict_read_sql("\\dt"));
    assert!(!strict_read_sql("select now()"));
    assert!(!strict_read_sql("select 1 -- x"));
    assert!(!strict_read_sql(""));
    assert!(strict_read_mongo("db.users.find({a: 1})"));
    assert!(strict_read_mongo("db.users.countDocuments()"));
    assert!(!strict_read_mongo("db.users.find({a: {$gt: 1}})"));
    assert!(!strict_read_mongo("db.users.drop()"));
}

#[test]
fn mentions_are_found_anywhere() {
    assert!(mentions_tool("cat notes | grep kubectl"));
    assert!(mentions_tool("python -c \"import os; os.system('psql')\""));
    assert!(!mentions_tool("cargo test && git status"));
    assert!(!mentions_tool("ssh-keygen -l -f key.pub"));
    assert!(simple_argv("ssh dev-box 'ls -la'").is_some());
    assert!(simple_argv("ssh dev-box ls > out").is_none());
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
    let ssh = "Host web-1 # prod\nHost web-2\n  HostName 10.0.0.1\n  IdentityFile ~/.ssh/secret\nHost *\n  User x\nhost=bastion\n";
    assert_eq!(ssh_hosts_from(ssh), vec!["web-1", "web-2", "bastion"]);
    let kube = "apiVersion: v1\nclusters:\n- cluster:\n    server: https://x\n  name: c1\ncontexts:\n- context:\n    cluster: c1\n    user: u1\n  name: prod-eu\n- name: \"kind-dev\"\n  context:\n    cluster: c2\ncurrent-context: kind-dev\nusers:\n- name: u1\n  user:\n    token: SECRET\n";
    let (ctx, cur) = kube_from(kube);
    assert_eq!(ctx, vec!["prod-eu", "kind-dev"]);
    assert_eq!(cur.as_deref(), Some("kind-dev"));
    // Any indentation (eksctl, k3s, yq, PyYAML style).
    let indented = "contexts:\n  - context:\n      cluster: c1\n      user: u1\n    name: prod-eu\n  -   name: qa\n      context:\n        namespace: x\ncurrent-context: \"qa\"\n";
    let (ctx, cur) = kube_from(indented);
    assert_eq!(ctx, vec!["prod-eu", "qa"]);
    assert_eq!(cur.as_deref(), Some("qa"));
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

#[test]
fn long_database_options_resolve_the_same_named_read_target_as_separate_arguments() {
    for command in [
        "mysql --host=sample.test --port=3306 --execute='show tables'",
        "mysql --host sample.test --port 3306 --execute 'show tables'",
        "psql --host=sample.test --port=5432 --command='select 1'",
        "psql --host sample.test --port 5432 --command 'select 1'",
    ] {
        assert_eq!(
            hits(command),
            one(A::DbRead, TargetKind::Db, Some("sample.test")),
            "{command}"
        );
    }
}

#[test]
fn conditional_floor_cells_publish_both_outcomes_and_the_controlling_fact() {
    for (action, condition, preferred, fallback) in [
        (A::ObserveRead, Redacting, Auto, Human),
        (A::Shell, ReadOnlyRole, Human, Never),
        (A::DbRead, ReadOnlyRole, Auto, Human),
        (A::DbWrite, DeployFlow, Human, Never),
    ] {
        let cell = when(condition, preferred, fallback);
        assert_eq!(cell.when, Some((condition, preferred)));
        assert_eq!(cell.otherwise, floor(action, E::Prod, none()));
        assert_eq!(FLOOR[action.index()][E::Prod.index()], cell);
        let local = plain(floor(action, E::Local, none()));
        assert_eq!(local.when, None);
        assert_eq!(local.otherwise, Auto);
    }
}

/// `Ambient` reads the variables a database CLI or kubectl would, through `host_disk`: a test's
/// own environment covers it, and so does a reader gone offline.
#[test]
fn ambient_reads_the_environment_through_host_disk() {
    use crate::matrix::host_disk::hermetic_env;
    {
        let _env = hermetic_env(&[]);
        assert_eq!(Ambient::from_process(false), Ambient::default());
    }
    {
        let _env = hermetic_env(&[("PGHOST", "x")]);
        let ambient = Ambient::from_process(false);
        assert!(ambient.db_env);
        assert!(!ambient.kube_env);
    }
    {
        let _env = hermetic_env(&[("MYSQL_HOST", "x"), ("KUBECONFIG", "/nowhere")]);
        let ambient = Ambient::from_process(true);
        assert!(ambient.db_env);
        assert!(ambient.kube_env);
        assert_eq!(ambient.current_context, None);
    }
}

/// Offline, `Ambient` and the label store see no environment: no `PG*`, no `KUBECONFIG`, no home
/// or state root to read from. `go_offline` holds for the whole process, so it runs in a child
/// with those set in its real environment.
#[test]
#[allow(clippy::disallowed_types)]
fn offline_the_floor_reads_no_environment() {
    const NAME: &str = "env_floor::tests::offline_the_floor_reads_no_environment";
    const CHILD: &str = "TAMMA_TEST_FLOOR_OFFLINE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert!(std::env::var_os("PGHOST").is_some());
        assert!(Ambient::from_process(true).db_env);
        assert!(state_root().is_some());
        assert_eq!(discover_kube_contexts(), ["sample"]);
        crate::matrix::host_disk::go_offline();
        assert_eq!(Ambient::from_process(true), Ambient::default());
        assert_eq!(state_root(), None);
        assert_eq!(discover_kube_contexts(), Vec::<String>::new());
        assert_eq!(discover_ssh_hosts(), Vec::<String>::new());
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("kube"),
        "contexts:\n- name: sample\ncurrent-context: sample\n",
    )
    .unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--test-threads", "1"])
        .env(CHILD, "1")
        .env("PGHOST", "db.invalid")
        .env("KUBECONFIG", home.path().join("kube"))
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(tamma_core::paths::TAMMA_HOME_ENV, home.path())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && log.contains("1 passed"),
        "{log}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
