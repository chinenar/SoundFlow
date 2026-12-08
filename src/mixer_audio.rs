//! Windows Core Audio mixer. All volume controls use the actual Windows endpoints and sessions.
use crate::system_output;
use anyhow::Result;
use std::{path::Path, ptr::null};
use windows::{
    Win32::{
        Media::Audio::{
            AudioSessionStateExpired,
            Endpoints::{IAudioEndpointVolume, IAudioMeterInformation},
            IAudioSessionControl2, IAudioSessionManager2, ISimpleAudioVolume,
        },
        System::Com::{CLSCTX_ALL, CoTaskMemFree},
    },
    core::{Interface, PCWSTR, PWSTR},
};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
};

#[derive(Clone)]
pub enum Control {
    Device(IAudioEndpointVolume),
    Session(ISimpleAudioVolume),
}
#[derive(Clone)]
pub struct Volume {
    pub key: String,
    pub name: String,
    controls: Vec<Control>,
    meters: Vec<IAudioMeterInformation>,
    pub level: u32,
    pub max_level: u32,
    pub muted: bool,
    pub mixed_mute: bool,
    pub exe: Option<String>,
    pub icon_path: String,
    pub aumid: String,
    pub pid: u32,
    pub pids: Vec<u32>,
    pub system: bool,
}
impl Control {
    pub fn read(&self) -> Result<(u32, bool)> {
        let (v, m) = unsafe {
            match self {
                Self::Device(c) => (c.GetMasterVolumeLevelScalar()?, c.GetMute()?.as_bool()),
                Self::Session(c) => (c.GetMasterVolume()?, c.GetMute()?.as_bool()),
            }
        };
        Ok((percent(v), m))
    }
    pub fn verify_unchanged(&self) -> Result<()> {
        // Exact native scalar, not rounded UI integer. Preserve existing mute.
        unsafe {
            match self {
                Self::Device(c) => {
                    let level = c.GetMasterVolumeLevelScalar()?;
                    let mute = c.GetMute()?;
                    c.SetMasterVolumeLevelScalar(level, null())?;
                    if (c.GetMasterVolumeLevelScalar()? - level).abs() > 0.0001
                        || c.GetMute()? != mute
                    {
                        anyhow::bail!("Endpoint scalar changed during no-op verification");
                    }
                }
                Self::Session(c) => {
                    let level = c.GetMasterVolume()?;
                    let mute = c.GetMute()?;
                    c.SetMasterVolume(level, null())?;
                    if (c.GetMasterVolume()? - level).abs() > 0.0001 || c.GetMute()? != mute {
                        anyhow::bail!("Session scalar changed during no-op verification");
                    }
                }
            }
        }
        Ok(())
    }
    pub fn set(&self, value: u32) -> Result<()> {
        let v = value.min(100) as f32 / 100.0;
        unsafe {
            match self {
                Self::Device(c) => c.SetMasterVolumeLevelScalar(v, null())?,
                Self::Session(c) => c.SetMasterVolume(v, null())?,
            }
        }
        Ok(())
    }
    pub fn mute(&self, muted: bool) -> Result<()> {
        unsafe {
            match self {
                Self::Device(c) => c.SetMute(muted, null())?,
                Self::Session(c) => c.SetMute(muted, null())?,
            }
        }
        Ok(())
    }
}
impl Volume {
    /// Peak in the native Windows meter's normalized scale, independent of slider position.
    pub fn peak(&self) -> f32 {
        self.meters
            .iter()
            .filter_map(|m| unsafe { m.GetPeakValue() }.ok())
            .filter(|v| v.is_finite())
            .fold(0.0f32, f32::max)
            .clamp(0.0, 1.0)
    }
    pub fn refresh(&mut self) -> Result<()> {
        let mut min = 100;
        let mut max = 0;
        let mut muted = 0;
        for control in &self.controls {
            let (level, is_muted) = control.read()?;
            min = min.min(level);
            max = max.max(level);
            muted += usize::from(is_muted);
        }
        self.level = min;
        self.max_level = max;
        self.muted = muted == self.controls.len();
        self.mixed_mute = muted > 0 && !self.muted;
        Ok(())
    }
    pub fn set(&self, value: u32) -> Result<()> {
        for control in &self.controls {
            control.set(value)?;
        }
        Ok(())
    }
    pub fn mute(&self, muted: bool) -> Result<()> {
        for control in &self.controls {
            control.mute(muted)?;
        }
        Ok(())
    }
    pub fn level_text(&self) -> String {
        if self.level == self.max_level {
            self.level.to_string()
        } else {
            format!("{}-{}", self.level, self.max_level)
        }
    }
    fn verify_unchanged(&self) -> Result<()> {
        for control in &self.controls {
            control.verify_unchanged()?;
        }
        Ok(())
    }
}
fn percent(v: f32) -> u32 {
    (v.clamp(0.0, 1.0) * 100.0).round() as u32
}
pub struct Device {
    pub id: String,
    pub name: String,
    pub default: bool,
    pub master: Option<Volume>,
    pub sessions: Vec<Volume>,
}
fn take_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let text = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0.cast()));
        text
    }
}
pub(crate) fn process_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 32768];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(handle);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}
fn volume(key: String, name: String, control: Control, exe: Option<String>) -> Result<Volume> {
    let (level, muted) = control.read()?;
    Ok(Volume {
        key,
        name,
        controls: vec![control],
        meters: Vec::new(),
        level,
        max_level: level,
        muted,
        mixed_mute: false,
        exe,
        icon_path: String::new(),
        aumid: String::new(),
        pid: 0,
        pids: Vec::new(),
        system: false,
    })
}
pub fn snapshot() -> Result<Vec<Device>> {
    // Caller keeps the COM apartment alive for the lifetime of these controls.
    let en = system_output::enumerator()?;
    let mut devices = Vec::new();
    for e in system_output::list()? {
        let id: Vec<u16> = e.id.encode_utf16().chain(Some(0)).collect();
        let dev = match unsafe { en.GetDevice(PCWSTR(id.as_ptr())) } {
            Ok(d) => d,
            Err(_) => continue,
        };
        let mut master = unsafe { dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }
            .ok()
            .and_then(|c| {
                volume(
                    format!("device:{}", e.id),
                    e.name.clone(),
                    Control::Device(c),
                    None,
                )
                .ok()
            });
        if let Some(v) = master.as_mut() {
            if let Ok(meter) = unsafe { dev.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) } {
                v.meters.push(meter);
            }
        }
        let mut sessions = Vec::new();
        if let Ok(manager) = unsafe { dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }
            && let Ok(list) = unsafe { manager.GetSessionEnumerator() }
            && let Ok(count) = unsafe { list.GetCount() }
        {
            for i in 0..count {
                let Ok(base) = (unsafe { list.GetSession(i) }) else {
                    continue;
                };
                if unsafe { base.GetState() }.ok() == Some(AudioSessionStateExpired) {
                    continue;
                }
                let Ok(control) = base.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                let Ok(simple) = base.cast::<ISimpleAudioVolume>() else {
                    continue;
                };
                let meter = base.cast::<IAudioMeterInformation>().ok();
                let system = unsafe { control.IsSystemSoundsSession() }.0 == 0;
                let pid = unsafe { control.GetProcessId() }.unwrap_or(0);
                let exe = if system { None } else { process_path(pid) };
                let aumid = if system {
                    String::new()
                } else {
                    crate::mixer_icons::app_id(pid)
                };
                let icon_path = unsafe { control.GetIconPath() }
                    .map(take_string)
                    .unwrap_or_default();
                let display = unsafe { control.GetDisplayName() }
                    .map(take_string)
                    .unwrap_or_default();
                let instance = unsafe { control.GetSessionInstanceIdentifier() }
                    .map(take_string)
                    .unwrap_or_default();
                if instance.is_empty() {
                    continue;
                }
                let name = if system {
                    "System sounds".into()
                } else if !display.is_empty() && !display.starts_with('@') {
                    display
                } else if let Some(p) = &exe {
                    Path::new(p)
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| format!("Process {pid}"))
                } else {
                    format!("Audio session {pid}")
                };
                // One application row per endpoint and executable identity.
                // Unresolved processes remain distinct rather than guessed.
                let key = if system {
                    format!("{}:system", e.id)
                } else if let Some(path) = &exe {
                    format!(
                        "{}:exe:{}:appid:{}",
                        e.id,
                        path.to_lowercase(),
                        aumid.to_lowercase()
                    )
                } else {
                    format!("{}:session:{instance}", e.id)
                };
                if let Some(group) = sessions.iter_mut().find(|v: &&mut Volume| v.key == key) {
                    group.controls.push(Control::Session(simple));
                    if pid != 0 && !group.pids.contains(&pid) {
                        group.pids.push(pid);
                    }
                    if let Some(meter) = meter {
                        group.meters.push(meter);
                    }
                    if group.icon_path.is_empty() {
                        group.icon_path = icon_path;
                    }
                    if group.aumid.is_empty() {
                        group.aumid = aumid;
                    }
                    let _ = group.refresh();
                } else if let Ok(mut v) = volume(key, name, Control::Session(simple), exe) {
                    if let Some(meter) = meter {
                        v.meters.push(meter);
                    }
                    v.icon_path = icon_path;
                    v.aumid = aumid;
                    v.pid = pid;
                    if pid != 0 {
                        v.pids.push(pid);
                    }
                    v.system = system;
                    sessions.push(v);
                }
            }
        }
        sessions.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.key.cmp(&b.key))
        });
        devices.push(Device {
            id: e.id,
            name: e.name,
            default: e.selected,
            master,
            sessions,
        });
    }
    Ok(devices)
}
pub fn report(verify: bool) -> Result<()> {
    let _com = system_output::Com::new()?;
    let list = snapshot()?;
    let theme = crate::mixer_theme::Theme::current();
    println!("Windows accent COLORREF: #{:06X}", theme.accent);
    for d in list {
        println!(
            "{} {} | {} | {} sessions",
            if d.default { "*" } else { " " },
            d.name,
            d.master
                .as_ref()
                .map(|v| format!("{}%{}", v.level_text(), if v.muted { " muted" } else { "" }))
                .unwrap_or("unavailable".into()),
            d.sessions.len()
        );
        for v in d.master.iter().chain(d.sessions.iter()) {
            println!(
                "  {} | {}%{}",
                v.name,
                v.level_text(),
                if v.muted {
                    " muted"
                } else if v.mixed_mute {
                    " mixed mute"
                } else {
                    ""
                }
            );
            if !v.key.starts_with("device:") {
                println!(
                    "    icon={:?} appid={:?} pid={} exe={:?}",
                    v.icon_path, v.aumid, v.pid, v.exe
                );
            }
            println!("    meters={} peak={:.4}", v.meters.len(), v.peak());
            if verify {
                v.verify_unchanged()?;
            }
        }
    }
    if verify {
        println!("Native endpoint and session setters verified at unchanged scalar");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_scalar_rounding() {
        assert_eq!(percent(0.9), 90);
        assert_eq!(percent(0.005), 1);
        assert_eq!(percent(1.2), 100);
        assert_eq!(percent(-0.2), 0);
    }
}
