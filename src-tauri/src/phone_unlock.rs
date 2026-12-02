use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use quick_xml::{events::Event, Reader};
use serde::Serialize;
use tauri::{AppHandle, WebviewWindow};
use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
use windows_sys::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
    CRED_TYPE_GENERIC,
};
use zeroize::{Zeroize, Zeroizing};

use crate::devices::{android_lock_state, keyguard_delegate_fields};
use crate::tools::{command, run, tool};

static UNLOCK: Mutex<()> = Mutex::new(());
const MANUAL_UNLOCK: &str =
    "Android responded, but Continuum couldn’t recognize an empty PIN keypad. You can unlock on the phone.";
const LOCK_STATE_UNAVAILABLE: &str =
    "Android didn’t report the lock state. Check the phone connection or unlock on the phone.";
const PIN_SCREEN_UNREADABLE: &str =
    "Android didn’t expose a readable keypad. Show the PIN keypad on the phone and check again.";
const PIN_USER_CHANGED: &str = "The active Android user changed. Start mirroring again.";
const PIN_USER_CHANGED_STATUS: i32 = 42;
const ANDROID_SHELL_TIMEOUT: &str =
    "The Android unlock check timed out. Check the phone connection and try again.";
const KEYPAD_PROBE: &[u8] = include_bytes!("../android/keypad-probe.jar");
const RUN_KEYPAD_PROBE: &str = r#"
dir=$(mktemp -d /data/local/tmp/continuum-keypad.XXXXXXXX) || exit 1
trap 'rm -f "$dir/probe.jar"; rmdir "$dir"' EXIT
trap 'exit 1' HUP INT TERM
base64 -d > "$dir/probe.jar" && chmod 400 "$dir/probe.jar" || exit 1
ANDROID_DATA=/data/local/tmp CLASSPATH="/system/framework/android.test.runner.jar:/system/framework/uiautomator.jar:$dir/probe.jar" timeout 3s app_process /system/bin ContinuumKeypadProbe
"#;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnlockState {
    Ready,
    PinRequired,
}

struct Phone {
    adb: PathBuf,
    transport: String,
    credential: Vec<u16>,
    user: String,
}

#[derive(Debug, PartialEq, Eq)]
enum PinScreen {
    Ready,
    Pin {
        confirm: bool,
    },
    PendingPin {
        masked_digits: usize,
    },
    LockScreen {
        width: u32,
        height: u32,
    },
    SystemUi {
        width: u32,
        height: u32,
    },
    KeypadDidNotOpen {
        keyboard_requested: bool,
        swipe_requested: bool,
    },
    KeypadUnverified {
        digits: u32,
        reason: &'static str,
    },
    Other,
}

impl PinScreen {
    fn target(self) -> Result<bool, String> {
        match self {
            Self::Pin { confirm } => Ok(confirm),
            Self::PendingPin { .. } => Err("Clear the digits already entered on the phone, then check again.".into()),
            Self::KeypadUnverified { digits, reason } => Err(format!(
                "Android’s PIN keypad couldn’t be verified ({digits}/10 digit keys, {reason}). Unlock on the phone or show an empty PIN keypad and check again."
            )),
            Self::LockScreen { .. } => {
                Err("Swipe up on the phone to show its PIN keypad, then check again.".into())
            }
            Self::KeypadDidNotOpen { keyboard_requested, swipe_requested } => {
                let keyboard = if keyboard_requested { "sent" } else { "skipped" };
                let swipe = if swipe_requested { "sent" } else { "skipped" };
                Err(format!("The PIN screen didn’t open (keyboard: {keyboard}, swipe: {swipe}). Swipe up on the phone, then check again."))
            }
            _ => Err(MANUAL_UNLOCK.into()),
        }
    }
}

impl Phone {
    fn paired(app: &AppHandle, serial: &str) -> Result<Self, String> {
        let adb = tool(app, "adb");
        let (devices, _, ok) = run(&adb, &["devices", "-l"])?;
        let transport = ok
            .then(|| transport_for(&devices, serial))
            .flatten()
            .ok_or("Choose a connected, authorized phone first.")?
            .to_owned();
        let mut phone = Self {
            adb,
            transport,
            credential: Vec::new(),
            user: String::new(),
        };
        phone.check_transport(serial)?;
        let hardware = phone.shell(&["getprop", "ro.serialno"])?;
        let user = phone.shell(&["am", "get-current-user"])?;
        if hardware.len() < 4
            || hardware.eq_ignore_ascii_case("unknown")
            || !hardware
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            || user.parse::<u32>().is_err()
        {
            return Err("Android didn’t provide a stable phone and user identifier.".into());
        }
        phone.credential = format!("Continuum/phone-pin/{hardware}/{user}")
            .encode_utf16()
            .chain([0])
            .collect();
        phone.user = user;
        Ok(phone)
    }

