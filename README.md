# Continuum

Continuum is an Android mirroring app for Windows, based on Mirror-Rust and powered by scrcpy.

This is the Rust rewrite. The original Python implementation lives in [Rfannn/mirrorpy](https://github.com/Rfannn/mirrorpy) under `legacy/` and is no longer the primary target.

## What it does

- Finds connected Android phones and remembers the selected device.
- Guides USB debugging and wireless pairing.
- Mirrors the phone in a separate scrcpy window; Watch on Monitor starts fullscreen.
- Watch on Monitor can open a selected Android app on a separate 1920×1080 virtual display. Choose **Mirror Phone** to show the connected phone's current screen instead.
- Watch on Monitor adds 200 ms audio and video buffers to absorb brief delays during playback.
- Watch on Monitor keeps the stream active during phone inactivity. **Turn off phone screen while watching** blanks the phone panel while the session stays active.
- **Settings → Connection details → Check phone lock screen** reports whether Android is showing its lock screen.
- When Continuum recognizes an Android PIN screen, **Start Mirroring** and **Watch on Monitor → Mirror Phone** can offer **Unlock from PC**. Select **Remember on this personal PC** to save the verified PIN for the phone in Windows Credential Manager. **Settings → Forget saved PIN** removes it.
- To set up your PIN before testing unlock, connect your phone and use **Settings → Phone Unlock → Save PIN on this PC**.
- If the unlock prompt needs another check, show the empty Android PIN keypad and choose **Unlock from PC → Check PIN screen again**.
- Offers a glass control strip for navigation, volume, screenshots, quality and proportional scaling.
- Checks the GitHub beta channel for signed updates on launch and hourly, then installs them when the mirror is idle.

Install the current Windows beta from [GitHub Releases](https://github.com/amine1859/mirror-rust/releases).

Android may block capture of protected video, audio, or the PIN screen. Unlock on the phone when needed.

## Requirements

- Windows 10 or 11
- Rust 1.94 or newer
- Node.js is not required: the frontend is plain HTML, CSS and JavaScript, and Tauri serves it directly

adb and scrcpy ship with the app. You do not need the Android SDK.

## Build

```bash
cargo tauri build
```

The installer lands in `src-tauri/target/release/bundle/nsis/` and the bare executable in `src-tauri/target/release/`.

For a hot-reloading development window:

```bash
cargo tauri dev
```

### Binaries

The project uses the official scrcpy 5.0.1 Windows distribution. To download it,
verify its pinned SHA-256 hash and prepare the resources, run:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/setup-scrcpy.ps1
```

Install Rust, Microsoft C++ Build Tools, the Windows SDK and the Tauri CLI
before running `cargo tauri dev` or `cargo tauri build`. The downloaded
resource directory is ignored by Git.

### Publish a Windows beta

Set the same beta version in `src-tauri/Cargo.toml` and `src-tauri/tauri.conf.json`.
Build with Tauri CLI 2.13 or later and the original beta signing key in the
local `TAURI_SIGNING_PRIVATE_KEY` environment variable (a path also works).

```powershell
cargo tauri build --bundles nsis --config src-tauri/tauri.release.conf.json
```

Push the matching `v<version>` source tag to the Continuum fork. Attach the
generated installer and its `.sig` file to the GitHub prerelease, then run
`./scripts/publish-beta-update.ps1` to update the beta feed. The feed uses a
dedicated prerelease because GitHub's latest-release URL excludes prereleases.

## Architecture

```
src/                       Frontend, served directly by Tauri
├── index.html             Compact connection and setup screens
├── styles.css             Glass-inspired visual styling
├── app.js                 Connection and session flow
└── overlay.*              Floating mirror controls

src-tauri/src/             Backend
├── lib.rs                 Command registration
├── tools.rs               Binary and data path resolution, process helpers
├── devices.rs             adb parsing, mDNS discovery, subnet scan
├── scrcpy.rs              Quality presets, mirror launch
├── actions.rs             Screenshot, clipboard, file push, QR codes
└── settings.rs            settings.json load and save
```

Settings live in the app config directory, not the install folder:

- Windows: `%APPDATA%\com.rfannn.mirrorrust\settings.json`
- Screenshots: `%APPDATA%\com.rfannn.mirrorrust\screenshots\`

## Quality presets

| Preset | Resolution | Frame rate | Bitrate |
|--------|-----------|------------|---------|
| Low | 720 | up to 30 fps | 2 Mbps |
| Medium | 720 | up to 60 fps | 6 Mbps |
| High | 1080 | 60 fps | 8 Mbps |
| Ultra | device native | device native | 50 Mbps |

## Keyboard

For playback hitches, press `Left Alt` + `I` in the mirror window to capture displayed FPS and frames skipped by the viewer. After the session, open **Settings → Connection details** to see the samples. Press the same shortcut again to stop sampling.

While a mirror is running, press `Left Alt` + `O` to turn off the phone screen, or `Left Alt` + `Shift` + `O` to turn it back on.

Press `F11` in the mirror window to switch fullscreen, or press `Left Alt` + `Q` to end the session. The glass controls dock outside the mirror when there's room. In fullscreen or when the window fills the available space, move the pointer to the top center to reveal them. The strip offers Fit phone, Zoom 16:9, Fill display and Actual pixels without stretching. Zoom uses a centered crop in the phone’s natural orientation and is intended for landscape playback; Fill display can crop the video edges. Changes restart the mirror.

The phone view is currently a separate scrcpy window. Behavior while the phone is locked differs from Apple’s iPhone Mirroring and depends on Android and the device.

## License

Apache 2.0.

### Black PIN or protected screen

Android can prevent capture of the lock screen and other protected content. Unlock the phone on the device; the normal screen should reappear in the mirror.
