use tauri::WebviewWindow;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VK_CONTROL, VK_LMENU, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
        IsIconic, IsWindowVisible, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE,
        SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
    },
};

pub fn blank_phone_display(pid: u32) -> bool {
    const O: u16 = b'O' as u16;
    let input = |key, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let release = [input(O, KEYEVENTF_KEYUP), input(VK_LMENU, KEYEVENTF_KEYUP)];
    let keys = [input(VK_LMENU, 0), input(O, 0), release[0], release[1]];
    let size = std::mem::size_of::<INPUT>() as i32;
    let mut owner = 0;
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.is_null() || IsWindowVisible(foreground) == 0 {
            return false;
        }
        GetWindowThreadProcessId(foreground, &mut owner);
        if owner != pid
            || [O, VK_MENU, VK_CONTROL, VK_SHIFT, VK_LWIN, VK_RWIN]
                .iter()
                .any(|&key| GetAsyncKeyState(i32::from(key)) < 0)
            || GetForegroundWindow() != foreground
        {
            return false;
        }
        match SendInput(keys.len() as u32, keys.as_ptr(), size) {
            0 => false,
            4 => true,
            _ => {
                SendInput(release.len() as u32, release.as_ptr(), size);
                true
            }
        }
    }
}

struct WindowSearch {
    pid: u32,
    handle: HWND,
}

unsafe extern "system" fn find_viewer(hwnd: HWND, context: LPARAM) -> i32 {
    // EnumWindows invokes this synchronously while WindowSearch lives on the stack.
    let search = unsafe { &mut *(context as *mut WindowSearch) };
    let mut owner = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == search.pid && IsWindowVisible(hwnd) != 0 {
            search.handle = hwnd;
            return 0;
        }
    }
    1
}

pub fn follow(pid: u32, overlay: &WebviewWindow) {
    let Ok(handle) = overlay.hwnd() else { return };
    let overlay = handle.0 as HWND;
    let mut search = WindowSearch {
        pid,
        handle: std::ptr::null_mut(),
    };
    unsafe {
        EnumWindows(
            Some(find_viewer),
            &mut search as *mut WindowSearch as LPARAM,
        );
        let viewer = search.handle;
        let foreground = GetForegroundWindow();
        let mut bounds = RECT::default();
        let mut strip = RECT::default();
        if viewer.is_null()
            || IsIconic(viewer) != 0
            || (foreground != viewer && foreground != overlay)
            || GetWindowRect(viewer, &mut bounds) == 0
            || GetWindowRect(overlay, &mut strip) == 0
        {
            if IsWindowVisible(overlay) != 0 {
                ShowWindow(overlay, SW_HIDE);
            }
            return;
        }

        let mut screen = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromWindow(viewer, MONITOR_DEFAULTTONEAREST);
        let has_monitor = GetMonitorInfoW(monitor, &mut screen) != 0;
        let fullscreen = has_monitor
            && bounds.left == screen.rcMonitor.left
            && bounds.top == screen.rcMonitor.top
            && bounds.right == screen.rcMonitor.right
            && bounds.bottom == screen.rcMonitor.bottom;
        let width = strip.right - strip.left;
        let mut x = bounds.left + (bounds.right - bounds.left - width) / 2;
        if has_monitor {
            x = x.clamp(
                screen.rcMonitor.left,
                (screen.rcMonitor.right - width).max(screen.rcMonitor.left),
            );
        }
        let height = strip.bottom - strip.top;
        let work = screen.rcWork;
        let dock = if !has_monitor || fullscreen {
            None
        } else if bounds.top - work.top >= height {
            Some((x, bounds.top - height))
        } else if work.bottom - bounds.bottom >= height {
            Some((x, bounds.bottom))
        } else {
            let center_y = bounds.top + (bounds.bottom - bounds.top - height) / 2;
            let center_y = center_y.clamp(work.top, (work.bottom - height).max(work.top));
            if work.right - bounds.right >= width {
                Some((bounds.right, center_y))
            } else if bounds.left - work.left >= width {
                Some((bounds.left - width, center_y))
            } else {
                None
            }
        };
        let (x, y) = dock.unwrap_or((x, bounds.top + 4));
        let visible = IsWindowVisible(overlay) != 0;
        let mut cursor = POINT::default();
        let near_top = GetCursorPos(&mut cursor) != 0
            && cursor.x >= x - 16
            && cursor.x < x + width + 16
            && cursor.y >= bounds.top
            && cursor.y < if visible { y + height } else { bounds.top + 12 };
        let expanded = height * 2 > width;
        if dock.is_none() && !near_top && !(foreground == overlay && expanded) {
            if visible {
                ShowWindow(overlay, SW_HIDE);
            }
        } else if strip.left != x || strip.top != y || !visible {
            SetWindowPos(
                overlay,
                HWND_TOPMOST,
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
        }
    }
}