    fn check_transport(&self, serial: &str) -> Result<(), String> {
        if let Some((_, port)) = serial.rsplit_once(':') {
            let tls = self.shell(&["getprop", "service.adb.tls.port"])?;
            if port != tls || port.parse::<u16>().ok().filter(|p| *p != 0).is_none() {
                return Err(
                    "For PIN entry, use USB or pair through Android Wireless debugging.".into(),
                );
            }
        }
        Ok(())
    }

    fn shell(&self, args: &[&str]) -> Result<String, String> {
        self.shell_with_timeout(args, Duration::from_secs(8))
    }

    fn shell_with_timeout(&self, args: &[&str], timeout: Duration) -> Result<String, String> {
        self.run_shell(args, timeout, None)
    }

    fn run_shell(
        &self,
        args: &[&str],
        timeout: Duration,
        input: Option<&[u8]>,
    ) -> Result<String, String> {
        let mut child = command(&self.adb)
            .args(["-t", &self.transport, "shell"])
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Couldn’t connect to Android for the unlock check.")?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or("Couldn’t read the Android response.")?;
        let (send_output, output) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut result = String::new();
            let _ = send_output.send(stdout.read_to_string(&mut result).map(|_| result));
        });
        if let Some(input) = input {
            let written = child
                .stdin
                .take()
                .is_some_and(|mut stdin| stdin.write_all(input).is_ok());
            if !written {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PIN_SCREEN_UNREADABLE.into());
            }
        }
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|_| "Couldn’t check the Android connection.")?
            {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ANDROID_SHELL_TIMEOUT.into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if !status.success() {
            return Err("The phone didn’t respond to the unlock request.".into());
        }
        output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
            .and_then(Result::ok)
            .map(|value| value.trim().to_owned())
            .ok_or_else(|| "Couldn’t read the Android response.".into())
    }

    fn keyguard(&self) -> Result<Option<bool>, String> {
        android_lock_state(|args| self.shell(args))
    }

    fn pin_screen(&self) -> Result<PinScreen, String> {
        match self.keyguard()? {
            Some(false) => return Ok(PinScreen::Ready),
            Some(true) => {}
            None => return Err(LOCK_STATE_UNAVAILABLE.into()),
        }
        // Android's stock dump waits for UI idle. Read the same keypad metadata immediately.
        let deadline = Instant::now() + Duration::from_millis(6500);
        let payload = STANDARD.encode(KEYPAD_PROBE);
        if let Ok(dump) = self.run_shell(
            &["-T", RUN_KEYPAD_PROBE],
            Duration::from_millis(3500),
            Some(payload.as_bytes()),
        ) {
            if let Some(screen) = android_pin_screen(&dump) {
                return Ok(screen);
            }
        }
        // On Pixel, streaming through a terminal returns XML while /proc/self/fd/1 can
        // spend seconds dumping without returning the hierarchy to the ADB client.
        match self.shell_with_timeout(
            &["-tt", "uiautomator", "dump", "/dev/tty"],
            deadline.saturating_duration_since(Instant::now()),
        ) {
            Ok(dump) => {
                if let Some(screen) = android_pin_screen(&dump) {
                    return Ok(screen);
                }
            }
            Err(error) if error == ANDROID_SHELL_TIMEOUT => {
                return Err(PIN_SCREEN_UNREADABLE.into())
            }
            Err(_) => {}
        }
        let dump = self
            .shell_with_timeout(
                &["uiautomator", "dump", "/proc/self/fd/1"],
                Duration::from_secs(3).min(deadline.saturating_duration_since(Instant::now())),
            )
            .map_err(|_| PIN_SCREEN_UNREADABLE)?;
        android_pin_screen(&dump).ok_or_else(|| PIN_SCREEN_UNREADABLE.into())
    }

    fn wake_screen(&self) -> Result<bool, String> {
        let was_awake = self.screen_awake();
        if was_awake != Some(true) {
            self.shell(&["input", "keyevent", "KEYCODE_WAKEUP"])?;
            std::thread::sleep(Duration::from_millis(500));
            if self.screen_awake() == Some(false) {
                // Some devices ignore WAKEUP. Use POWER only when the device reports it is still asleep.
                self.shell(&["input", "keyevent", "KEYCODE_POWER"])?;
                std::thread::sleep(Duration::from_millis(500));
                if self.screen_awake() == Some(false) {
                    return Err(
                        "Android still reports the phone screen is off. Wake the phone and retry."
                            .into(),
                    );
                }
            }
        }
        Ok(was_awake != Some(true))
    }

    fn open_pin_screen(&self) -> Result<PinScreen, String> {
        let woke_screen = self.wake_screen()?;
        let mut keyboard_requested = woke_screen && self.request_keypad_after_wake()?;
        let mut swipe_requested = false;
        if let Ok(mut screen) = self.pin_screen() {
            if !keyboard_requested && self.lock_screen_size(&screen)?.is_some() {
                keyboard_requested = self.request_keypad().is_ok();
                if keyboard_requested {
                    screen = self.pin_screen()?;
                }
            }
            if let Some(after) = self.swipe_lock_screen(&screen)? {
                swipe_requested = true;
                screen = after;
            }
            if !needs_keypad_navigation(&screen) {
                return Ok(screen);
            }
        }
        if self.screen_awake() == Some(false) && self.keyguard()? == Some(true) {
            self.wake_screen()?;
            keyboard_requested |= self.request_keypad_after_wake()?;
            if let Ok(screen) = self.pin_screen() {
                if !needs_keypad_navigation(&screen) {
                    return Ok(screen);
                }
            }
        }
        self.shell(&["wm", "dismiss-keyguard"])?;
        std::thread::sleep(Duration::from_millis(600));
        let mut screen = match self.pin_screen() {
            Err(error) if error == PIN_SCREEN_UNREADABLE => {
                return Ok(PinScreen::KeypadDidNotOpen {
                    keyboard_requested,
                    swipe_requested,
                });
            }
            result => result?,
        };
        if !swipe_requested {
            if let Some(after) = self.swipe_lock_screen(&screen)? {
                swipe_requested = true;
                screen = after;
            }
        }
        if needs_keypad_navigation(&screen) {
            return Ok(PinScreen::KeypadDidNotOpen {
                keyboard_requested,
                swipe_requested,
            });
        }
        Ok(screen)
    }

    fn request_keypad_after_wake(&self) -> Result<bool, String> {
        // System UI can receive a keyboard request before its accessibility tree settles.
        for attempt in 0..4 {
            let Ok(policy) = self.shell(&["dumpsys", "window", "policy"]) else {
                break;
            };
            if keyguard_ready_for_input(&policy) {
                if self.keyguard()? == Some(true) {
                    return Ok(self.request_keypad().is_ok());
                }
                return Ok(false);
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        let focus = self.shell(&["dumpsys", "window", "displays"]);
        if focus.is_ok_and(|windows| focused_notification_shade(&windows))
            && self.screen_awake() == Some(true)
            && self.keyguard()? == Some(true)
        {
            return Ok(self.request_keypad().is_ok());
        }
        Ok(false)
    }

    fn request_keypad(&self) -> Result<(), String> {
        // Android's lock screen treats Space as a confirmation key to reveal its keypad.
        self.shell(&["input", "keyboard", "-d", "0", "keyevent", "KEYCODE_SPACE"])?;
        Ok(())
    }

    fn lock_screen_size(&self, screen: &PinScreen) -> Result<Option<(u32, u32)>, String> {
        let (width, height) = match *screen {
            PinScreen::LockScreen { width, height } => (width, height),
            PinScreen::SystemUi { width, height }
                if self
                    .shell(&["dumpsys", "window", "displays"])
                    .is_ok_and(|windows| focused_notification_shade(&windows)) =>
            {
                (width, height)
            }
            _ => return Ok(None),
        };
        if self.keyguard()? != Some(true) || self.screen_awake() != Some(true) {
            return Ok(None);
        }
        let size = self
            .shell(&["dumpsys", "window", "displays"])
            .ok()
            .and_then(|windows| default_display_size(&windows))
            .unwrap_or((width, height));
        Ok(Some(size))
    }

    fn swipe_lock_screen(&self, screen: &PinScreen) -> Result<Option<PinScreen>, String> {
        let Some((width, height)) = self.lock_screen_size(screen)? else {
            return Ok(None);
        };
        let x = (width / 2).to_string();
        let bottom = (height * 94 / 100).to_string();
        let top = (height / 4).to_string();
        self.shell(&[
            "input",
            "touchscreen",
            "-d",
            "0",
            "swipe",
            &x,
            &bottom,
            &x,
            &top,
            "300",
        ])?;
        Ok(Some(self.pin_screen()?))
    }

    fn screen_awake(&self) -> Option<bool> {
        self.shell(&["dumpsys", "power"])
            .ok()
            .and_then(|output| android_screen_awake(&output))
    }

    fn confirm_pin_target(&self) -> Result<bool, String> {
        let mut screen = self.pin_screen()?;
        if matches!(
            screen,
            PinScreen::LockScreen { .. } | PinScreen::SystemUi { .. }
        ) {
            screen = self.open_pin_screen()?;
        }
        screen.target()
    }

    fn enter_pin(&self, pin: &[u8], confirm: bool) -> Result<(), String> {
        // Send input to this ADB transport. The PIN stays out of Windows process arguments and logs.
        let mut child = command(&self.adb)
            .args(["-t", self.transport.as_str(), "shell", "-T", "sh"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Couldn’t start Android PIN entry.")?;
        let write_result = (|| -> io::Result<()> {
            let mut input = child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("missing adb input"))?;
            writeln!(
                input,
                "[ \"$(am get-current-user)\" = '{}' ] || exit {PIN_USER_CHANGED_STATUS}",
                self.user
            )?;
            write!(input, "input keyevent")?;
            for &digit in pin {
                write!(input, " {}", digit - b'0' + 7)?;
            }
            if confirm {
                write!(input, " KEYCODE_ENTER")?;
            }
            writeln!(input)
        })();
        let status = child
            .wait()
            .map_err(|_| "Couldn’t complete Android PIN entry.")?;
        if status.code() == Some(PIN_USER_CHANGED_STATUS) {
            return Err(PIN_USER_CHANGED.into());
        }
        if write_result.is_err() || !status.success() {
            return Err("Couldn’t submit the PIN. Unlock on the phone.".into());
        }
        if !confirm {
            // PINs configured to auto-confirm should finish before asking the keypad to submit.
            std::thread::sleep(Duration::from_millis(550));
            match self.pin_screen()? {
                PinScreen::Ready => return Ok(()),
                PinScreen::PendingPin { masked_digits } if masked_digits == pin.len() => {
                    if self.shell(&["am", "get-current-user"])? == self.user
                        && self.keyguard()? == Some(true)
                    {
                        self.shell(&["input", "keyevent", "KEYCODE_ENTER"])?;
                    }
                }
                _ => {}
            }
        }
        for _ in 0..10 {
            if self.keyguard()? == Some(false) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Err("Android didn’t unlock. Check the phone before trying again.".into())
    }
}

fn transport_for<'a>(devices: &'a str, serial: &str) -> Option<&'a str> {
    devices.lines().find_map(|entry| {
        let mut fields = entry.split_whitespace();
        if fields.next()? != serial || fields.next()? != "device" {
            return None;
        }
        fields
            .find_map(|field| field.strip_prefix("transport_id:"))
            .filter(|id| id.parse::<u64>().is_ok_and(|id| id != 0))
    })
}

fn valid_pin(pin: &[u8]) -> bool {
    (4..=16).contains(&pin.len()) && pin.iter().all(u8::is_ascii_digit)
}

fn android_screen_awake(power: &str) -> Option<bool> {
    let mut wakefulness = None;
    for line in power.lines().map(str::trim) {
        match line {
            "Display Power: state=ON" => return Some(true),
            "Display Power: state=OFF"
            | "Display Power: state=DOZE"
            | "Display Power: state=DOZE_SUSPEND" => return Some(false),
            "mWakefulness=Awake" => wakefulness = Some(true),
            "mWakefulness=Asleep" | "mWakefulness=Dozing" => wakefulness = Some(false),
            _ => {}
        }
    }
    wakefulness
}

fn display_bounds(bounds: &str) -> Option<(u32, u32)> {
    let size = bounds.strip_prefix("[0,0][")?;
    let (width, height) = size.strip_suffix(']')?.split_once(',')?;
    let (width, height) = (width.parse::<u32>().ok()?, height.parse::<u32>().ok()?);
    ((240..=16384).contains(&width) && (240..=16384).contains(&height)).then_some((width, height))
}

fn default_display_size(windows: &str) -> Option<(u32, u32)> {
    // Window Manager reports the actual dimensions after rotation and size overrides.
    let mut displays = windows.lines().map(str::trim);
    displays.find(|line| {
        matches!(
            *line,
            "Display: mDisplayId=0" | "Display: mDisplayId=0 (organized)"
        )
    })?;
    let size = displays
        .take_while(|line| !line.starts_with("Display: mDisplayId="))
        .flat_map(str::split_whitespace)
        .find_map(|field| field.strip_prefix("cur="))?;
    let (width, height) = size.split_once('x')?;
    let (width, height) = (width.parse::<u32>().ok()?, height.parse::<u32>().ok()?);
    ((240..=16384).contains(&width) && (240..=16384).contains(&height)).then_some((width, height))
}

fn needs_keypad_navigation(screen: &PinScreen) -> bool {
    matches!(
        screen,
        PinScreen::Other | PinScreen::SystemUi { .. } | PinScreen::LockScreen { .. }
    )
}

fn keyguard_ready_for_input(policy: &str) -> bool {
    let mut showing = false;
    let mut unobstructed = false;
    let mut secure = false;
    let mut screen_on = false;
    for field in keyguard_delegate_fields(policy) {
        match field {
            "showing=true" => showing = true,
            "occluded=false" => unobstructed = true,
            "secure=true" => secure = true,
            "screenState=SCREEN_STATE_ON" => screen_on = true,
            "dreaming=true" => return false,
            _ => {}
        }
    }
    showing && unobstructed && secure && screen_on
}

fn focused_notification_shade(windows: &str) -> bool {
    windows.lines().any(|line| {
        line.trim()
            .strip_prefix("mCurrentFocus=Window{")
            .is_some_and(|focus| focus.ends_with(" NotificationShade}"))
    })
}

/// Inspect Android's accessibility metadata without returning any screen text.
fn android_pin_screen(output: &str) -> Option<PinScreen> {
    let start = output.find("<hierarchy")?;
    let end = output.rfind("</hierarchy>")? + "</hierarchy>".len();
    let mut reader = Reader::from_str(output.get(start..end)?);
    let mut field_count = 0u32;
    let mut field_enabled = false;
    let mut pin_field = false;
    let mut field_text = None;
    let mut keypad = false;
    let mut digits = 0u16;
    let mut confirm = false;
    let mut lock_screen = false;
    let mut other_auth = false;
    let mut first_node = true;
    let mut root_size = None;
    loop {
        match reader.read_event().ok()? {
            Event::Empty(node) | Event::Start(node) if node.name().as_ref() == "node" => {
                let mut system_ui = false;
                let mut enabled = false;
                let mut password = false;
                let mut text = None;
                let mut resource = None;
                let mut bounds = None;
                let mut pin_field_class = false;
                for attribute in node.attributes() {
                    let attribute = attribute.ok()?;
                    match attribute.key.as_ref() {
                        "package" => system_ui = attribute.value.as_ref() == "com.android.systemui",
                        "resource-id" => resource = Some(attribute.value),
                        "class" => {
                            pin_field_class = matches!(
                                attribute.value.as_ref(),
                                "com.android.keyguard.PasswordTextView" | "android.widget.EditText"
                            );
                        }
                        "enabled" => enabled = attribute.value.as_ref() == "true",
                        "password" => password = attribute.value.as_ref() == "true",
                        "text" => {
                            let value = attribute.value.as_ref();
                            text = Some(if value.chars().all(|c| c == '•') {
                                Some(value.chars().count())
                            } else {
                                None
                            });
                        }
                        "bounds" if first_node => bounds = display_bounds(&attribute.value),
                        _ => {}
                    }
                }
                if first_node && system_ui {
                    root_size = bounds;
                }
                first_node = false;
                if !system_ui {
                    continue;
                }
                let Some(id) = resource
                    .as_deref()
                    .and_then(|id| id.strip_prefix("com.android.systemui:id/"))
                else {
                    continue;
                };
                match id.as_bytes() {
                    b"pinEntry" => {
                        field_count += 1;
                        field_enabled = enabled;
                        pin_field = password || pin_field_class;
                        field_text = text;
                    }
                    b"keyguard_pin_view" => keypad = true,
                    b"key_enter" => confirm |= enabled,
                    b"simPinEntry"
                    | b"pukEntry"
                    | b"keyguard_sim_pin_view"
                    | b"keyguard_sim_puk_view"
                    | b"keyguard_pattern_view"
                    | b"keyguard_password_view" => other_auth = true,
                    b"lock_icon_view"
                    | b"keyguard_indication_area"
                    | b"alternate_bouncer_scrim"
                    | b"alternate_bouncer_message_area"
                    | b"alternate_bouncer_view" => {
                        lock_screen = true;
                    }
                    [b'k', b'e', b'y', digit @ b'0'..=b'9'] if enabled => {
                        digits |= 1 << (digit - b'0');
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if other_auth {
        return Some(PinScreen::Other);
    }
    let digit_count = digits.count_ones();
    if field_count > 0 || keypad || digit_count != 0 {
        // AOSP's device-PIN field has a distinct resource ID from the SIM PIN and PUK fields.
        let reason = match (field_count, field_enabled, pin_field, field_text) {
            (0, _, _, _) => "PIN field hidden",
            (2.., _, _, _) => "multiple PIN fields",
            (_, false, _, _) => "PIN field disabled",
            (_, _, false, _) => "PIN field type unrecognized",
            (_, _, _, None) => "Android omitted PIN field state",
            (_, _, _, Some(None)) => "PIN field is not empty",
            (_, _, _, Some(Some(0))) => return Some(PinScreen::Pin { confirm }),
            (_, _, _, Some(Some(masked_digits))) => {
                return Some(PinScreen::PendingPin { masked_digits })
            }
        };
        return Some(PinScreen::KeypadUnverified {
            digits: digit_count,
            reason,
        });
    }
    if let Some((width, height)) = root_size {
        return Some(if lock_screen {
            PinScreen::LockScreen { width, height }
        } else {
            PinScreen::SystemUi { width, height }
        });
    }
    Some(PinScreen::Other)
}

#[cfg(test)]
fn android_pin_prompt(output: &str) -> Option<bool> {
    android_pin_screen(output)?.target().ok()
}

fn read_pin(target: &[u16]) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    let mut raw = std::ptr::null_mut();
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
        return if io::Error::last_os_error().raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
            Ok(None)
        } else {
            Err("Couldn’t read the PIN from Windows Credential Manager.".into())
        };
    }
    // CredReadW returns one owned allocation, including its credential blob.
    let pin = unsafe {
        let item = &*raw;
        let value = if item.CredentialBlob.is_null() || item.CredentialBlobSize == 0 {
            None
        } else {
            let blob = std::slice::from_raw_parts_mut(
                item.CredentialBlob,
                item.CredentialBlobSize as usize,
            );
            let value = valid_pin(blob).then(|| Zeroizing::new(blob.to_vec()));
            blob.zeroize();
            value
        };
        CredFree(raw.cast());
        value
    };
    Ok(pin)
}

fn save_pin(target: &mut [u16], pin: &mut [u8]) -> Result<(), String> {
    let item = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: pin.len() as u32,
        CredentialBlob: pin.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    if unsafe { CredWriteW(&item, 0) } == 0 {
        return Err("Windows couldn’t save the PIN.".into());
    }
    Ok(())
}

fn delete_pin(target: &[u16]) -> Result<(), String> {
    if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0
        && io::Error::last_os_error().raw_os_error() != Some(ERROR_NOT_FOUND as i32)
    {
        return Err("Windows couldn’t remove the saved PIN.".into());
    }
    Ok(())
}

async fn with_phone_unlock<T: Send + 'static>(
    app: AppHandle,
    window: WebviewWindow,
    serial: String,
    action: impl FnOnce(Phone) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    if window.label() != "main" {
        return Err("Open Continuum to manage phone unlock.".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = UNLOCK
            .try_lock()
            .map_err(|_| "An unlock check is already running.")?;
        action(Phone::paired(&app, &serial)?)
    })
    .await
    .map_err(|_| "The phone unlock check couldn’t finish.".to_string())?
}

#[tauri::command]
pub async fn prepare_phone_unlock(
    app: AppHandle,
    window: WebviewWindow,
    serial: String,
    keypad_visible: Option<bool>,
) -> Result<UnlockState, String> {
    with_phone_unlock(app, window, serial, move |phone| {
        let pin = read_pin(&phone.credential);
        let screen = if keypad_visible.unwrap_or(false) {
            phone.pin_screen()?
        } else {
            match phone.keyguard()? {
                Some(false) => return Ok(UnlockState::Ready),
                Some(true) => phone.open_pin_screen()?,
                None => return Err(LOCK_STATE_UNAVAILABLE.into()),
            }
        };
        if screen == PinScreen::Ready {
            return Ok(UnlockState::Ready);
        }
        let confirm = screen.target()?;
        let Some(pin) = pin? else {
            return Ok(UnlockState::PinRequired);
        };
        if let Err(error) = phone.enter_pin(&pin, confirm) {
            // Disable automatic resubmission after an unsuccessful attempt.
            if error != PIN_USER_CHANGED {
                delete_pin(&phone.credential)?;
            }
            return Err(error);
        }
        Ok(UnlockState::Ready)
    })
    .await
}

#[tauri::command]
pub async fn submit_phone_pin(
    app: AppHandle,
    window: WebviewWindow,
    serial: String,
    pin: String,
    remember: bool,
) -> Result<(), String> {
    let mut pin = Zeroizing::new(pin.into_bytes());
    if !valid_pin(&pin) {
        return Err("Enter a 4–16 digit Android PIN.".into());
    }
    with_phone_unlock(app, window, serial, move |mut phone| {
        let confirm = phone.confirm_pin_target()?;
        phone.enter_pin(&pin, confirm)?;
        if remember {
            save_pin(&mut phone.credential, &mut pin)?;
        }
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn save_phone_pin(
    app: AppHandle,
    window: WebviewWindow,
    serial: String,
    pin: String,
) -> Result<(), String> {
    let mut pin = Zeroizing::new(pin.into_bytes());
    if !valid_pin(&pin) {
        return Err("Enter a 4–16 digit Android PIN.".into());
    }
    with_phone_unlock(app, window, serial, move |mut phone| {
        save_pin(&mut phone.credential, &mut pin)
    })
    .await
}

#[tauri::command]
pub async fn forget_phone_pin(
    app: AppHandle,
    window: WebviewWindow,
    serial: String,
) -> Result<(), String> {
    with_phone_unlock(app, window, serial, |phone| delete_pin(&phone.credential)).await
}

#[cfg(test)]
mod tests {
    use super::{
        android_pin_prompt, android_pin_screen, android_screen_awake, default_display_size,
        focused_notification_shade, keyguard_ready_for_input, needs_keypad_navigation,
        transport_for, valid_pin, PinScreen,
    };

    #[test]
    fn display_state_takes_precedence_over_wakefulness() {
        assert_eq!(
            android_screen_awake("mWakefulness=Awake\n Display Power: state=OFF"),
            Some(false)
        );
        assert_eq!(
            android_screen_awake("mWakefulness=Asleep\n Display Power: state=ON"),
            Some(true)
        );
        assert_eq!(android_screen_awake("mWakefulness=Dozing"), Some(false));
        assert_eq!(android_screen_awake("Permission Denial"), None);
    }

    #[test]
    fn waits_for_the_visible_secure_lock_screen_to_finish_waking() {
        let policy = "  KeyguardServiceDelegate\n   showing=true\n   occluded=false\n   secure=true\n   dreaming=false\n   screenState=SCREEN_STATE_ON\n  Other policy:\n   showing=false";
        assert!(keyguard_ready_for_input(policy));
        for (field, changed) in [
            ("showing=true", "showing=false"),
            ("occluded=false", "occluded=true"),
            ("secure=true", "secure=false"),
            ("dreaming=false", "dreaming=true"),
            ("SCREEN_STATE_ON", "SCREEN_STATE_TURNING_ON"),
        ] {
            assert!(
                !keyguard_ready_for_input(&policy.replace(field, changed)),
                "{changed}"
            );
        }
        assert!(!keyguard_ready_for_input(
            &policy.replace("   screenState", "  screenState")
        ));
    }

    #[test]
    fn stops_keypad_navigation_once_android_exposes_the_pin_field() {
        assert!(needs_keypad_navigation(&PinScreen::LockScreen {
            width: 1080,
            height: 2400
        }));
        assert!(!needs_keypad_navigation(&PinScreen::Pin { confirm: true }));
        assert!(!needs_keypad_navigation(&PinScreen::PendingPin {
            masked_digits: 4
        }));
        assert!(!needs_keypad_navigation(&PinScreen::KeypadUnverified {
            digits: 0,
            reason: "PIN field disabled"
        }));
        assert!(!needs_keypad_navigation(&PinScreen::Ready));
    }

    #[test]
    fn uses_current_logical_size_of_the_physical_display_for_the_swipe() {
        let displays = "  Display: mDisplayId=5\n  init=1920x1080 cur=1920x1080\n  Display: mDisplayId=0 (organized)\n  init=1080x2400 base=864x1920 cur=1920x864 app=1920x820";
        assert_eq!(default_display_size(displays), Some((1920, 864)));
        assert_eq!(
            default_display_size(&displays.replace("mDisplayId=0", "mDisplayId=2")),
            None
        );
        assert_eq!(
            default_display_size("Display: mDisplayId=0\nDisplay: mDisplayId=1\n  cur=1080x2400"),
            None
        );
    }

    const PIN_NODE: &str = "<node package=\"com.android.systemui\" resource-id=\"com.android.systemui:id/pinEntry\" enabled=\"true\" focused=\"true\" password=\"true\" text=\"\"/>";

    #[test]
    fn only_accepts_an_empty_system_pin_input_with_a_recognized_type() {
        let dump = |node: &str| format!("<?xml version=\"1.0\"?><hierarchy>{node}</hierarchy>");
        assert_eq!(android_pin_prompt(&dump(PIN_NODE)), Some(false));
        let with_enter = format!("{PIN_NODE}<node package=\"com.android.systemui\" resource-id=\"com.android.systemui:id/key_enter\" enabled=\"true\"/>");
        assert_eq!(android_pin_prompt(&dump(&with_enter)), Some(true));
        assert_eq!(
            android_pin_prompt(&dump(
                &PIN_NODE.replace("password=\"true\"", "password=\"false\"")
            )),
            None
        );
        assert_eq!(
            android_pin_prompt(&dump(
                &PIN_NODE.replace("package=\"com.android.systemui\"", "package=\"other.app\"")
            )),
            None
        );
        assert_eq!(
            android_pin_prompt(&dump(&PIN_NODE.replace("text=\"\"", "text=\"•\""))),
            None
        );
        assert_eq!(
            android_pin_prompt(&dump(
                &PIN_NODE.replace("focused=\"true\"", "focused=\"false\"")
            )),
            Some(false)
        );
        assert_eq!(
            android_pin_prompt(&dump(&format!("{PIN_NODE}{PIN_NODE}"))),
            None
        );
    }

    #[test]
    fn verifies_the_system_pin_keypad_when_the_text_view_has_no_accessibility_focus() {
        let keypad = "<node package=\"com.android.systemui\" resource-id=\"com.android.systemui:id/keyguard_pin_view\" enabled=\"true\"/>";
        let field = "<node package=\"com.android.systemui\" resource-id=\"com.android.systemui:id/pinEntry\" class=\"com.android.keyguard.PasswordTextView\" enabled=\"true\" focused=\"false\" password=\"false\" text=\"\"/>";
        assert_eq!(
            android_pin_prompt(&format!("<hierarchy>{keypad}{field}</hierarchy>")),
            Some(false)
        );
        assert_eq!(
            android_pin_prompt(&format!("<hierarchy>{field}</hierarchy>")),
            Some(false)
        );
        assert_eq!(
            android_pin_prompt(&format!(
                "<hierarchy>{keypad}{}</hierarchy>",
                field.replace("text=\"\"", "text=\"•\"")
            )),
            None
        );
    }

    #[test]
    fn verifies_android_edit_text_with_keypad_even_if_the_field_lacks_focus() {
        let field = PIN_NODE.replace(
            "focused=\"true\"",
            "focused=\"false\" class=\"android.widget.EditText\"",
        );
        let keys = (0..10).map(|digit| format!(
            r#"<node package="com.android.systemui" resource-id="com.android.systemui:id/key{digit}" enabled="true"/>"#,
        )).collect::<String>();
        let dump = |entry: &str| format!("<hierarchy>{entry}{keys}</hierarchy>");
        assert_eq!(android_pin_prompt(&dump(&field)), Some(false));
        assert_eq!(
            android_pin_prompt(&dump(&field.replace("text=\"\"", ""))),
            None
        );
        assert_eq!(
            android_pin_prompt(&dump(&field.replace("text=\"\"", "text=\"•\""))),
            None
        );
        assert_eq!(
            android_pin_prompt(&dump(
                &field.replace("enabled=\"true\"", "enabled=\"false\"")
            )),
            None
        );
        assert_eq!(
            android_pin_screen(&dump("")),
            Some(PinScreen::KeypadUnverified {
                digits: 10,
                reason: "PIN field hidden",
            })
        );
        let sim = r#"<node package="com.android.systemui" resource-id="com.android.systemui:id/simPinEntry"/>"#;
        assert_eq!(
            android_pin_screen(&dump(&format!("{field}{sim}"))),
            Some(PinScreen::Other)
        );
    }

    #[test]
    fn recognizes_a_pixel_pin_field_when_android_omits_keypad_buttons() {
        let field = r#"<node package="com.android.systemui" resource-id="com.android.systemui:id/pinEntry" class="android.widget.EditText" enabled="true" focused="false" password="false" text=""/>"#;
        let screen = |node: &str| android_pin_screen(&format!("<hierarchy>{node}</hierarchy>"));
        assert_eq!(screen(field), Some(PinScreen::Pin { confirm: false }));
        assert_eq!(
            screen(&field.replace("text=\"\"", "text=\"••••\"")),
            Some(PinScreen::PendingPin { masked_digits: 4 })
        );
        assert_eq!(
            screen(&field.replace("text=\"\"", "")),
            Some(PinScreen::KeypadUnverified {
                digits: 0,
                reason: "Android omitted PIN field state"
            })
        );
    }

    #[test]
    fn detects_notification_shade_only_when_it_has_window_focus() {
        let focused = "mCurrentFocus=Window{abcd u0 NotificationShade}";
        assert!(focused_notification_shade(focused));
        assert!(!focused_notification_shade(
            "mCurrentFocus=Window{abcd u0 app/.NotificationShade}"
        ));
        assert!(!focused_notification_shade(
            "Window #1 Window{abcd u0 NotificationShade}"
        ));
        let sparse = r#"<hierarchy><node package="com.android.systemui" bounds="[0,0][1080,2400]"/></hierarchy>"#;
        assert_eq!(
            android_pin_screen(sparse),
            Some(PinScreen::SystemUi {
                width: 1080,
                height: 2400
            })
        );
    }

    #[test]
    fn identifies_the_foreground_fingerprint_screen_for_the_upward_swipe() {
        let alternate = r#"<hierarchy><node package="com.android.systemui" bounds="[0,0][1080,2400]"><node package="com.android.systemui" resource-id="com.android.systemui:id/alternate_bouncer_message_area"/></node></hierarchy>"#;
        assert_eq!(
            android_pin_screen(alternate),
            Some(PinScreen::LockScreen {
                width: 1080,
                height: 2400
            })
        );
        assert_eq!(
            android_pin_screen(&alternate.replacen(
                "package=\"com.android.systemui\"",
                "package=\"other.app\"",
                1
            )),
            Some(PinScreen::Other)
        );
        assert_eq!(
            android_pin_screen(&alternate.replace("[0,0][1080,2400]", "[9,20][1080,2400]")),
            Some(PinScreen::Other)
        );
        assert_eq!(
            android_pin_screen(&alternate.replace(
                "</node></hierarchy>",
                &format!("{PIN_NODE}</node></hierarchy>")
            )),
            Some(PinScreen::Pin { confirm: false })
        );
    }

    #[test]
    fn only_selects_the_requested_authorized_transport_and_numeric_pin() {
        let devices = "phone-a device transport_id:3\nphone-b unauthorized transport_id:4\nphone-c device transport_id:bad";
        assert_eq!(transport_for(devices, "phone-a"), Some("3"));
        assert_eq!(transport_for(devices, "phone-b"), None);
        assert_eq!(transport_for(devices, "phone-c"), None);
        assert_eq!(transport_for(devices, "phone"), None);
        assert!(valid_pin(b"0123"));
        assert!(!valid_pin(b"12;3"));
        assert!(!valid_pin(b"123"));
    }

    #[test]
    #[ignore = "writes a temporary dummy entry to Windows Credential Manager"]
    fn saves_reads_and_forgets_a_dummy_pin() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut target: Vec<u16> = format!("Continuum/self-test/{}/{stamp}", std::process::id())
            .encode_utf16()
            .chain([0])
            .collect();
        let mut dummy = *b"0246";
        super::save_pin(&mut target, &mut dummy).unwrap();
        let saved = super::read_pin(&target);
        super::delete_pin(&target).unwrap();
        assert_eq!(saved.unwrap().unwrap().as_slice(), dummy);
        assert!(super::read_pin(&target).unwrap().is_none());
    }
}
