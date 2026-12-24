mod event_log;
mod job_service;
mod keyring_vault;
mod media_processor;
mod support_diagnostics;

use event_log::JsonlEventLog;
use job_service::JobManager;
use keyring_vault::KeyringSessionVault;
use pasta_core::{
    DemoAdapter, DownloadJob, LogEvent, LogOutcome, LogRecord, ManifestInspection,
    ProtectionStatus, ResolvedTitle, ServiceAdapter, ServiceDescriptor, SessionVault,
    TitleReference, TrackSelection, initial_service_catalog, inspect_manifest_url,
};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

#[tauri::command]
async fn inspect_manifest(
    source_url: String,
    event_log: tauri::State<'_, JsonlEventLog>,
) -> Result<ManifestInspection, String> {
    let result = inspect_manifest_url(&source_url).await;
    if let Ok(inspection) = &result {
        let (event, outcome) = if inspection.protection == ProtectionStatus::Clear {
            (LogEvent::ManifestInspected, LogOutcome::Succeeded)
        } else {
            (LogEvent::IneligibleMediaBlocked, LogOutcome::Blocked)
        };
        let _ = event_log.record(&LogRecord::new(event, outcome, None, Some(&source_url)));
    } else {
        let _ = event_log.record(&LogRecord::new(
            LogEvent::ManifestInspectionFailed,
            LogOutcome::Failed,
            None,
            Some(&source_url),
        ));
    }
    result.map_err(|_| "Could not inspect this manifest. Check the URL and connection.".into())
}

#[tauri::command]
async fn resolve_demo_title(
    input: String,
    event_log: tauri::State<'_, JsonlEventLog>,
) -> Result<ResolvedTitle, String> {
    let adapter = DemoAdapter;
    let reference = TitleReference {
        service_id: "demo".into(),
        input,
        title_hint: None,
    };
    let _ = event_log.record(&LogRecord::new(
        LogEvent::ResolverStarted,
        LogOutcome::Started,
        Some("demo"),
        Some(&reference.input),
    ));
    let result = adapter.resolve_title(reference, None).await;
    if let Ok(resolved) = &result {
        let _ = event_log.record(&LogRecord::new(
            LogEvent::ResolverSucceeded,
            LogOutcome::Succeeded,
            Some("demo"),
            resolved.manifest_url.as_deref(),
        ));
    } else {
        let _ = event_log.record(&LogRecord::new(
            LogEvent::ResolverFailed,
            LogOutcome::Failed,
            Some("demo"),
            None,
        ));
    }
    result.map_err(|_| "Enter an HLS/DASH manifest URL or the demo title clear-hls-demo.".into())
}

#[tauri::command]
fn service_catalog() -> Vec<ServiceDescriptor> {
    initial_service_catalog()
}

#[tauri::command]
fn credential_store_available() -> bool {
    keyring::Entry::store_status().is_ok()
}

#[tauri::command]
async fn track_selection_changed(
    selection: TrackSelection,
    event_log: tauri::State<'_, JsonlEventLog>,
) -> Result<(), String> {
    let track_count = selection.video_track_ids.len()
        + selection.audio_track_ids.len()
        + selection.subtitle_track_ids.len();
    if track_count > 128 {
        return Err("Track selection exceeds the supported limit.".into());
    }
    let _ = event_log.record(&LogRecord::new(
        LogEvent::TrackSelectionChanged,
        LogOutcome::Succeeded,
        Some("demo"),
        None,
    ));
    Ok(())
}

#[tauri::command]
async fn session_store_available_for_service(
    service_id: String,
    vault: tauri::State<'_, KeyringSessionVault>,
) -> Result<bool, String> {
    if !initial_service_catalog()
        .iter()
        .any(|service| service.id == service_id)
    {
        return Err("Unknown service.".into());
    }
    let placeholder = pasta_core::AuthenticatedSession {
        service_id: service_id.clone(),
        handle: pasta_core::SessionHandle(format!("keyring:{service_id}")),
        expires_at_unix_seconds: None,
    };
    vault
        .load_secret(&placeholder)
        .await
        .map(|secret| secret.is_some())
        .map_err(|_| {
            "Could not read session status from the operating-system credential store.".into()
        })
}

