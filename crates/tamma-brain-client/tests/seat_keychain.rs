//! Issues #197 / #298: the seat sign-in and the device private key live in the OS keychain
//! (here the test binary's in-memory [`MemorySeatVault`]), never in `brain/session.dat` or
//! `brain/device.key`. Files left by earlier builds move into the keychain once and are
//! deleted; a locked keychain fails closed with `BRAIN.KEYCHAIN_UNAVAILABLE` and writes no file.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;

use tamma_brain_client::device::{DeviceIdentity, LEGACY_DEVICE_SEED_FILE, LEGACY_SESSION_FILE};
use tamma_brain_client::protocol::ExactCall;
use tamma_brain_client::seat_vault::{DEVICE_SEED_ITEM, SESSION_ITEM};
use tamma_brain_client::{
    BrainClientError, BrainConfig, BrainService, CallOutcome, ConfigureParams, ExactCallExecutor,
    MemorySeatVault, SeatVault, SetSessionParams, StepContext, KEYCHAIN_UNAVAILABLE,
};

const BRAIN: &str = "https://brain.fixture.invalid";
const SEAT: &str = "h.eyJzZWF0X3RpZXIiOiJwcm8ifQ.legacy-seat";

#[derive(Debug)]
struct Pass;

impl ExactCallExecutor for Pass {
    fn execute(&self, _ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        CallOutcome::default()
    }
}

/// Turns Tamma AI on for the folder and points it at [`BRAIN`] (kept in `brain.sqlite`). Done
/// with a throwaway keychain before anything is signed in: changing the Brain URL signs out.
fn prepare(dir: &Path) {
    let mut cfg = BrainConfig::new(dir.to_path_buf());
    cfg.vault = Arc::new(MemorySeatVault::new());
    let svc = BrainService::open(cfg, Arc::new(Pass)).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(BRAIN.into()),
        engine: None,
    })
    .unwrap();
}

/// The app on the folder, with `vault` as its keychain.
fn open(dir: &Path, vault: Arc<dyn SeatVault>) -> BrainService {
    let mut cfg = BrainConfig::new(dir.to_path_buf());
    cfg.vault = vault;
    BrainService::open(cfg, Arc::new(Pass)).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        // The run-metadata database (and its SQLite side files) holds no secret.
        .filter(|n| !n.starts_with("brain.sqlite"))
        .collect();
    names.sort();
    names
}

/// No file in the folder (SQLite included) holds `needle`, and no legacy secret file exists.
fn assert_not_on_disk(dir: &Path, needle: &[u8]) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !name.starts_with(LEGACY_SESSION_FILE) && !name.starts_with(LEGACY_DEVICE_SEED_FILE),
            "{name} must not exist"
        );
        let bytes = std::fs::read(dir.join(&name)).unwrap_or_default();
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle),
            "a secret is on disk in {name}"
        );
    }
}

/// Writes an earlier build's files: `device.json`, the raw seed in `device.key`, and a v2
/// `session.dat`. Returns the device id and the raw seed.
fn legacy_files(dir: &Path) -> (String, Vec<u8>) {
    prepare(dir);
    let scratch = MemorySeatVault::new();
    let identity = DeviceIdentity::load_or_create(dir, &scratch).unwrap();
    let raw_seed =
        tamma_brain_client::device::b64d(&scratch.get(DEVICE_SEED_ITEM).unwrap().unwrap()).unwrap();
    std::fs::write(dir.join(LEGACY_DEVICE_SEED_FILE), &raw_seed).unwrap();
    let session = serde_json::json!({"v": 2, "brain_origin": BRAIN, "seat_jwt": SEAT});
    std::fs::write(dir.join(LEGACY_SESSION_FILE), session.to_string()).unwrap();
    (identity.device_id().to_owned(), raw_seed)
}

#[test]
fn legacy_files_move_into_the_keychain_once_and_are_never_written_again() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("brain");
    let (device_id, raw_seed) = legacy_files(&dir);
    let vault = Arc::new(MemorySeatVault::new());

    let svc = open(&dir, vault.clone());
    let st = svc.status().unwrap();
    assert_eq!(st["signed_in"], true, "{st}");
    assert_eq!(st["device_id"], device_id.as_str());
    assert_eq!(st["keychain_unavailable"], false);
    assert!(vault.contains(SESSION_ITEM) && vault.contains(DEVICE_SEED_ITEM));
    assert!(!dir.join(LEGACY_SESSION_FILE).exists());
    assert!(!dir.join(LEGACY_DEVICE_SEED_FILE).exists());
    assert_not_on_disk(&dir, SEAT.as_bytes());
    assert_not_on_disk(&dir, &raw_seed);
    drop(svc);

    // A reopened app finds both in the keychain, and no file comes back.
    let again = open(&dir, vault.clone());
    let st = again.status().unwrap();
    assert_eq!(st["signed_in"], true);
    assert_eq!(st["device_id"], device_id.as_str());
    assert_eq!(again.device().unwrap().device_id(), device_id);
    assert_not_on_disk(&dir, SEAT.as_bytes());
    assert_not_on_disk(&dir, &raw_seed);
}

