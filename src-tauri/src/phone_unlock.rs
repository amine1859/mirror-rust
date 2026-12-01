use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use quick_xml::{events::Event, Reader};
use serde::Serialize;
use tauri::{AppHandle, WebviewWindow};
use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
use windows_sys::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
    CRED_TYPE_GENERIC,
};
use zeroize::{Zeroize, Zeroizing};

use crate::devices::android_lock_state;
use crate::tools::{command, run, tool};

static UNLOCK: Mutex<()> = Mutex::new(());
const MANUAL_UNLOCK: &str =
    "Android responded, but Continuum couldn’t recognize an empty PIN keypad. You can unlock on the phone.";
const LOCK_STATE_UNAVAILABLE: &str =
    "Android didn’t report the lock state. Check the phone connection or unlock on the phone.";
const PIN_SCREEN_UNREADABLE: &str =
    "Android didn’t expose a readable keypad. Show the PIN keypad on the phone and check again.";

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
        let mut child = command(&self.adb)
            .args(["-t", &self.transport, "shell"])
            .args(args)
            .stdin(Stdio::null())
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
        let deadline = Instant::now() + Duration::from_secs(8);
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
                return Err(
                    "The Android unlock check timed out. Check the phone connection and try again."
                        .into(),
                );
            }
            std::thread::sleep(Duration::from_millis(50));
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

    fn pin_prompt(&self) -> Result<Option<bool>, String> {
        if self.keyguard()? != Some(true) {
            return Ok(None);
        }
        let dump = self.shell(&["uiautomator", "dump", "/proc/self/fd/1"]);
        match dump {
            Ok(dump) if dump.contains("</hierarchy>") => Ok(android_pin_prompt(&dump)),
            _ => {
                let dump = self
                    .shell(&["-tt", "uiautomator", "dump", "/dev/tty"])
                    .map_err(|_| PIN_SCREEN_UNREADABLE)?;
                if !dump.contains("</hierarchy>") {
                    return Err(PIN_SCREEN_UNREADABLE.into());
                }
                Ok(android_pin_prompt(&dump))
            }
        }
    }

    fn prepare_prompt(&self) -> Result<(), String> {
        if self.screen_awake() != Some(true) {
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
        self.shell(&["wm", "dismiss-keyguard"])?;
        Ok(())
    }

    fn screen_awake(&self) -> Option<bool> {
        self.shell(&["dumpsys", "power"])
            .ok()
            .and_then(|output| android_screen_awake(&output))
    }

    fn confirm_pin_target(&self) -> Result<bool, String> {
        if self.shell(&["am", "get-current-user"])? != self.user {
            return Err(MANUAL_UNLOCK.into());
        }
        if let Some(confirm) = self.pin_prompt()? {
            Ok(confirm)
        } else if self.keyguard()? == Some(true) {
            self.prepare_prompt()?;
            std::thread::sleep(Duration::from_millis(300));
            self.pin_prompt()?.ok_or_else(|| MANUAL_UNLOCK.into())
        } else {
            Err(MANUAL_UNLOCK.into())
        }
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
        if write_result.is_err() || !status.success() {
            return Err("Couldn’t submit the PIN. Unlock on the phone.".into());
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

/// Returns whether a confirmed empty System UI PIN prompt has a submit button.
fn android_pin_prompt(output: &str) -> Option<bool> {
    let start = output.find("<hierarchy")?;
    let end = output.find("</hierarchy>")? + "</hierarchy>".len();
    let mut reader = Reader::from_str(output.get(start..end)?);
    let mut entry = false;
    let mut keypad_entry = false;
    let mut keypad = false;
    let mut confirm = false;
    loop {
        match reader.read_event().ok()? {
            Event::Empty(node) | Event::Start(node) if node.name().as_ref() == "node" => {
                let mut system_ui = false;
                let mut enabled = false;
                let mut focused = false;
                let mut password = false;
                let mut empty = false;
                let mut resource = None;
                let mut password_view = false;
                for attribute in node.attributes() {
                    let attribute = attribute.ok()?;
                    match attribute.key.as_ref() {
                        "package" => system_ui = attribute.value.as_ref() == "com.android.systemui",
                        "resource-id" => resource = Some(attribute.value),
                        "class" => {
                            password_view =
                                attribute.value.as_ref() == "com.android.keyguard.PasswordTextView"
                        }
                        "enabled" => enabled = attribute.value.as_ref() == "true",
                        "focused" => focused = attribute.value.as_ref() == "true",
                        "password" => password = attribute.value.as_ref() == "true",
                        "text" => empty = attribute.value.is_empty(),
                        _ => {}
                    }
                }
                if system_ui && enabled {
                    match resource.as_deref() {
                        Some("com.android.systemui:id/pinEntry") if empty => {
                            entry |= focused && password;
                            keypad_entry |= password_view;
                        }
                        Some("com.android.systemui:id/keyguard_pin_view") => keypad = true,
                        Some("com.android.systemui:id/key_enter") => confirm = true,
                        _ => {}
                    }
                }
            }
            Event::Eof => return (entry || (keypad && keypad_entry)).then_some(confirm),
            _ => {}
        }
    }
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
        let keypad_visible = keypad_visible.unwrap_or(false);
        match phone.keyguard()? {
            Some(false) => return Ok(UnlockState::Ready),
            Some(true) => {}
            None => return Err(LOCK_STATE_UNAVAILABLE.into()),
        }
        if !keypad_visible {
            phone.prepare_prompt()?;
            std::thread::sleep(Duration::from_millis(600));
            if phone.keyguard()? == Some(false) {
                return Ok(UnlockState::Ready);
            }
        }
        let pin = read_pin(&phone.credential)?;
        if phone.shell(&["am", "get-current-user"])? != phone.user {
            return Err(MANUAL_UNLOCK.into());
        }
        let confirm = phone.pin_prompt()?.ok_or(MANUAL_UNLOCK)?;
        let Some(pin) = pin else {
            return Ok(UnlockState::PinRequired);
        };
        if let Err(error) = phone.enter_pin(&pin, confirm) {
            // Disable automatic resubmission after an unsuccessful attempt.
            delete_pin(&phone.credential)?;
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
    use super::{android_pin_prompt, android_screen_awake, transport_for, valid_pin};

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

    const PIN_NODE: &str = "<node package=\"com.android.systemui\" resource-id=\"com.android.systemui:id/pinEntry\" enabled=\"true\" focused=\"true\" password=\"true\" text=\"\"/>";

    #[test]
    fn only_accepts_the_focused_empty_system_pin_input() {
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
            None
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
