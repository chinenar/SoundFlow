# SoundFlow

A lightweight native Windows audio mixer, playback-device switcher and real-time microphone monitor. Built with Rust, Win32 and Windows Core Audio, without Electron or WebView.

## Install on Windows

1. Open the [Releases page](https://github.com/chinenar/SoundFlow/releases) and download **SoundFlow-Setup-v0.2.2-windows-x64.exe** (or the newer version's Setup EXE).
2. Run the installer. Accept the MIT license, choose an installation folder, and select whether to start SoundFlow at login or create a desktop shortcut.
3. Click **Install**, then **Finish** with Launch SoundFlow selected. Its icon appears in the notification area (System Tray). No administrator rights are required.
4. Search **SoundFlow**, **SoundFlow Mixer**, or **SoundFlow Settings** in Start or PowerToys Command Palette's application search. If the icon is in the hidden-icons area, drag it onto the taskbar or enable it under Windows taskbar settings.

The preview installer is not code-signed. Verify the SHA-256 checksum from the release before running it. Windows may display a SmartScreen warning for unsigned software.

### Update or uninstall

Run the newer Setup EXE to upgrade an existing installation. If prompted to close an older running version, right-clicking the icon opens the mixer; **left-click the icon and choose Quit** instead. The newer app also supports the graceful shutdown command below. Settings are kept across updates. To uninstall, use Windows Settings > Apps > Installed apps > SoundFlow > Uninstall. User preferences are retained so that reinstalling restores the layout and audio choices.

If Command Palette does not list the installed shortcuts immediately, quit and reopen Command Palette to rebuild its app index. The Start Menu shortcuts remain available independently.

## Use SoundFlow

### Link two playback devices

Left-click the tray icon and open **Audio Mirroring**. Choose **Secondary** once, for example the HDMI output connected to a capture card. The secondary is pinned by Windows endpoint ID.

- **Auto Link Device** starts copying the current SoundFlow playback output. It follows the Windows multimedia default, including changes made outside SoundFlow. If the secondary becomes the default, SoundFlow pauses the copy. Selecting another output resumes it. A missing secondary waits for the same ID. This option stays enabled across restarts until you turn it off.
- **Unlink** or turning off **Auto Link Device** stops the copy and remembers the last successfully linked primary. In manual mode, choose **Link devices** for the saved pair or **Link current output** to explicitly use another default. A manual link stays on the selected pair and ends when either endpoint disconnects. A new install or an upgrade from a version without automatic linking starts in manual mode.
- **Secondary volume** controls the copy independently. The secondary device's Windows volume and mute also apply. The microphone Monitor keeps its own output selection, delay and gain.

The copy includes shared-mode audio on the primary, including notifications, voice chat and any microphone monitoring played there. **Muting the headphones may still send audio. Use Unlink to stop sending.** The link leaves Windows defaults and application routes unchanged.

Use mono or stereo primary playback and a shared-mode float mix. The copy uses a short stereo buffer and adapts to differences in device clocks. The primary signal stays on its normal path. On the recording PC, capture the HDMI audio once in OBS to avoid doubling.

### Remember monitor volume per microphone

Open **Monitor**, select a microphone and set **Monitor volume** (0–200%). SoundFlow remembers the level on this PC, including 0%. Choosing **Windows default** uses the same saved level as choosing that microphone directly. The monitor starts silent on each new stream until its level is ready.

On upgrade the previously selected microphone keeps its old volume. Other microphones start at 100%. Windows recording levels, the monitor delay and the audio link volume stay independent. Matching uses the Windows endpoint ID. When USB renumbering changes the ID, a saved level can follow the model if there is only one matching saved profile and one matching connected input. Simultaneously connected microphones with identical names show short IDs in the picker.

### Other controls

**Microphone reconnection:** when a selected USB microphone reappears with a different Windows numeric instance prefix (for example 4- to 5-), the monitor reconnects to the unique matching model if the original name is absent. Exact matches take priority. If multiple candidates match or the model changes, SoundFlow waits for manual selection rather than guessing. The Monitor remembers the resolved endpoint and displays its current name. Fixed playback endpoint IDs are unchanged.

**Monitor latency:** Settings > Monitor latency > Ultra Low / Balanced (default) / Stable, then Apply. The standard build sends native-rate timestamped capture samples straight to a bounded render queue, bypassing the processing worker and fixed 10 ms processing blocks. The renderer interpolates on the device clock and adapts its scheduling lead when timing becomes unstable. Profiles start with 2/5/12 ms of extra guard respectively, not 2/5/12 ms total latency. A profile change reconnects an active monitor. The Monitor status shows the estimated engine scheduling delay, not measured microphone-to-ear delay; driver, hardware, and Bluetooth transport can add latency. Zero requested delay remains the fastest allowed by the selected profile and device. The optional noise-cancellation build keeps its fixed-size block/filter path. The diagnostic --latency-probe compares the legacy block path and new profiles on the configured endpoints with muted output. Stop active monitoring before using this diagnostic.

**Type exact values:** click the number beside a mixer slider to type 0–100%, or click the Monitor volume (0–200%) or delay (0–200 ms) value. Enter applies, Esc or clicking away cancels. The physical top-row number keys and numpad work while Thai or another keyboard layout is active, without changing the system language. Thai digits can also be pasted. The mixer supports F2 on a focused slider; values are clamped to their allowed range.

**App playback routing:** in the mixer, click the switch icon on an application row (or right-click the row) and choose its output device, or Default (follow system). This saves the application's Windows console and multimedia playback preference without changing the system default or any input device. The rule is stored by Windows; if an app does not move its live stream immediately, restart playback or reopen that app. Explicit/exclusive app routes may not obey this preference. Communications-role preferences are unchanged. The two tray views link to each other through Volume Mixer and Menu.

- **Left-click the tray icon:** switch Windows playback devices; open Playback devices, Recording devices, Monitor, Settings, or Quit.
- **Right-click the tray icon:** adjust actual Windows master and application-session volume, mute by clicking an icon, and view live signal meters. Open the side panel to adjust other devices without switching the default.
- **Monitor:** listen to your microphone with independent input/output selection. The default playback option, **Follow SoundFlow Output**, follows the multimedia endpoint shown in SoundFlow. Choose **Windows default** for the Windows console-role endpoint or select a specific playback endpoint by ID. Switching outputs reconnects the live monitor automatically. Adjust gain (0–200%) and delay (0–200 ms), and view the input-level meter.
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
- Fixed monitor outputs use stable Windows endpoint IDs, including when friendly names are duplicated. Older saved names resolve only when unambiguous. Microphones also use endpoint IDs with fallback for USB reconnection.
- The optional upstream noise-cancellation feature is not included in the standard build or release and has not been independently validated.
- This is a preview, not an independently audited production release.

## Credits and license

Based on [Sidetone](https://github.com/evaera/sidetone) by Eryn L. K., upstream commit 384df23073750a69718d884c1a0efd63723edc50. The original MIT copyright and license notice are preserved in [LICENSE](LICENSE). The upstream monitoring engine and assets are retained with modifications; the mixer, device controls and native UI are additional work.

Licensed under MIT.
