//! Updates are checked on schedule or on request, and downloaded and installed only on user action.
use crate::daemon_link::DaemonLink;
use serde::Serialize;
use std::sync::Arc;
use tauri::{ipc::Channel, utils::config::BundleType, AppHandle, Runtime, State};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::Mutex;

/// A tray click can recreate a destroyed webview before its listener exists.
#[tauri::command]
pub fn take_update_request(state: State<'_, crate::ipc::BridgeState>) -> bool {
    state
        .check_requested
        .swap(false, std::sync::atomic::Ordering::AcqRel)
}

#[derive(Default)]
pub struct PendingUpdate(Mutex<Option<(Update, Option<Vec<u8>>)>>);

#[derive(Serialize)]
pub struct Release {
    version: String,
    notes: Option<String>,
    manual: bool,
}

fn manual_download(bundle: Option<BundleType>) -> bool {
    matches!(bundle, Some(BundleType::Deb))
}

#[tauri::command]
pub async fn check_update<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, PendingUpdate>,
) -> Result<Option<Release>, ()> {
    let mut pending = state.0.lock().await;
    let updater = app
        .updater_builder()
        .restart_after_install(true)
        .build()
        .map_err(|_| ())?;
    // The check only: a stuck one would hold up the next, while a download has no limit.
    let update = tokio::time::timeout(std::time::Duration::from_secs(30), updater.check())
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    Ok(stage_update(
        &mut pending,
        update,
        tauri::utils::platform::bundle_type(),
    ))
}

fn stage_update(
    pending: &mut Option<(Update, Option<Vec<u8>>)>,
    update: Option<Update>,
    bundle: Option<BundleType>,
) -> Option<Release> {
    let release = update.as_ref().map(|u| Release {
        version: u.version.clone(),
        notes: u.body.clone(),
        manual: manual_download(bundle),
    });
    if let Some(u) = update {
        if !matches!(pending, Some((old, Some(_))) if old.version == u.version && old.signature == u.signature)
        {
            *pending = Some((u, None));
        }
    } else {
        *pending = None;
    }
    release
}

#[tauri::command]
pub async fn download_update(
    state: State<'_, PendingUpdate>,
    progress: Channel<Option<u64>>,
) -> Result<(), ()> {
    if manual_download(tauri::utils::platform::bundle_type()) {
        return Err(());
    }
    let mut pending = state.0.lock().await;
    let (update, bytes) = pending.as_mut().ok_or(())?;
    stage_download(
        bytes,
        update.download(download_progress(progress), || {}).await,
    )
}

fn stage_download<E>(
    bytes: &mut Option<Vec<u8>>,
    downloaded: Result<Vec<u8>, E>,
) -> Result<(), ()> {
    *bytes = Some(downloaded.map_err(|_| ())?);
    Ok(())
}

fn download_progress(progress: Channel<Option<u64>>) -> impl FnMut(usize, Option<u64>) {
    let mut received = 0u64;
    let mut previous = None;
    move |chunk, total| {
        received += chunk as u64;
        let percent = total
            .filter(|n| *n > 0)
            .map(|n| (100 * received / n).min(100));
        if percent != previous {
            let _ = progress.send(percent);
            previous = percent;
        }
    }
}

#[tauri::command]
pub async fn install_update(
    state: State<'_, PendingUpdate>,
    link: State<'_, Arc<DaemonLink>>,
    confirmed: bool,
) -> Result<Option<i64>, ()> {
    let pending = state.0.lock().await;
    let (update, bytes) = pending.as_ref().ok_or(())?;
    let bytes = bytes.as_ref().ok_or(())?;
    link.install_when_ready(confirmed, || update.install(bytes).map_err(|_| ()))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deb_uses_release_page() {
        assert!(manual_download(Some(BundleType::Deb)));
        assert!(!manual_download(Some(BundleType::AppImage)));
    }
}

