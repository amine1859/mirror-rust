use serde::Serialize;
use std::io::{BufRead, BufReader};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

static SESSION: OnceLock<Mutex<Option<Child>>> = OnceLock::new();
fn session() -> &'static Mutex<Option<Child>> {
    SESSION.get_or_init(|| Mutex::new(None))
}

#[cfg(windows)]
pub(crate) fn with_idle_session<T>(action: impl FnOnce() -> T) -> Option<T> {
    let guard = session().lock().ok()?;
    if guard.is_some() {
        return None;
    }
    Some(action())
}

use crate::tools::tool;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

#[derive(Clone, Serialize)]
pub struct MirrorOptions {
    quality: String,
    actual_size: bool,
    fit_mode: String,
    watch: bool,
    virtual_app: Option<String>,
    phone_screen_off: bool,
}
impl Default for MirrorOptions {
    fn default() -> Self {
        Self {
            quality: "High".into(),
            actual_size: false,
            fit_mode: "fit".into(),
            watch: false,
            virtual_app: None,
            phone_screen_off: false,
        }
    }
}
static OPTIONS: OnceLock<Mutex<MirrorOptions>> = OnceLock::new();
fn options() -> &'static Mutex<MirrorOptions> {
    OPTIONS.get_or_init(Mutex::default)
}

#[tauri::command]
pub fn mirror_options() -> Result<MirrorOptions, String> {
    options()
        .lock()
        .map(|o| o.clone())
        .map_err(|_| "session lock failed".into())
}

static SESSION_SERIAL: OnceLock<Mutex<String>> = OnceLock::new();
fn current_serial() -> &'static Mutex<String> {
    SESSION_SERIAL.get_or_init(|| Mutex::new(String::new()))
}

pub fn overlay_width(_expanded: bool) -> f64 {
    320.0
}
pub fn overlay_height(expanded: bool) -> f64 {
    if expanded {
        258.0
    } else {
        48.0
    }
}

