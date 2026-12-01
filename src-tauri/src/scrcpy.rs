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
}
static OPTIONS: OnceLock<Mutex<MirrorOptions>> = OnceLock::new();
fn options() -> &'static Mutex<MirrorOptions> {
    OPTIONS.get_or_init(|| {
        Mutex::new(MirrorOptions {
            quality: "High".into(),
            actual_size: false,
            fit_mode: "fit".into(),
            watch: false,
        })
    })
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
    let chosen = PRESETS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(preset))
        .unwrap_or(&PRESETS[1]);

    let mut args = Vec::new();
    if !chosen.resolution.is_empty() {
        args.push("--max-size".into());
        args.push(chosen.resolution.into());
    }
    if !chosen.fps.is_empty() {
        args.push("--max-fps".into());
        args.push(chosen.fps.into());
    }
    args.push("--video-bit-rate".into());
    args.push(chosen.bitrate.into());
    args
}

/// Fullscreen playback with automatic phone orientation and normal audio forwarding.
pub fn watch_flags(actual_size: bool) -> Vec<String> {
    let mut args = preset_flags("High");
    args.extend([
        "--fullscreen".into(),
        "--disable-screensaver".into(),
        if actual_size {
            "--render-fit=unscaled".into()
        } else {
            "--render-fit=letterbox".into()
        },
    ]);
    args
}

/// Start scrcpy detached. Returns immediately so the UI stays responsive.
#[tauri::command]
pub fn start_mirror(app: AppHandle, serial: String, preset: String) -> Result<String, String> {
    launch_mirror(
        app,
        serial,
        preset_flags(&preset),
        &preset,
        false,
        false,
        "fit",
    )
}

#[tauri::command]
pub fn start_watch(app: AppHandle, serial: String, actual_size: bool) -> Result<String, String> {
    launch_mirror(
        app,
        serial,
        watch_flags(actual_size),
        "High",
        true,
        actual_size,
        if actual_size { "actual" } else { "fit" },
    )
}

fn launch_mirror(
    app: AppHandle,
    serial: String,
    flags: Vec<String>,
    preset: &str,
    watch: bool,
    actual_size: bool,
    fit_mode: &str,
) -> Result<String, String> {
    let scrcpy = tool(&app, "scrcpy");
    let mut args: Vec<String> = Vec::new();
    if !serial.is_empty() {
        args.push("-s".into());
        args.push(serial.clone());
    }
    args.extend(flags);

    let mut guard = session().lock().map_err(|_| "session lock failed")?;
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
    *options().lock().map_err(|_| "session lock failed")? = MirrorOptions {
        quality: preset.into(),
        actual_size,
        fit_mode: fit_mode.into(),
        watch,
    };
    let pid = child.id();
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
        let stdout_app = app.clone();
        let stdout_ready = ready.clone();
        let stdout_reader = std::thread::spawn(move || {
            if let Some(stream) = stdout {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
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
                "message": message, "disconnected": disconnected, "serial": serial, "watch": watch,
            }));
            if let Ok(mut serial) = current_serial().lock() {
                serial.clear();
            }
            *slot = None;
        }
    });
    Ok(format!("scrcpy started with {preset} preset (pid {pid})"))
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
            let cleared = current_serial()
                .lock()
                .map(|s| s.is_empty())
                .unwrap_or(false);
            if cleared {
                let mut flags = preset_flags(&quality);
                if old.watch {
                    flags.extend(["--fullscreen".into(), "--disable-screensaver".into()]);
                }
                if let Some(crop) = crop {
                    flags.push(crop);
                }
                let actual_size = fit_mode == "actual";
                flags.push(if actual_size {
                    "--render-fit=unscaled".into()
                } else {
                    "--render-fit=letterbox".into()
                });
                return launch_mirror(
                    app,
                    serial,
                    flags,
                    &quality,
                    old.watch,
                    actual_size,
                    &fit_mode,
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

    start_mirror(app, device.serial.clone(), preset)
}

pub fn scrcpy_available(app: &AppHandle) -> bool {
    tool(app, "scrcpy").exists()
}

#[cfg(test)]
mod tests {
    use super::{center_crop, overlay_height, overlay_width, parse_display_size, watch_flags};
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
        for required in ["--fullscreen", "--disable-screensaver", "1080", "60"] {
            assert!(flags.iter().any(|v| v == required));
        }
        assert!(flags.contains(&"--render-fit=letterbox".to_string()));
        assert!(watch_flags(true).contains(&"--render-fit=unscaled".to_string()));
        assert!(!flags
            .iter()
            .any(|v| v.contains("orientation") || v == "--no-audio"));
    }
}