#[cfg(test)]
#[test]
fn download_progress_sends_only_changes_to_the_webview() {
    let (tx, rx) = std::sync::mpsc::channel();
    let channel = Channel::new(move |response| {
        tx.send(response.deserialize::<Option<u64>>()?).unwrap();
        Ok(())
    });
    let mut report = download_progress(channel);
    report(0, None);
    report(1, Some(0));
    report(49, Some(200));
    report(1, Some(200));
    report(0, None);
    report(500, Some(200));
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        vec![Some(25), None, Some(100)]
    );
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[tokio::test]
async fn offline_release_metadata_controls_what_settings_can_download_and_install() {
    use serde_json::json;
    use tauri::Manager;
    let dir = tempfile::tempdir().unwrap();
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().plugins.0.insert(
        "updater".into(),
        json!({"pubkey":"fixture","endpoints":["fixture://offline/update"],"dangerousInsecureTransportProtocol":true}),
    );
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(PendingUpdate::default())
        .manage(Arc::new(DaemonLink::default()))
        .build(context)
        .unwrap();
    let updater = app
        .updater_builder()
        .executable_path(dir.path().join("Tamma.app/Contents/MacOS/Tamma"))
        .build()
        .unwrap();
    // The SDK initializes the TLS provider during a check. The unsupported scheme
    // returns locally before a request can leave the process.
    assert!(updater.check().await.is_err());
    let metadata = json!({"version":"99.2.3","notes":"release notes","url":"fixture://offline/package","signature":"fixture"});
    let update = updater.restore_update(metadata).unwrap().unwrap();
    let state = app.state::<PendingUpdate>();
    {
        let mut pending = state.0.lock().await;
        let release = stage_update(&mut pending, Some(update), Some(BundleType::Deb)).unwrap();
        assert_eq!(
            serde_json::to_value(release).unwrap(),
            json!({"version":"99.2.3","notes":"release notes","manual":true})
        );
        assert!(pending.as_ref().unwrap().1.is_none());
    }
    let progress = Channel::new(|_| panic!("an unsupported URL cannot yield update bytes"));
    assert!(download_update(app.state(), progress).await.is_err());
    let mut pending = state.0.lock().await;
    let (_, bytes) = pending.as_mut().unwrap();
    assert!(bytes.is_none());
    stage_download(bytes, Ok::<_, ()>(b"invalid package".to_vec())).unwrap();
    assert!(stage_download(bytes, Err("download interrupted")).is_err());
    drop(pending);
    assert!(install_update(app.state(), app.state(), true)
        .await
        .is_err());
    let mut pending = state.0.lock().await;
    assert_eq!(
        pending.as_ref().unwrap().1.as_deref(),
        Some(b"invalid package".as_slice())
    );
    assert!(stage_update(&mut pending, None, None).is_none());
    assert!(pending.is_none());
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[test]
fn stage_update_keeps_downloaded_bytes_only_for_the_same_file() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().plugins.0.insert(
        "updater".into(),
        json!({"pubkey":"fixture","endpoints":["fixture://offline/update"],"dangerousInsecureTransportProtocol":true}),
    );
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(context)
        .unwrap();
    let updater = app
        .updater_builder()
        .executable_path(dir.path().join("Tamma.app/Contents/MacOS/Tamma"))
        .build()
        .unwrap();
    let restore = |version: &str, signature: &str| {
        updater
            .restore_update(json!({"version":version,"notes":"notes","url":"fixture://offline/package","signature":signature}))
            .unwrap()
            .unwrap()
    };

    let mut pending = None;
    stage_update(&mut pending, Some(restore("99.2.3", "fixture")), None);
    stage_download(
        &mut pending.as_mut().unwrap().1,
        Ok::<_, ()>(b"downloaded package".to_vec()),
    )
    .unwrap();

    // Re-checking the same version keeps the already-downloaded bytes.
    stage_update(&mut pending, Some(restore("99.2.3", "fixture")), None);
    assert_eq!(pending.as_ref().unwrap().0.version, "99.2.3");
    assert_eq!(
        pending.as_ref().unwrap().1.as_deref(),
        Some(b"downloaded package".as_slice())
    );

    // The same version published again with another file is downloaded again.
    stage_update(&mut pending, Some(restore("99.2.3", "other")), None);
    assert!(pending.as_ref().unwrap().1.is_none());
    stage_download(
        &mut pending.as_mut().unwrap().1,
        Ok::<_, ()>(b"downloaded package".to_vec()),
    )
    .unwrap();

    // A different version replaces the staged entry and drops the old bytes.
    stage_update(&mut pending, Some(restore("99.2.4", "fixture")), None);
    assert_eq!(pending.as_ref().unwrap().0.version, "99.2.4");
    assert!(pending.as_ref().unwrap().1.is_none());
}
