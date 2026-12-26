//! Tests never reach this computer's keychain: a daemon a test starts gives its secret
//! providers an in-memory keychain (`tamma_core::os_keychain::is_test_harness`), and the OS
//! store itself panics in a test binary (`tamma_core::os_keychain::forbid_in_tests`).
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

#[test]
fn the_os_keychain_is_replaced_in_tests() {
    assert!(tamma_core::os_keychain::is_test_harness());
    let dir = tempfile::tempdir().unwrap();
    let config = tammad::DaemonConfig::new(tamma_core::StateRoot::open(dir.path()).unwrap());
    let value = tamma_secrets::SecretValue::new("in-memory-only-value-01").unwrap();
    let r = config.secrets.store("check", &value).unwrap();
    assert_eq!(
        config.secrets.resolve(&r).unwrap().expose(),
        "in-memory-only-value-01"
    );
    assert!(config.secrets.delete_owned(&r).unwrap());
}

#[cfg(debug_assertions)]
mod spawned_daemon {
    use std::io::{Read as _, Write as _};
    use std::path::Path;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use serde_json::json;
    use tamma_core::{StateRoot, UserSessionAuth};
    use tammad::Client;

    const SESSION: &str = "nokeychaintestsessioncapability0123456789abcdef";

    struct SpawnedDaemon {
        child: Child,
        stderr: Option<JoinHandle<String>>,
    }

    impl SpawnedDaemon {
        async fn start(home: &Path, strip_runner_env: bool) -> (Self, Client) {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_tammad"));
            cmd.args(["run", "--user-session-stdin", "--home"])
                .arg(home)
                .env_remove("TAMMA_HOME")
                .env_remove(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV)
                .env("TAMMA_CONNECTORS_OFFLINE", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            if strip_runner_env {
                cmd.env_remove("NEXTEST").env_remove("CARGO_TARGET_TMPDIR");
                for (key, _) in std::env::vars_os() {
                    if key
                        .to_str()
                        .is_some_and(|k| k.starts_with("CARGO_BIN_EXE_"))
                    {
                        cmd.env_remove(&key);
                    }
                }
            } else if !tamma_core::os_keychain::has_test_runner_env(std::env::vars_os()) {
                // Direct test-binary runs (without cargo/nextest) have no inherited runner
                // variables; supply one so this case tests the runner-env path everywhere.
                cmd.env("CARGO_TARGET_TMPDIR", home);
            }
            let mut child = cmd.spawn().expect("spawn tammad");
            child
                .stdin
                .take()
                .expect("stdin pipe")
                .write_all(SESSION.as_bytes())
                .expect("write session secret");
            let mut stderr_pipe = child.stderr.take().expect("stderr pipe");
            let stderr = std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr_pipe.read_to_string(&mut text);
                text
            });
            let mut daemon = Self {
                child,
                stderr: Some(stderr),
            };

            let root = StateRoot::open(home).expect("state root");
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(status) = daemon.child.try_wait().expect("try_wait") {
                    let err = daemon
                        .stderr
                        .take()
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    panic!("tammad exited early with {status}: {err}");
                }
                if let Some(info) = tammad::lock::read_pid_info(&root) {
                    let auth = UserSessionAuth::Capability {
                        secret: SESSION.into(),
                    };
                    if let Ok(Ok(client)) = tokio::time::timeout(
                        Duration::from_secs(2),
                        Client::connect_with_user_session(&info.endpoint, "tamma-desktop", auth),
                    )
                    .await
                    {
                        return (daemon, client);
                    }
                }
                assert!(Instant::now() < deadline, "tammad never answered");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }

        async fn stop(mut self, mut client: Client) -> (ExitStatus, String) {
            client
                .call("daemon.shutdown", json!({}))
                .await
                .expect("daemon.shutdown");
            drop(client);
            let deadline = Instant::now() + Duration::from_secs(15);
            let status = loop {
                if let Some(status) = self.child.try_wait().expect("try_wait") {
                    break status;
                }
                assert!(Instant::now() < deadline, "tammad did not stop in time");
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            let stderr = self
                .stderr
                .take()
                .and_then(|h| h.join().ok())
                .unwrap_or_default();
            (status, stderr)
        }
    }

    impl Drop for SpawnedDaemon {
        fn drop(&mut self) {
            if self.child.try_wait().ok().flatten().is_none() {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    async fn assert_in_memory_only(strip_runner_env: bool) {
        let dir = tempfile::Builder::new().prefix("nk").tempdir().unwrap();
        let home = dir.path();

        let (daemon, mut client) = SpawnedDaemon::start(home, strip_runner_env).await;
        let set = client
            .call(
                "decision.key.set",
                json!({"key": "ts_memory_only_check_0001"}),
            )
            .await
            .expect("decision.key.set");
        assert_eq!(set, json!({"present": true, "last4": "0001"}));
        let check = client
            .call("decision.key.check", json!({}))
            .await
            .expect("decision.key.check");
        assert_eq!(check, json!({"present": true, "last4": "0001"}));
        assert!(
            !home.join("secrets").join("decision-key.json").exists(),
            "spawned test daemon wrote a keychain reference file instead of using MemoryVault"
        );
        let (status, stderr) = daemon.stop(client).await;
        assert!(status.success(), "tammad exited with {status}: {stderr}");
        assert!(!stderr.contains("real OS keychain"), "{stderr}");

        // Restarting on the same state root sees no persisted key: nothing reached the OS keychain.
        let (daemon, mut client) = SpawnedDaemon::start(home, strip_runner_env).await;
        let after_restart = client
            .call("decision.key.check", json!({}))
            .await
            .expect("decision.key.check after restart");
        assert_eq!(
            after_restart,
            json!({"present": false, "last4": null}),
            "key survived restart (written outside memory)"
        );
        let (status, stderr) = daemon.stop(client).await;
        assert!(status.success(), "tammad exited with {status}: {stderr}");
        assert!(!stderr.contains("real OS keychain"), "{stderr}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_spawned_daemon_without_the_switch_writes_nothing_to_the_keychain() {
        assert_in_memory_only(false).await;
        #[cfg(target_os = "macos")]
        assert_in_memory_only(true).await;
    }
}
