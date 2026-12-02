mod commands;

pub use commands::AppState;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_process::init())
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            commands::list_connections,
            commands::save_connection,
            commands::delete_connection,
            commands::list_workspaces,
            commands::save_workspace,
            commands::delete_workspace,
            commands::list_groups,
            commands::save_group,
            commands::delete_group,
            commands::export_encrypted_backup,
            commands::import_encrypted_backup,
            commands::export_json_backup,
            commands::import_json_backup,
            commands::evaluate_query_safety,
            commands::test_database_connection,
            commands::test_ssh_tunnel,
            commands::ssh_trust_host,
            commands::ssh_forget_host,
            commands::session_open,
            commands::session_close,
            commands::session_execute,
            commands::session_list_tables,
            commands::session_ping,
            commands::session_browse,
            commands::session_build_select,
            commands::session_describe_table,
            commands::session_preview_changes,
            commands::session_apply_changes,
            commands::get_app_version,
            commands::is_vault_unlocked,
            commands::is_vault_initialized,
            commands::validate_vault_password,
            commands::reset_vault,
            commands::lock_vault,
            commands::change_master_password,
            commands::window_minimize,
            commands::window_maximize,
            commands::window_close,
            commands::window_start_dragging,
            // Pro commands
            commands::pro_status,
            commands::pro_server_available,
            commands::pro_register,
            commands::pro_resend_verification,
            commands::pro_forgot_password,
            commands::pro_login,
            commands::pro_commit_pending,
            commands::pro_sync,
            commands::pro_start_trial,
            commands::pro_account,
            commands::pro_revoke_device,
            commands::pro_logout,
            commands::pro_activate_license,
            commands::pro_team,
            commands::pro_team_invite,
            commands::pro_team_cancel_invite,
            commands::pro_team_remove_member,
            commands::pro_team_accept,
            commands::pro_team_decline,
            commands::pro_team_leave,
            // Teams aliases
            commands::teams_view,
            commands::teams_invite,
            commands::teams_cancel_invite,
            commands::teams_remove_member,
            commands::teams_accept,
            commands::teams_decline,
            commands::teams_leave,
            // Billing commands
            commands::billing_get_effective_state,
            commands::billing_request_otp,
            commands::billing_verify_otp,
            commands::billing_activate_license,
            commands::billing_create_checkout,
            commands::billing_poll_checkout,
            commands::billing_sign_out,
            // Pro features
            commands::pro_sync_vault,
            commands::pro_ssh_tunnel,
            commands::evaluate_query_blast_radius,
            // AI DBA Copilot
            commands::ai_chat,
            commands::ai_explain,
            // DB Service Engine Manager (DBngin-style)
            commands::svc_list,
            commands::svc_get,
            commands::svc_engine_versions,
            commands::svc_available_versions,
            commands::svc_suggest_port,
            commands::svc_create,
            commands::svc_start,
            commands::svc_restart,
            commands::svc_stop,
            commands::svc_stop_all,
            commands::svc_update,
            commands::svc_remove,
            commands::svc_logs,
            commands::svc_reveal_data_dir,
            commands::svc_open_in_studio,
            commands::svc_list_databases,
            commands::svc_create_database,
            commands::server_list_databases,
            commands::server_create_database,
            commands::saved_list_databases,
            commands::saved_create_database,
            commands::svc_probe,
            commands::svc_test_connection,
            // P2.2 stub commands: crash / feedback / profile / perf / AI settings
            commands::get_pending_crash_report,
            commands::dismiss_crash_report,
            commands::submit_feedback,
            commands::get_performance_prefs,
            commands::set_performance_prefs,
            commands::list_profiles,
            commands::save_profile,
            commands::verify_pin,
            commands::get_ai_settings,
            commands::save_ai_settings,
            commands::set_ai_api_key,
            commands::clear_ai_api_key
        ])
        // The window starts hidden (tauri.conf.json `visible: false`) and is shown once the
        // page — whose first paint is the boot splash — has loaded, so the user never sees
        // WebView2's blank white surface.
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
                let _ = webview.window().show();
                let _ = webview.window().set_focus();
            }
        })
        .setup(|app| {
            use tauri::Manager;
            // Safety net: show the window even if the load event never arrives.
            if let Some(w) = app.get_webview_window("main") {
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(2500));
                    if !w.is_visible().unwrap_or(true) {
                        let _ = w.show();
                    }
                });
            }
            // Desktop only: the updater has no mobile implementation.
            #[cfg(desktop)]
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;

            #[cfg(target_os = "linux")]
            {
                // Fedora/Arch/RHEL: tauri-plugin-updater hardcodes
                // /etc/ssl/certs/ca-certificates.crt, which does not exist there. Fix a dangling
                // SSL_CERT_FILE so spawned DB services do not inherit a poisoned value.
                if let Ok(cert) = std::env::var("SSL_CERT_FILE")
                    && !std::path::Path::new(&cert).exists()
                {
                    let valid_ca = [
                        "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
                        "/etc/pki/tls/cert.pem",
                        "/etc/ssl/ca-bundle.pem",
                        "/etc/ssl/cert.pem",
                    ]
                    .into_iter()
                    .find(|p| std::path::Path::new(p).exists());
                    unsafe {
                        match valid_ca {
                            Some(valid) => std::env::set_var("SSL_CERT_FILE", valid),
                            None => std::env::remove_var("SSL_CERT_FILE"),
                        }
                    }
                }
            }
            commands::spawn_service_autostart(app.handle().clone());
            Ok(())
        });

    builder
        .run(tauri::generate_context!())
        .expect("error while running CATable application");
}