fn show_overlay(app: &AppHandle) -> Result<(), String> {
    if app.get_webview_window("mirror-controls").is_some() {
        return Ok(());
    }
    let main = app
        .get_webview_window("main")
        .ok_or("main window unavailable")?;
    let monitor = main
        .current_monitor()
        .map_err(|e| e.to_string())?
        .ok_or("monitor unavailable")?;
    let scale = monitor.scale_factor();
    let origin = monitor.position();
    let bounds = monitor.size();
    let x = (origin.x as f64 + bounds.width as f64) / scale - 340.0;
    let y = origin.y as f64 / scale + 14.0;
    WebviewWindowBuilder::new(
        app,
        "mirror-controls",
        WebviewUrl::App("overlay.html".into()),
    )
    .title("Mirror controls")
    .inner_size(overlay_width(false), overlay_height(false))
    .position(x, y)
    .visible(!cfg!(windows))
    .focused(false)
    .transparent(true)
    .background_color(tauri::window::Color(0, 0, 0, 0))
    .decorations(false)
    .shadow(false)
    .resizable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .build()
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub fn resize_mirror_controls(window: tauri::WebviewWindow, expanded: bool) -> Result<(), String> {
    if window.label() != "mirror-controls" {
        return Err("invalid control window".into());
    }
    let width = overlay_width(expanded);
    window
        .set_size(tauri::LogicalSize::new(width, overlay_height(expanded)))
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn share_with_mirror(
    app: AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<crate::actions::FileTransfer>, String> {
    let serial = current_serial()
        .lock()
        .map_err(|_| "session lock failed")?
        .clone();
    crate::actions::send_files(app, window, serial).await
}

#[tauri::command]
pub fn mirror_control(app: AppHandle, action: String) -> Result<String, String> {
    let serial = current_serial()
        .lock()
        .map_err(|_| "session lock failed")?
        .clone();
    if serial.is_empty() {
        return Err("No mirror session is running.".into());
    }
    if mirror_options()?.virtual_app.is_some()
        && !matches!(action.as_str(), "volume-down" | "volume-up")
    {
        return Err("Use the app window to control the virtual display.".into());
    }
    if action == "screenshot" {
        return crate::actions::capture_screen(app, serial);
    }
    crate::actions::phone_control(app, serial, action)
}

#[derive(Debug, Clone, Serialize)]
pub struct Preset {
    pub name: &'static str,
    pub resolution: &'static str,
    pub fps: &'static str,
    pub bitrate: &'static str,
    pub description: &'static str,
}

pub const PRESETS: [Preset; 4] = [
    Preset {
        name: "Low",
        resolution: "720",
        fps: "30",
        bitrate: "2M",
        description: "720p · up to 30fps · 2 Mbps",
    },
    Preset {
        name: "Medium",
        resolution: "720",
        fps: "60",
        bitrate: "6M",
        description: "720p · up to 60fps · 6 Mbps",
    },
    Preset {
        name: "High",
        resolution: "1080",
        fps: "60",
        bitrate: "8M",
        description: "1080p · 60fps · 8 Mbps",
    },
    Preset {
        name: "Ultra",
        resolution: "",
        fps: "",
        bitrate: "50M",
        description: "Native resolution · unlimited fps · 50 Mbps",
    },
];

pub fn preset_flags(preset: &str) -> Vec<String> {
    stream_flags(preset, false)
}

fn stream_flags(preset: &str, virtual_display: bool) -> Vec<String> {
    let chosen = PRESETS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(preset))
        .unwrap_or(&PRESETS[1]);

    let mut args = vec!["--keep-active".into()];
    if !chosen.resolution.is_empty() {
        args.push("--max-size".into());
        let max_size = if virtual_display && chosen.name == "High" {
            "1920"
        } else {
            chosen.resolution
        };
        args.push(max_size.into());
    }
    if !chosen.fps.is_empty() {
        args.push("--max-fps".into());
        args.push(chosen.fps.into());
    }
    args.push("--video-bit-rate".into());
    args.push(chosen.bitrate.into());
    args
}

/// Fullscreen playback with automatic phone orientation and buffering for jitter.
pub fn watch_flags(actual_size: bool) -> Vec<String> {
    watch_session_flags("High", actual_size, None)
}

fn watch_session_flags(quality: &str, actual_size: bool, package: Option<&str>) -> Vec<String> {
    let mut args = stream_flags(quality, package.is_some());
    args.extend([
        "--fullscreen".into(),
        "--disable-screensaver".into(),
        "--video-buffer=200".into(),
        "--audio-buffer=200".into(),
        if actual_size {
            "--render-fit=unscaled".into()
        } else {
            "--render-fit=letterbox".into()
        },
    ]);
    if let Some(package) = package {
        args.extend([
            "--new-display=1920x1080/240".into(),
            "--no-vd-system-decorations".into(),
            format!("--start-app={package}"),
        ]);
    }
    args
}

#[derive(Serialize)]
pub struct WatchApp {
    name: String,
    package: String,
}

fn valid_package_name(package: &str) -> bool {
    package.split('.').all(|segment| {
        let mut bytes = segment.bytes();
        bytes
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

fn parse_watch_apps(output: &str) -> Option<Vec<WatchApp>> {
    let mut lines = output
        .lines()
        .skip_while(|line| !line.ends_with("List of apps:"))
        .peekable();
    lines.next()?;
    let mut apps = Vec::new();
    while let Some(line) = lines.next() {
        let line = line.trim();
        let Some(row) = line.strip_prefix("* ").or_else(|| line.strip_prefix("- ")) else {
            continue;
        };
        // scrcpy prints the package on a continuation line for long labels.
        let (name, package) = if let Some(next) =
            lines.next_if(|next| next.starts_with("    ") && valid_package_name(next.trim()))
        {
            (row, next.trim())
        } else if let Some((name, package)) = row.rsplit_once("  ") {
            (name.trim_end(), package)
        } else {
            continue;
        };
        if !name.is_empty() && valid_package_name(package) {
            apps.push(WatchApp {
                name: name.into(),
                package: package.into(),
            });
        }
    }
    Some(apps)
}

fn playback_fps(line: &str) -> Option<&str> {
    let value = line.trim().strip_prefix("INFO: ")?;
    let (fps, rest) = value.split_once(" fps")?;
    fps.parse::<u32>().ok()?;
    if rest.is_empty() {
        return Some(value);
    }
    rest.strip_prefix(" (+")?
        .strip_suffix(" frames skipped)")?
        .parse::<u32>()
        .ok()?;
    Some(value)
}

#[tauri::command]
pub async fn list_watch_apps(app: AppHandle, serial: String) -> Result<Vec<WatchApp>, String> {
    if serial.is_empty() {
        return Err("Choose a connected phone first.".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let guard = session()
            .try_lock()
            .map_err(|_| "The phone is busy. Try again in a moment.")?;
        if guard.is_some() {
            return Err("Close the mirror before opening another app.".into());
        }
        let (sdk, _, ok) = crate::tools::run(
            &tool(&app, "adb"),
            &["-s", &serial, "shell", "getprop", "ro.build.version.sdk"],
        )?;
        if ok && sdk.parse::<u32>().is_ok_and(|version| version < 29) {
            return Err("Opening an app on a virtual display requires Android 10 or later.".into());
        }
        let (out, err, ok) =
            crate::tools::run(&tool(&app, "scrcpy"), &["-s", &serial, "--list-apps"])?;
        if !ok {
            return Err(format!(
                "Couldn’t read apps from your phone. {}",
                if err.is_empty() { out } else { err }
            ));
        }
        parse_watch_apps(&out)
            .or_else(|| parse_watch_apps(&err))
            .ok_or_else(|| {
                "Couldn’t read apps from your phone. Check the connection and try again.".into()
            })
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Start scrcpy detached. Returns immediately so the UI stays responsive.
#[tauri::command]
pub fn start_mirror(
    app: AppHandle,
    serial: String,
    preset: String,
    phone_screen_off: Option<bool>,
) -> Result<String, String> {
    launch_mirror(
        app,
        serial,
        preset_flags(&preset),
        MirrorOptions {
            quality: preset,
            phone_screen_off: phone_screen_off.unwrap_or(true),
            ..Default::default()
        },
    )
}

#[tauri::command]
pub fn start_watch(
    app: AppHandle,
    serial: String,
    actual_size: bool,
    package: Option<String>,
    phone_screen_off: Option<bool>,
) -> Result<String, String> {
    if package
        .as_deref()
        .is_some_and(|name| !valid_package_name(name))
    {
        return Err("Choose an installed Android app.".into());
    }
    let phone_screen_off = phone_screen_off.unwrap_or_default();
    launch_mirror(
        app,
        serial,
        watch_session_flags("High", actual_size, package.as_deref()),
        MirrorOptions {
            watch: true,
            actual_size,
            fit_mode: if actual_size { "actual" } else { "fit" }.into(),
            virtual_app: package,
            phone_screen_off,
            ..Default::default()
        },
    )
}

fn launch_mirror(
    app: AppHandle,
    serial: String,
    flags: Vec<String>,
    mirror: MirrorOptions,
) -> Result<String, String> {
    let scrcpy = tool(&app, "scrcpy");
    let mut args: Vec<String> = Vec::new();
    if !serial.is_empty() {
        args.push("-s".into());
        args.push(serial.clone());
    }
    args.extend(flags);
    let turn_off_at_start = mirror.phone_screen_off && !mirror.watch;
    if turn_off_at_start {
        args.push("--turn-screen-off".into());
    }

    let mut guard = session()
        .try_lock()
        .map_err(|_| "The phone is busy. Try again in a moment.")?;
    if guard.is_some() {
        return Err("A mirror session is already running. Stop it first.".into());
    }
    let mut child = crate::tools::command(&scrcpy)
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start scrcpy: {e}"))?;
    *current_serial().lock().map_err(|_| "session lock failed")? = serial.clone();
    *options().lock().map_err(|_| "session lock failed")? = mirror.clone();
    let pid = child.id();
    let started = format!("scrcpy started with {} preset (pid {pid})", mirror.quality);
    let stderr = child.stderr.take();
    let stdout = child.stdout.take();
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    *guard = Some(child);
    drop(guard);
    let _ = app.emit("mirror-started", ());
    let thread_app = app.clone();
    std::thread::spawn(move || {
        let app = thread_app;
        let ready = Arc::new(AtomicBool::new(false));
        let app_start_requested = Arc::new(AtomicBool::new(mirror.virtual_app.is_none()));
        let stdout_app_start = app_start_requested.clone();
        let stdout_app = app.clone();
        let stdout_ready = ready.clone();
        let stdout_reader = std::thread::spawn(move || {
            if let Some(stream) = stdout {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    if line.starts_with("[server] INFO: Starting app \"") {
                        stdout_app_start.store(true, Ordering::SeqCst);
                    }
                    if let Some(sample) = playback_fps(&line) {
                        let _ = stdout_app.emit_to("main", "mirror-fps", sample);
                    }
                    if line.contains("Texture") && !stdout_ready.swap(true, Ordering::SeqCst) {
                        let _ = show_overlay(&stdout_app);
                        let _ = stdout_app.emit("mirror-ready", ());
                    }
                }
            }
        });
        let stderr_app = app.clone();
        let stderr_ready = ready.clone();
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(stream) = stderr {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    if let Some(sample) = playback_fps(&line) {
                        let _ = stderr_app.emit_to("main", "mirror-fps", sample);
                        continue;
                    }
                    if line.contains("Texture") && !stderr_ready.swap(true, Ordering::SeqCst) {
                        let _ = show_overlay(&stderr_app);
                        let _ = stderr_app.emit("mirror-ready", ());
                    }
                    if text.len() < 16384 {
                        text.push_str(&line);
                        text.push('\n');
                    }
                }
            }
            text
        });
        #[cfg(windows)]
        let mut screen_off =
            (mirror.phone_screen_off && !turn_off_at_start).then_some(None::<std::time::Instant>);
        #[cfg(windows)]
        let mut screen_off_ready_since = None;
        let outcome = loop {
            let mut slot = match session().lock() {
                Ok(slot) => slot,
                Err(_) => break Err("session lock failed".to_string()),
            };
            match slot.as_mut().map(|child| child.try_wait()) {
                Some(Ok(Some(status))) => {
                    break Ok(status);
                }
                Some(Ok(None)) => {
                    drop(slot);
                    #[cfg(windows)]
                    if let Some(overlay) = app.get_webview_window("mirror-controls") {
                        crate::mirror_window::follow(pid, &overlay);
                    }
                    #[cfg(windows)]
                    if let Some(ref mut since) = screen_off {
                        if ready.load(Ordering::SeqCst) && !STOP_REQUESTED.load(Ordering::SeqCst) {
                            let elapsed =
                                since.get_or_insert_with(std::time::Instant::now).elapsed();
                            if elapsed >= Duration::from_secs(10) {
                                screen_off = None;
                                let _ = app.emit("mirror-note", "Continuum couldn’t turn off the phone display automatically. Mirroring is still running.");
                            } else if app_start_requested.load(Ordering::SeqCst)
                                && screen_off_ready_since
                                    .get_or_insert_with(std::time::Instant::now)
                                    .elapsed()
                                    >= Duration::from_millis(1500)
                                && crate::mirror_window::blank_phone_display(pid)
                            {
                                screen_off = None;
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Some(Err(error)) => {
                    break Err(error.to_string());
                }
                None => break Err("session ended".into()),
            }
        };
        let _ = stdout_reader.join();
        let details = reader.join().unwrap_or_default();
        let disconnected = !STOP_REQUESTED.load(Ordering::SeqCst)
            && matches!(&outcome, Ok(status) if status.code() == Some(2));
        let message = match outcome {
            Ok(status) if status.success() => format!("Mirror session ended for {serial}."),
            Ok(_) if !details.trim().is_empty() => {
                format!("Mirror session ended for {serial}: {}", details.trim())
            }
            Ok(_) => format!("Mirror session ended for {serial}."),
            Err(error) => format!("Mirror session ended: {error}"),
        };
        if let Some(window) = app.get_webview_window("mirror-controls") {
            let _ = window.close();
        }
        if let Ok(mut slot) = session().lock() {
            let _ = app.emit("mirror-ended", serde_json::json!({
                "message": message, "disconnected": disconnected, "serial": serial, "watch": mirror.watch,
                "phone_screen_off": mirror.phone_screen_off,
                "package": mirror.virtual_app, "failed": !ready.load(Ordering::SeqCst) && !STOP_REQUESTED.load(Ordering::SeqCst),
            }));
            if let Ok(mut serial) = current_serial().lock() {
                serial.clear();
            }
            *slot = None;
        }
    });
    Ok(started)
}

#[tauri::command]
pub fn stop_mirror() -> Result<String, String> {
    let mut guard = session().lock().map_err(|_| "session lock failed")?;
    let child = guard.as_mut().ok_or("No mirror session is running.")?;
    STOP_REQUESTED.store(true, Ordering::SeqCst);
    child
        .kill()
        .map_err(|e| format!("Could not stop mirror: {e}"))?;
    Ok("Stopping mirror…".into())
}

/// Parse the logical display size that scrcpy receives, preferring an override.
pub fn parse_display_size(output: &str) -> Option<(u32, u32)> {
    let mut physical = None;
    let mut overridden = None;
    for line in output.lines() {
        let (label, value) = match line.trim().split_once(':') {
            Some(v) => v,
            None => continue,
        };
        let (w, h) = match value.trim().split_once('x') {
            Some(v) => v,
            None => continue,
        };
        let (w, h) = match (w.trim().parse::<u32>(), h.trim().parse::<u32>()) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 && w <= 32768 && h <= 32768 => (w, h),
            _ => continue,
        };
        match label.trim() {
            "Physical size" => physical = Some((w, h)),
            "Override size" => overridden = Some((w, h)),
            _ => {}
        }
    }
    overridden.or(physical)
}

/// Centered crop in the display's natural orientation, with an undistorted landscape target.
pub fn center_crop(
    width: u32,
    height: u32,
    ratio_w: u32,
    ratio_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    if width < 2 || height < 2 || ratio_w == 0 || ratio_h == 0 {
        return None;
    }
    let (target_w, target_h) = if width <= height {
        (ratio_h as u64, ratio_w as u64)
    } else {
        (ratio_w as u64, ratio_h as u64)
    };
    let (w, h) = (width as u64, height as u64);
    let (crop_w, crop_h) = if w * target_h > h * target_w {
        (h * target_w / target_h, h)
    } else {
        (w, w * target_h / target_w)
    };
    let (crop_w, crop_h) = ((crop_w & !1) as u32, (crop_h & !1) as u32);
    if crop_w < 2 || crop_h < 2 {
        return None;
    }
    Some((crop_w, crop_h, (width - crop_w) / 2, (height - crop_h) / 2))
}

/// scrcpy applies crop and quality on startup, so changing them restarts the session.
#[tauri::command]
pub async fn update_mirror_view(
    app: AppHandle,
    quality: String,
    fit_mode: String,
) -> Result<(), String> {
    if !PRESETS.iter().any(|p| p.name == quality) {
        return Err("Unknown quality".into());
    }
    if !["fit", "actual", "zoom_16_9", "fill"].contains(&fit_mode.as_str()) {
        return Err("Unknown scaling option".into());
    }
    let serial = current_serial()
        .lock()
        .map_err(|_| "session lock failed")?
        .clone();
    let old = mirror_options()?;
    if serial.is_empty() {
        return Err("No mirror session is running".into());
    }
    if old.virtual_app.is_some() && !matches!(fit_mode.as_str(), "fit" | "actual") {
        return Err("Choose Fit display or Actual pixels for the virtual display.".into());
    }
    let crop = if fit_mode == "zoom_16_9" || fit_mode == "fill" {
        let (out, err, ok) =
            crate::tools::run(&tool(&app, "adb"), &["-s", &serial, "shell", "wm", "size"])?;
        if !ok {
            return Err(format!(
                "Could not read the phone display size: {}",
                if err.is_empty() { out } else { err }
            ));
        }
        let (width, height) = parse_display_size(&out)
            .ok_or("Could not read the phone display size. The current mirror is still running.")?;
        let (rw, rh) = if fit_mode == "fill" {
            let monitor = app
                .get_webview_window("main")
                .ok_or("Main window unavailable")?
                .current_monitor()
                .map_err(|e| e.to_string())?
                .ok_or("Monitor unavailable")?;
            let size = monitor.size();
            (size.width.max(size.height), size.width.min(size.height))
        } else {
            (16, 9)
        };
        let (w, h, x, y) = center_crop(width, height, rw, rh)
            .ok_or("Could not calculate a crop for this display")?;
        Some(format!("--crop={w}:{h}:{x}:{y}"))
    } else {
        None
    };
    stop_mirror()?;
    tauri::async_runtime::spawn_blocking(move || {
        for _ in 0..100 {
            let cleared = session().lock().map(|slot| slot.is_none()).unwrap_or(false);
            if cleared {
                let actual_size = fit_mode == "actual";
                let mut flags = if old.watch {
                    watch_session_flags(&quality, actual_size, old.virtual_app.as_deref())
                } else {
                    let mut flags = preset_flags(&quality);
                    flags.push(if actual_size {
                        "--render-fit=unscaled".into()
                    } else {
                        "--render-fit=letterbox".into()
                    });
                    flags
                };
                if let Some(crop) = crop {
                    flags.push(crop);
                }
                return launch_mirror(
                    app,
                    serial,
                    flags,
                    MirrorOptions {
                        quality,
                        actual_size,
                        fit_mode,
                        ..old
                    },
                )
                .map(|_| ());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err("The previous mirror did not close. Start it again from the launcher.".into())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// One-click: discover, connect if wireless, then mirror.
#[tauri::command]
pub async fn quick_mirror(app: AppHandle, preset: String) -> Result<String, String> {
    let devices = crate::devices::full_discover(&app);
    if devices.is_empty() {
        return Err("no devices found".into());
    }
    let device = devices
        .iter()
        .find(|d| d.state == "device" && d.source == "adb")
        .or_else(|| devices.iter().find(|d| d.state == "device"))
        .unwrap_or(&devices[0])
        .clone();

    if device.source == "mdns" {
        crate::devices::connect_device(app.clone(), device.ip.clone(), device.port.clone())?;
    } else if device.state != "device" {
        return Err(format!(
            "device {} is {}; unlock the phone and authorize debugging",
            device.serial, device.state
        ));
    }

    start_mirror(app, device.serial.clone(), preset, Some(false))
}

pub fn scrcpy_available(app: &AppHandle) -> bool {
    tool(app, "scrcpy").exists()
}

#[cfg(test)]
mod tests {
    use super::{
        center_crop, overlay_height, overlay_width, parse_display_size, parse_watch_apps,
        playback_fps, valid_package_name, watch_flags, watch_session_flags,
    };

    #[test]
    fn recognizes_playback_samples_without_mistaking_server_logs_for_samples() {
        assert_eq!(playback_fps("INFO: 0 fps"), Some("0 fps"));
        assert_eq!(
            playback_fps("INFO: 41 fps (+7 frames skipped)"),
            Some("41 fps (+7 frames skipped)")
        );
        assert_eq!(playback_fps("INFO: FPS counter started"), None);
        assert_eq!(playback_fps("[server] INFO: 60 fps"), None);
        assert_eq!(playback_fps("INFO: 60 fps target"), None);
    }

    #[test]
    fn reads_inline_and_wrapped_android_app_labels() {
        let output = "scrcpy 5.0.1\n[server] INFO: List of apps:\n * Camera                   com.android.camera\n - Media Player (TV)        org.example.player\n - A long international label (日本語)\n                                  com.example.long_name\n";
        let apps = parse_watch_apps(output).unwrap();
        assert_eq!(apps.len(), 3);
        assert_eq!(apps[1].name, "Media Player (TV)");
        assert_eq!(apps[2].name, "A long international label (日本語)");
        assert_eq!(apps[2].package, "com.example.long_name");
        assert!(parse_watch_apps("ERROR: Device disconnected").is_none());
    }

    #[test]
    fn virtual_watch_starts_the_exact_app_at_1080p() {
        let flags = watch_session_flags("High", false, Some("org.example.player"));
        for flag in [
            "--fullscreen",
            "--render-fit=letterbox",
            "--keep-active",
            "--video-buffer=200",
            "--audio-buffer=200",
            "--new-display=1920x1080/240",
            "--start-app=org.example.player",
        ] {
            assert!(flags.iter().any(|arg| arg == flag));
        }
        assert!(flags.windows(2).any(|pair| pair == ["--max-size", "1920"]));
        assert!(!flags.iter().any(|flag| flag == "--turn-screen-off"));
        assert!(watch_flags(false)
            .iter()
            .all(|arg| !arg.starts_with("--new-display")));
        assert!(valid_package_name("org.example.player"));
        assert!(!valid_package_name("+org.example.player"));
        assert!(!valid_package_name("org..example"));
    }
    #[test]
    fn overlay_sizes_fit_controls() {
        assert_eq!(overlay_width(false), overlay_width(true));
        assert!(overlay_height(true) > overlay_height(false));
    }
    #[test]
    fn center_crop_matches_landscape_ratio_for_phone_and_tablet() {
        assert_eq!(center_crop(1080, 2400, 16, 9), Some((1080, 1920, 0, 240)));
        assert_eq!(center_crop(2400, 1080, 16, 9), Some((1920, 1080, 240, 0)));
        assert_eq!(center_crop(1080, 2400, 16, 10), Some((1080, 1728, 0, 336)));
        assert_eq!(center_crop(0, 2400, 16, 9), None);
    }
    #[test]
    fn display_size_prefers_override_and_rejects_invalid_output() {
        assert_eq!(
            parse_display_size("Physical size: 1080x2400\nOverride size: 720x1600"),
            Some((720, 1600))
        );
        assert_eq!(parse_display_size("not a display size"), None);
    }
    #[test]
    fn watch_profile_preserves_automatic_rotation_and_audio() {
        let flags = watch_flags(false);
        for required in [
            "--fullscreen",
            "--disable-screensaver",
            "--keep-active",
            "--video-buffer=200",
            "--audio-buffer=200",
            "1080",
            "60",
        ] {
            assert!(flags.iter().any(|v| v == required));
        }
        assert!(flags.contains(&"--render-fit=letterbox".to_string()));
        assert!(!flags.iter().any(|flag| flag == "--turn-screen-off"));
        assert!(watch_flags(true).contains(&"--render-fit=unscaled".to_string()));
        assert!(!flags
            .iter()
            .any(|v| v.contains("orientation") || v == "--no-audio"));
        let mirror = super::preset_flags("High");
        assert!(mirror.iter().any(|flag| flag == "--keep-active"));
        assert!(!mirror
            .iter()
            .any(|flag| flag.contains("-buffer") || flag == "--turn-screen-off"));
    }
}