#[tauri::command]
async fn create_download_job(
    inspection: ManifestInspection,
    selection: TrackSelection,
    manager: tauri::State<'_, JobManager>,
) -> Result<DownloadJob, String> {
    manager
        .inner()
        .clone()
        .enqueue(&inspection, selection)
        .await
        .map_err(|_| "This media cannot be queued for a clear-media download.".into())
}

#[tauri::command]
fn list_download_jobs(manager: tauri::State<'_, JobManager>) -> Result<Vec<DownloadJob>, String> {
    manager
        .list()
        .map_err(|_| "Could not read the local download queue.".into())
}

#[tauri::command]
fn cancel_download_job(
    job_id: String,
    manager: tauri::State<'_, JobManager>,
) -> Result<(), String> {
    manager
        .cancel(&job_id)
        .map_err(|_| "Could not cancel that download job.".into())
}

#[tauri::command]
fn process_download_job(
    job_id: String,
    manager: tauri::State<'_, JobManager>,
) -> Result<DownloadJob, String> {
    manager
        .process_download(&job_id)
        .map_err(|_| "Could not start local processing. Check FFmpeg, the selected tracks, and the active queue.".into())
}

#[tauri::command]
fn open_processed_media(
    job_id: String,
    app: tauri::AppHandle,
    manager: tauri::State<'_, JobManager>,
) -> Result<(), String> {
    let path = manager
        .processed_file_path(&job_id)
        .map_err(|_| "Only a completed PASTA media file can be opened.".to_string())?;
    app.opener()
        .open_path(path.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|_| "Could not open the media file in the system's default player.".to_string())
}

#[tauri::command]
fn storage_usage(
    manager: tauri::State<'_, JobManager>,
) -> Result<job_service::StorageUsage, String> {
    manager
        .storage_usage()
        .map_err(|_| "Could not read local storage usage.".into())
}

#[tauri::command]
fn media_processor_available(manager: tauri::State<'_, JobManager>) -> bool {
    manager.processing_available()
}

#[tauri::command]
fn export_support_diagnostics(
    app: tauri::AppHandle,
    manager: tauri::State<'_, JobManager>,
    event_log: tauri::State<'_, JsonlEventLog>,
) -> Result<String, String> {
    let jobs = manager
        .list()
        .map_err(|_| "Could not read the local queue for diagnostics.".to_string())?;
    let events = event_log
        .recent_records()
        .map_err(|_| "Could not read the redacted event log.".to_string())?;
    let export_directory = app
        .path()
        .download_dir()
        .map_err(|_| "Could not find the Downloads folder.".to_string())?
        .join("PASTA");
    support_diagnostics::export_support_diagnostics(&export_directory, &jobs, events)
        .map(|path| path.to_string_lossy().into_owned())
        .map_err(|_| "Could not save the support diagnostics file.".to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let log_path = app.path().app_log_dir()?.join("events.jsonl");
            app.manage(JsonlEventLog::open(&log_path)?);
            app.manage(KeyringSessionVault);
            let app_data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&app_data_dir)?;
            let manager = JobManager::open(
                &app_data_dir.join("jobs.sqlite3"),
                &app.path().download_dir()?.join("PASTA"),
            )?;
            manager.resume_pending().map_err(std::io::Error::other)?;
            app.manage(manager);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            inspect_manifest,
            resolve_demo_title,
            service_catalog,
            credential_store_available,
            track_selection_changed,
            session_store_available_for_service,
            create_download_job,
            list_download_jobs,
            cancel_download_job,
            process_download_job,
            open_processed_media,
            storage_usage,
            media_processor_available,
            export_support_diagnostics
        ])
        .run(tauri::generate_context!())
        .expect("error while running PASTA desktop application");
}
