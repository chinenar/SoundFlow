# SoundFlow

A lightweight native Windows audio mixer, playback-device switcher and real-time microphone monitor. Built with Rust, Win32 and Windows Core Audio, with no Electron or WebView runtime.

## Features

- **Left-click the tray icon:** switch Windows playback devices; open Playback devices, Recording devices, Monitor or Settings.
- **Right-click the tray icon:** adjust actual Windows master and application-session volume, mute by clicking an icon, and view live signal meters. Open the side panel to adjust other devices without switching the default.
- **Monitor:** listen to your own microphone with independent input/output selection, gain (0–200%), delay (0–200 ms) and input level meter.
- **Settings:** customize global shortcuts and choose System, Dark or Light appearance. Windows accent colors are used throughout.
- **Tray tooltip:** shows the current Windows default playback device and the monitor status; when monitoring is connected, also shows its actual playback device.
- Floating Monitor and Settings windows remember their positions. Mixer side panel and device folds are remembered.

Monitoring starts **off** and releases capture/playback streams when stopped. Headphones are recommended to avoid acoustic feedback. Setting delay to 0 ms requests the lowest available latency, not zero physical latency.

## Quick start

Download the Windows x64 release when available, extract it and run `SoundFlow.exe`. No administrator privileges are required for ordinary use.

| Shortcut | Default |
| --- | --- |
| Toggle microphone monitoring | Win + / |
| Open or close volume mixer | Alt + M |

Shortcuts may be unavailable when another application has already registered them; change the combination in Settings.

## Build from source

Requires Windows x64, the Rust MSVC toolchain (edition 2024), and Visual Studio C++ Build Tools with the Windows SDK.

```powershell
cargo test --release --locked
cargo build --release --locked
.\target\release\soundflow.exe
```

To register startup at Windows login (optional):

```powershell
.\SoundFlow.exe startup
```

Remove it with `SoundFlow.exe startup --remove`. If the executable is moved, register again at the new location.

## Storage and privacy

Preferences, microphone selection, mixer folds and window positions are stored locally under `%APPDATA%\SoundFlow`. Optional diagnostic logs (`--log`) are stored under `%LOCALAPPDATA%\SoundFlow\monitor.log` and capped at 1 MiB. SoundFlow has no telemetry or network service in the standard build. Audio is processed locally and not recorded to files by the app.

## Notes

- SoundFlow uses shared-mode WASAPI for microphone monitoring. Monitoring gain is independent of system and application volume.
- Core Audio endpoint and session volumes are read from and written to Windows. Multiple sessions belonging to one application may show a range when their volumes differ.
- Changing the default playback endpoint uses an undocumented Windows audio policy interface; compatibility can vary with Windows updates. Apps with explicit playback routes may not follow the default.
- The monitor device selector currently uses unique friendly names. Ambiguous or disconnected named devices are not silently replaced.
- The optional upstream noise-cancellation feature is not included in the standard build or release; it is not independently supported or validated by this project.
- The first public version is a preview, not an independently audited production release.

## Credits and license

SoundFlow is based on [Sidetone](https://github.com/evaera/sidetone) by Eryn L. K., upstream commit `384df23073750a69718d884c1a0efd63723edc50`. The original MIT copyright and license notice are preserved in [LICENSE](LICENSE). The upstream monitoring engine and assets are retained with modifications; the mixer, device controls and native UI are additional work.

Licensed under MIT.
