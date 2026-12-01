pub mod actions;
pub mod devices;
#[cfg(windows)]
mod mirror_window;
#[cfg(windows)]
mod phone_unlock;
pub mod scrcpy;
mod settings;
mod tools;
#[cfg(windows)]
mod updates;

#[tauri::command]
fn environment(app: tauri::AppHandle) -> serde_json::Value {
    serde_json::json!({
        "adb": tools::tool(&app, "adb").exists(),
        "scrcpy": scrcpy::scrcpy_available(&app),
        "data_dir": tools::data_dir(&app).to_string_lossy(),
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            #[cfg(windows)]
            updates::start(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            environment,
            devices::discover_devices,
            devices::list_devices,
            devices::check_phone_lock,
            #[cfg(windows)]
            phone_unlock::prepare_phone_unlock,
            #[cfg(windows)]
            phone_unlock::submit_phone_pin,
            #[cfg(windows)]
            phone_unlock::save_phone_pin,
            #[cfg(windows)]
            phone_unlock::forget_phone_pin,
            devices::connect_device,
            devices::pair_device,
            devices::disconnect_device,
            devices::scan_subnet,
            devices::restart_adb,
            scrcpy::start_mirror,
            scrcpy::start_watch,
            scrcpy::list_watch_apps,
            scrcpy::stop_mirror,
            scrcpy::resize_mirror_controls,
            scrcpy::mirror_control,
            scrcpy::share_with_mirror,
            scrcpy::mirror_options,
            scrcpy::update_mirror_view,
            scrcpy::quick_mirror,
            actions::qr_for,
            actions::capture_screen,
            actions::phone_control,
            actions::read_clipboard,
            actions::send_clipboard,
            actions::push_file,
            actions::pick_file,
            actions::send_files,
            actions::device_info,
            actions::open_folder,
            settings::get_settings,
            settings::save_settings,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Mirror-Rust");
}
