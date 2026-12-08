//! Per-application playback preferences through Windows audio policy.
//! The undocumented ABI is queried by its exact IID; no guessed vtable
//! variants or global reset. Reference: EarTrumpet AudioPolicyConfigService
//! and IAudioPolicyConfigFactoryVariantFor21H2/Downlevel (interface contract).
use crate::{
    mixer_audio::{self, Volume},
    system_output,
};
use anyhow::{Context, Result, bail};
use std::{collections::BTreeSet, ffi::c_void, ptr::null_mut};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

type Hs = *mut c_void;
#[link(name = "combase", kind = "raw-dylib")]
unsafe extern "system" {
    fn RoInitialize(kind: u32) -> i32;
    fn RoUninitialize();
    fn RoGetActivationFactory(name: Hs, iid: *const GUID, object: *mut *mut c_void) -> i32;
    fn WindowsCreateString(source: *const u16, len: u32, out: *mut Hs) -> i32;
    fn WindowsDeleteString(s: Hs) -> i32;
    fn WindowsGetStringRawBuffer(s: Hs, len: *mut u32) -> *const u16;
}
struct Runtime(bool);
impl Runtime {
    fn new() -> Result<Self> {
        let hr = unsafe { RoInitialize(1) };
        if hr == 0x80010106u32 as i32 {
            return Ok(Self(false));
        }
        HRESULT(hr).ok()?;
        Ok(Self(true))
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        if self.0 {
            unsafe { RoUninitialize() }
        }
    }
}
struct WinString(Hs);
impl WinString {
    fn new(value: &str) -> Result<Self> {
        let w: Vec<u16> = value.encode_utf16().collect();
        let mut out = null_mut();
        HRESULT(unsafe { WindowsCreateString(w.as_ptr(), w.len() as u32, &mut out) }).ok()?;
        Ok(Self(out))
    }
    fn text(&self) -> String {
        if self.0.is_null() {
            return String::new();
        }
        let mut len = 0;
        let p = unsafe { WindowsGetStringRawBuffer(self.0, &mut len) };
        if p.is_null() || len == 0 {
            String::new()
        } else {
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len as usize) })
        }
    }
}
impl Drop for WinString {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WindowsDeleteString(self.0);
            }
        }
    }
}
const PREFIX: &str = r"\\?\SWD#MMDEVAPI#";
const SUFFIX: &str = "#{e6327cad-dcec-4949-ae8a-991e976a79d2}";
const MODERN: GUID = GUID::from_u128(0xab3d4648_e242_459f_b02f_541c70306324);
const OLDER: GUID = GUID::from_u128(0x2a59116d_6c4f_45e0_a74f_707e3fef9258);
const ROLES: [i32; 2] = [0, 1]; // console and multimedia; leave call/communications preferences alone
#[repr(C)]
struct Vtable {
    base: [usize; 25], // IInspectable (6) + 19 known preceding methods
    set: unsafe extern "system" fn(*mut c_void, u32, i32, i32, Hs) -> i32,
    get: unsafe extern "system" fn(*mut c_void, u32, i32, i32, *mut Hs) -> i32,
}
struct Policy {
    object: IUnknown,
    _runtime: Runtime,
}
impl Policy {
    fn new() -> Result<Self> {
        let runtime = Runtime::new()?;
        let class = WinString::new("Windows.Media.Internal.AudioPolicyConfig")?;
        let mut last = HRESULT(0x80004002u32 as i32);
        for iid in [MODERN, OLDER] {
            let mut raw = null_mut();
            last = HRESULT(unsafe { RoGetActivationFactory(class.0, &iid, &mut raw) });
            if last.is_ok() && !raw.is_null() {
                return Ok(Self {
                    object: unsafe { IUnknown::from_raw(raw) },
                    _runtime: runtime,
                });
            }
        }
        last.ok().context("Application audio policy unavailable")?;
        bail!("Windows returned no audio policy object")
    }
    fn vtable(&self) -> &Vtable {
        unsafe { &**(self.object.as_raw() as *const *const Vtable) }
    }
    fn read(&self, pid: u32, role: i32) -> Result<Option<String>> {
        let mut out = WinString(null_mut());
        let hr =
            HRESULT(unsafe { (self.vtable().get)(self.object.as_raw(), pid, 0, role, &mut out.0) });
        if matches!(hr.0 as u32, 0x80070490 | 0x80070002) {
            return Ok(None);
        }
        hr.ok().context("Reading application playback preference")?;
        let value = out.text();
        Ok((!value.is_empty()).then_some(value))
    }
    fn write(&self, pid: u32, role: i32, value: Option<&str>) -> Result<()> {
        let id = match value {
            Some(v) => WinString::new(v)?,
            None => WinString(null_mut()),
        };
        HRESULT(unsafe { (self.vtable().set)(self.object.as_raw(), pid, 0, role, id.0) })
            .ok()
            .context("Setting application playback preference")?;
        Ok(())
    }
}
fn pack(id: &str) -> String {
    format!("{PREFIX}{id}{SUFFIX}")
}
fn equal(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppTarget {
    pub name: String,
    exe: String,
    aumid: String,
}
impl AppTarget {
    pub fn from_volume(v: &Volume) -> Option<Self> {
        if v.system || v.pid == 0 || v.pid == std::process::id() {
            return None;
        }
        let exe = v.exe.as_ref()?;
        // Never route this monitor's own streams; it has a separate explicit selector.
        if std::env::current_exe()
            .ok()
            .is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(exe))
        {
            return None;
        }
        Some(Self {
            name: v.name.clone(),
            exe: exe.clone(),
            aumid: v.aumid.clone(),
        })
    }
    fn matches(&self, v: &Volume) -> bool {
        !v.system
            && v.exe
                .as_ref()
                .is_some_and(|e| e.eq_ignore_ascii_case(&self.exe))
            && v.aumid.eq_ignore_ascii_case(&self.aumid)
    }
    fn valid_pid(&self, pid: u32) -> bool {
        pid != 0
            && pid != std::process::id()
            && mixer_audio::process_path(pid).is_some_and(|p| p.eq_ignore_ascii_case(&self.exe))
            && crate::mixer_icons::app_id(pid).eq_ignore_ascii_case(&self.aumid)
    }
    fn pids(&self) -> Result<Vec<u32>> {
        let list = mixer_audio::snapshot()?;
        let mut ids = BTreeSet::new();
        for v in list
            .iter()
            .flat_map(|d| d.sessions.iter())
            .filter(|v| self.matches(v))
        {
            for &pid in &v.pids {
                if self.valid_pid(pid) {
                    ids.insert(pid);
                }
            }
        }
        if ids.is_empty() {
            bail!("Application audio session is no longer available")
        }
        Ok(ids.into_iter().collect())
    }
}
fn read_routes(policy: &Policy, pids: &[u32]) -> Result<Vec<(u32, i32, Option<String>)>> {
    let mut result = Vec::new();
    for &pid in pids {
        for role in ROLES {
            result.push((pid, role, policy.read(pid, role)?));
        }
    }
    Ok(result)
}
fn change(
    policy: &Policy,
    old: &[(u32, i32, Option<String>)],
    desired: Option<&str>,
    valid: impl Fn(u32) -> bool,
) -> Result<()> {
    let mut touched = Vec::new();
    let result = (|| -> Result<()> {
        for (pid, role, previous) in old {
            if !valid(*pid) {
                bail!("Application exited or its identity changed")
            }
            if equal(previous.as_deref(), desired) {
                continue;
            }
            policy.write(*pid, *role, desired)?;
            touched.push((*pid, *role, previous.as_deref()));
        }
        for (pid, role, _) in old {
            if !valid(*pid) {
                bail!("Application session changed while routing")
            }
            let actual = policy.read(*pid, *role)?;
            if !equal(actual.as_deref(), desired) {
                bail!("Windows did not confirm the requested route")
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        let mut rollback_ok = true;
        for (pid, role, previous) in touched.into_iter().rev() {
            if !valid(pid) || policy.write(pid, role, previous).is_err() {
                rollback_ok = false;
            }
        }
        if !rollback_ok {
            bail!("{e:#}; some previous app preferences could not be restored")
        }
        return Err(e);
    }
    Ok(())
}
pub struct RouteMenu {
    pub labels: Vec<String>,
    pub choices: Vec<Option<String>>,
    pub selected: usize,
}
pub fn menu(target: &AppTarget) -> Result<RouteMenu> {
    let pids = target.pids()?;
    let policy = Policy::new()?;
    let current = read_routes(&policy, &pids)?;
    let mut labels = vec!["Default (follow system)".to_string()];
    let mut choices = vec![None];
    let endpoints = system_output::list()?;
    for ep in &endpoints {
        let duplicate = endpoints.iter().filter(|e| e.name == ep.name).count() > 1;
        let short = ep
            .id
            .chars()
            .rev()
            .take(9)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>();
        labels.push(if duplicate {
            format!("{} [{}]", ep.name, short.trim_end_matches('}'))
        } else {
            ep.name.clone()
        });
        choices.push(Some(ep.id.clone()));
    }
    let selected = choices
        .iter()
        .position(|id| {
            let value = id.as_deref().map(pack);
            current
                .iter()
                .all(|(_, _, v)| equal(v.as_deref(), value.as_deref()))
        })
        .unwrap_or(usize::MAX);
    Ok(RouteMenu {
        labels,
        choices,
        selected,
    })
}
pub fn set(target: &AppTarget, id: Option<&str>) -> Result<()> {
    if let Some(id) = id {
        system_output::active_name(id, true)?;
    }
    let pids = target.pids()?;
    let policy = Policy::new()?;
    let old = read_routes(&policy, &pids)?;
    let desired = id.map(pack);
    change(&policy, &old, desired.as_deref(), |pid| {
        target.valid_pid(pid)
    })?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_format_and_default() {
        assert_eq!(
            pack("{test}"),
            r"\\?\SWD#MMDEVAPI#{test}#{e6327cad-dcec-4949-ae8a-991e976a79d2}"
        );
        assert!(equal(None, None));
        assert!(!equal(None, Some("")));
        assert!(equal(Some("ABC"), Some("abc")));
    }
    // Explicitly invoked on a disposable test executable. Playback is silent;
    // only the test process's own persisted app preference is changed/restored.
    #[test]
    #[ignore]
    fn windows_policy_roundtrip() {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let _com = system_output::Com::new().unwrap();
        let original = system_output::default_render_id(true).unwrap();
        let alternate = system_output::list()
            .unwrap()
            .into_iter()
            .find(|e| e.id != original)
            .expect("two outputs required");
        let dev = cpal::default_host().default_output_device().unwrap();
        let cfg = dev.default_output_config().unwrap();
        assert_eq!(cfg.sample_format(), cpal::SampleFormat::F32);
        let stream = dev
            .build_output_stream(
                &cfg.config(),
                |out: &mut [f32], _| out.fill(0.0),
                |_| {},
                None,
            )
            .unwrap();
        stream.play().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let pid = std::process::id();
        let policy = Policy::new().unwrap();
        let old = read_routes(&policy, &[pid]).unwrap();
        let wanted = pack(&alternate.id);
        let changed = change(&policy, &old, Some(&wanted), |p| p == pid);
        // Restore even if verification failed, and before any assertion.
        for (pid, role, value) in &old {
            policy.write(*pid, *role, value.as_deref()).unwrap();
        }
        changed.unwrap();
        for (pid, role, value) in &old {
            assert!(equal(
                policy.read(*pid, *role).unwrap().as_deref(),
                value.as_deref()
            ));
        }
        assert_eq!(system_output::default_render_id(true).unwrap(), original);
        println!("Per-app Windows policy set/read/restore passed; system default unchanged.");
        drop(stream);
    }
}
