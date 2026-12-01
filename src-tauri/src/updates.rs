use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_updater::UpdaterExt;
use tokio::time::sleep;

pub fn start(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        sleep(Duration::from_secs(8)).await;
        loop {
            if let Err(error) = apply_latest(&app).await {
                eprintln!("Continuum update check failed: {error}");
            }
            sleep(Duration::from_secs(60 * 60)).await;
        }
    });
}

async fn apply_latest(app: &AppHandle) -> tauri_plugin_updater::Result<()> {
    let updater = app
        .updater_builder()
        .timeout(Duration::from_secs(90))
        .build()?;
    if let Some(update) = updater.check().await? {
        let package = update.download(|_, _| {}, || {}).await?;
        loop {
            // Keep the session lock through installer launch so a new mirror
            // cannot start between the idle check and the updater exiting.
            if let Some(result) = crate::scrcpy::with_idle_session(|| update.install(&package)) {
                return result;
            }
            sleep(Duration::from_secs(2)).await;
        }
    }
    Ok(())
}