#[test]
fn a_locked_keychain_fails_closed_and_keeps_the_legacy_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("brain");
    let (_, raw_seed) = legacy_files(&dir);
    let before = names(&dir);
    let vault = Arc::new(MemorySeatVault::new());
    vault.set_locked(true);

    // Opening works (nothing is read yet); status shows signed out and says why.
    let svc = open(&dir, vault.clone());
    let st = svc.status().unwrap();
    assert_eq!(st["signed_in"], false);
    assert_eq!(st["keychain_unavailable"], true);
    // The public device id still shows; the private key stays where it was.
    assert!(st["device_id"].is_string());

    let e = svc.device().unwrap_err();
    assert_eq!(e, BrainClientError::KeychainUnavailable);
    assert_eq!(e.stable_code(), KEYCHAIN_UNAVAILABLE);
    let e = svc.clear_session().unwrap_err();
    assert_eq!(e.stable_code(), KEYCHAIN_UNAVAILABLE);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let e = rt
        .block_on(svc.set_session(SetSessionParams {
            seat_jwt: "h.e30.new-seat".into(),
            seat_tier: None,
            auto_register_device: None,
        }))
        .unwrap_err();
    assert_eq!(e.stable_code(), KEYCHAIN_UNAVAILABLE);
    assert!(e.to_string().contains("keychain"));
    assert!(!e.to_string().contains("new-seat"));

    // The migration did not run: the files are exactly as they were, and none was added.
    assert_eq!(names(&dir), before);
    assert_eq!(
        std::fs::read(dir.join(LEGACY_DEVICE_SEED_FILE)).unwrap(),
        raw_seed
    );
    assert!(!vault.contains(SESSION_ITEM) && !vault.contains(DEVICE_SEED_ITEM));

    // Once the keychain opens, the same app moves them and carries on.
    vault.set_locked(false);
    assert_eq!(svc.status().unwrap()["signed_in"], true);
    svc.device().unwrap();
    assert_not_on_disk(&dir, SEAT.as_bytes());
    assert_not_on_disk(&dir, &raw_seed);
}

#[test]
fn a_new_sign_in_without_a_keychain_writes_no_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("brain");
    prepare(&dir);
    let before = names(&dir);
    // What a Brain client nobody gave a keychain gets outside a test binary.
    let svc = open(&dir, Arc::new(tamma_brain_client::NoSeatVault));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let e = rt
        .block_on(svc.set_session(SetSessionParams {
            seat_jwt: "h.e30.fresh-seat".into(),
            seat_tier: None,
            auto_register_device: None,
        }))
        .unwrap_err();
    assert_eq!(e, BrainClientError::KeychainUnavailable);
    assert!(svc.device().is_err());
    assert_not_on_disk(&dir, b"fresh-seat");
    assert_eq!(names(&dir), before, "no file is written instead");
}

#[test]
fn a_stale_legacy_session_never_replaces_the_keychain_sign_in() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("brain");
    prepare(&dir);
    let vault = Arc::new(MemorySeatVault::new());
    let svc = open(&dir, vault.clone());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(svc.set_session(SetSessionParams {
        seat_jwt: "h.e30.keychain-seat".into(),
        seat_tier: None,
        auto_register_device: None,
    }))
    .unwrap();
    drop(svc);
    // An older copy of `session.dat` turns up (restored from a backup, say).
    let stale = format!("{BRAIN}\nh.e30.stale-seat\n");
    std::fs::write(dir.join(LEGACY_SESSION_FILE), stale).unwrap();
    let svc = open(&dir, vault.clone());
    assert_eq!(svc.status().unwrap()["signed_in"], true);
    let item = vault.get(SESSION_ITEM).unwrap().unwrap();
    assert!(item.contains("keychain-seat") && !item.contains("stale-seat"));
    assert_not_on_disk(&dir, b"stale-seat");
    assert_not_on_disk(&dir, b"keychain-seat");
}

#[test]
fn sign_out_clears_the_keychain_sign_in_and_leaves_no_secret_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("brain");
    let (_, raw_seed) = legacy_files(&dir);
    let vault = Arc::new(MemorySeatVault::new());
    let svc = open(&dir, vault.clone());
    assert_eq!(svc.status().unwrap()["signed_in"], true);
    let v = svc.clear_session().unwrap();
    assert_eq!(v["cleared"], true);
    assert_eq!(v["signed_in"], false);
    assert!(!vault.contains(SESSION_ITEM));
    assert_not_on_disk(&dir, SEAT.as_bytes());
    assert_not_on_disk(&dir, &raw_seed);
    // Signed out after a reopen too: nothing came back.
    assert_eq!(
        open(&dir, vault.clone()).status().unwrap()["signed_in"],
        false
    );
}

#[test]
fn a_locked_keychain_is_never_reported_as_signed_out() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("brain");
    prepare(&dir);
    let vault = Arc::new(MemorySeatVault::new());
    vault.set_locked(true);
    let svc = open(&dir, vault.clone());
    // `check_can_run` (every run's gate) names the keychain, not a missing sign-in.
    assert_eq!(
        svc.check_can_run().unwrap_err(),
        BrainClientError::KeychainUnavailable
    );

    // The sign-in was read while the keychain was open; the device key was not yet.
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("brain");
    prepare(&dir);
    let vault = Arc::new(MemorySeatVault::new());
    let svc = open(&dir, vault.clone());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(svc.set_session(SetSessionParams {
        seat_jwt: "h.e30.read-seat".into(),
        seat_tier: None,
        auto_register_device: None,
    }))
    .unwrap();
    drop(svc);
    let svc = open(&dir, vault.clone());
    assert_eq!(
        svc.check_can_run().unwrap_err(),
        BrainClientError::DeviceNotRegistered
    );
    vault.set_locked(true);
    let st = svc.status().unwrap();
    assert_eq!(st["signed_in"], true);
    assert_eq!(st["keychain_unavailable"], true, "{st}");
}
