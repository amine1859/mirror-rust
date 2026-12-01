use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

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
    "Show the empty PIN keypad on your phone, then check again. You can also unlock on your phone.";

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
        let mut command = vec!["-t", &self.transport, "shell"];
        command.extend_from_slice(args);
        let (out, _, ok) = run(&self.adb, &command)?;
        ok.then_some(out)
            .ok_or_else(|| "The phone didn’t respond to the unlock request.".into())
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
            _ => self
                .shell(&["-tt", "uiautomator", "dump", "/dev/tty"])
                .map(|dump| android_pin_prompt(&dump)),
        }
    }

    fn prepare_prompt(&self) -> Result<(), String> {
        self.shell(&["input", "keyevent", "KEYCODE_WAKEUP"])?;
        self.shell(&["wm", "dismiss-keyguard"])?;
        Ok(())
    }

    fn enter_pin(&self, pin: &[u8]) -> Result<(), String> {
        if self.shell(&["am", "get-current-user"])? != self.user {
            return Err(MANUAL_UNLOCK.into());
        }
        let confirm = if let Some(confirm) = self.pin_prompt()? {
            confirm
        } else if self.keyguard()? == Some(true) {
            self.prepare_prompt()?;
            std::thread::sleep(Duration::from_millis(300));
            self.pin_prompt()?.ok_or(MANUAL_UNLOCK)?
        } else {
            return Err(MANUAL_UNLOCK.into());
        };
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
        return Err("Phone unlocked, but Windows couldn’t save the PIN.".into());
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
) -> Result<UnlockState, String> {
    with_phone_unlock(app, window, serial, |phone| {
        match phone.keyguard()? {
            Some(false) => return Ok(UnlockState::Ready),
            Some(true) => {}
            None => return Err(MANUAL_UNLOCK.into()),
        }
        phone.prepare_prompt()?;
        let mut prompt = None;
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(300));
            if phone.keyguard()? == Some(false) {
                return Ok(UnlockState::Ready);
            }
            prompt = phone.pin_prompt()?;
            if prompt.is_some() {
                break;
            }
        }
        prompt.ok_or(MANUAL_UNLOCK)?;
        let Some(pin) = read_pin(&phone.credential)? else {
            return Ok(UnlockState::PinRequired);
        };
        if let Err(error) = phone.enter_pin(&pin) {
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
        phone.enter_pin(&pin)?;
        if remember {
            save_pin(&mut phone.credential, &mut pin)?;
        }
        Ok(())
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
    use super::{android_pin_prompt, transport_for, valid_pin};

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
