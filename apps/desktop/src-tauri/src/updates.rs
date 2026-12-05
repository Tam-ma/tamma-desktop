//! Updates are checked and staged only in response to user actions.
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
    let update = app
        .updater_builder()
        .restart_after_install(true)
        .build()
        .map_err(|_| ())?
        .check()
        .await
        .map_err(|_| ())?;
    let release = update.as_ref().map(|u| Release {
        version: u.version.clone(),
        notes: u.body.clone(),
        manual: manual_download(tauri::utils::platform::bundle_type()),
    });
    *pending = update.map(|u| (u, None));
    Ok(release)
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
    *bytes = Some(
        update
            .download(download_progress(progress), || {})
            .await
            .map_err(|_| ())?,
    );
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
