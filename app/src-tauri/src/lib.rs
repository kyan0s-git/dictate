//! Dictate desktop shell: Tauri commands over `dictate-service`.
//!
//! The webview gets no filesystem, shell or network permissions. Every file
//! and network operation is a typed Rust command below, and data leaves the
//! encrypted library only through explicit exports.

mod commands;
mod state;

use state::AppState;
use tauri::Manager;

pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .try_init();

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            app.manage(AppState::new(dir));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_status,
            commands::unlock,
            commands::set_tier,
            commands::list_workspaces,
            commands::create_workspace,
            commands::set_workspace_policy,
            commands::update_workspace,
            commands::delete_workspace,
            commands::move_sessions,
            commands::delete_sessions,
            commands::list_sessions,
            commands::session_detail,
            commands::search,
            commands::rename_session,
            commands::set_tags,
            commands::rename_speaker,
            commands::set_teacher,
            commands::set_template,
            commands::list_templates,
            commands::rerun,
            commands::delete_session,
            commands::export_session,
            commands::session_audio,
            commands::list_devices,
            commands::system_audio_support,
            commands::start_recording,
            commands::pause_recording,
            commands::resume_recording,
            commands::mark,
            commands::stop_recording,
            commands::import_files,
            commands::models_catalog,
            commands::install_model,
            commands::cancel_install,
            commands::remove_model,
            commands::get_settings,
            commands::set_setting,
            commands::audit_log,
            commands::backup_now,
            commands::power_status,
            commands::process_now,
            commands::process_later,
        ])
        .run(tauri::generate_context!());
    if let Err(e) = result {
        tracing::error!(error = %e, "failed to start Dictate");
        std::process::exit(1);
    }
}
