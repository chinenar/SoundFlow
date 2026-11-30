# SoundFlow

A lightweight native Windows audio mixer, playback-device switcher and real-time microphone monitor. Built with Rust, Win32 and Windows Core Audio, without Electron or WebView.

## Install on Windows

1. Open the [Releases page](https://github.com/chinenar/SoundFlow/releases) and download **SoundFlow-Setup-v0.1.2-windows-x64.exe** (or the newer version's Setup EXE).
2. Run the installer. Accept the MIT license, choose an installation folder, and select whether to start SoundFlow at login or create a desktop shortcut.
3. Click **Install**, then **Finish** with Launch SoundFlow selected. Its icon appears in the notification area (System Tray). No administrator rights are required.
4. Search **SoundFlow**, **SoundFlow Mixer**, or **SoundFlow Settings** in Start or PowerToys Command Palette's application search. If the icon is in the hidden-icons area, drag it onto the taskbar or enable it under Windows taskbar settings.

The preview installer is not code-signed. Verify the SHA-256 checksum from the release before running it. Windows may display a SmartScreen warning for unsigned software.

### Update or uninstall

Run the newer Setup EXE to upgrade an existing installation. If prompted to close an older running version, right-clicking the icon opens the mixer; **left-click the icon and choose Quit** instead. The newer app also supports the graceful shutdown command below. Settings are kept across updates. To uninstall, use Windows Settings > Apps > Installed apps > SoundFlow > Uninstall. User preferences are retained so that reinstalling restores the layout and audio choices.

If Command Palette does not list the installed shortcuts immediately, quit and reopen Command Palette to rebuild its app index. The Start Menu shortcuts remain available independently.

## Use SoundFlow

- **Left-click the tray icon:** switch Windows playback devices; open Playback devices, Recording devices, Monitor, Settings, or Quit.
- **Right-click the tray icon:** adjust actual Windows master and application-session volume, mute by clicking an icon, and view live signal meters. Open the side panel to adjust other devices without switching the default.
- **Monitor:** listen to your microphone with independent input/output selection, gain (0–200%), delay (0–200 ms), and an input-level meter.
- **Settings:** customize shortcuts, choose System/Dark/Light appearance, and configure mouse-wheel volume controls. Windows accent colors are used throughout.
- **Mouse wheel:** scroll over the SoundFlow tray icon to adjust the default playback device (enabled by default). Optionally enable **Scroll over mixer sliders** to adjust per-device or per-app volume. Both change the real Windows volume by 2 percentage points per notch. Shift + scroll browses the mixer. Mute state is preserved.
- **Tray tooltip:** shows the default Windows playback device, its current volume, and monitor status. When monitoring connects, the actual monitor playback device is shown separately.
- Floating Monitor and Settings windows remember their positions; the mixer remembers side-panel and device folds.

| Shortcut | Default |
| --- | --- |
| Toggle microphone monitoring | Win + / |
| Open / close volume mixer | Alt + M |

If a different app already owns a shortcut, choose another combination in Settings.

Monitoring starts **off**, releases its capture and playback streams when stopped, and does not change the microphone level in other apps. Headphones are recommended to avoid feedback. A 0 ms delay requests the lowest available latency, not zero physical latency.

## Portable and developer usage

If a portable ZIP is provided, extract it to a permanent folder and run SoundFlow.exe. Portable usage does not automatically create Start Menu shortcuts or an uninstall entry; use the installer for those features.

Build from source on Windows x64 with the Rust MSVC toolchain (edition 2024) and Visual Studio C++ Build Tools with the Windows SDK.

```powershell
cargo test --release --locked
cargo build --release --locked
.\target\release\soundflow.exe
```

Build the installer with Inno Setup 6.7 or later. Prepare the release executable at dist\SoundFlow.exe, then compile installer\SoundFlow.iss with ISCC.exe.

```powershell
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\soundflow.exe dist\SoundFlow.exe
# Compile with Inno Setup's ISCC.exe (adjust its path if necessary).
& 'C:\Program Files (x86)\Inno Setup 6\ISCC.exe' installer\SoundFlow.iss
```

Useful commands for an existing installation:

```powershell
.\SoundFlow.exe --settings
.\SoundFlow.exe --monitor-menu
.\SoundFlow.exe --quit
.\SoundFlow.exe startup
.\SoundFlow.exe startup --remove
```

Register startup again if moving a portable executable.

## Storage and privacy

Settings are stored locally under %APPDATA%\SoundFlow. Optional diagnostic logs (--log) are stored under %LOCALAPPDATA%\SoundFlow\monitor.log and capped at 1 MiB. SoundFlow has no telemetry or network service in the standard build. Audio is processed locally and is not recorded to files by the app. The optional tray wheel feature uses Windows Raw Input while hovering over SoundFlow's own notification-area icon and a legacy wheel fallback for translated input. It does not register keyboard input or record mouse movement. Both input mechanisms are stopped when the option is disabled.

## Notes

- Microphone monitoring uses shared-mode WASAPI; monitor gain is independent of system and application volume.
- The mixer reads and writes Windows Core Audio endpoint and session volumes. Multiple sessions belonging to one application may show a range when their levels differ.
- Changing the default endpoint uses an undocumented Windows audio policy interface. Windows updates can affect compatibility; apps with explicit routes may not follow the default.
- The monitor selector currently uses unique friendly names. Ambiguous or disconnected named devices are not silently replaced.
- The optional upstream noise-cancellation feature is not included in the standard build or release and has not been independently validated.
- This is a preview, not an independently audited production release.

## Credits and license

Based on [Sidetone](https://github.com/evaera/sidetone) by Eryn L. K., upstream commit 384df23073750a69718d884c1a0efd63723edc50. The original MIT copyright and license notice are preserved in [LICENSE](LICENSE). The upstream monitoring engine and assets are retained with modifications; the mixer, device controls and native UI are additional work.

Licensed under MIT.
