//! Windows default playback endpoints, entirely independent of monitor settings.
use anyhow::{Context, Result, bail};
use std::{ffi::c_void, ptr::null_mut};
use windows::{
    Win32::{
        Devices::Properties::DEVPKEY_Device_FriendlyName,
        Media::Audio::{
            DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, IMMEndpoint,
            MMDeviceEnumerator, eCapture, eConsole, eMultimedia, eRender,
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize, STGM_READ,
            },
            Variant::VT_LPWSTR,
        },
    },
    core::{GUID, HRESULT, IUnknown, Interface, PCWSTR},
};
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub selected: bool,
}
pub(crate) struct Com(bool);
impl Com {
    pub(crate) fn new() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // The tray UI may already have initialized STA. COM is available there too.
        if hr.0 == 0x80010106u32 as i32 {
            return Ok(Self(false));
        }
        hr.ok()?;
        Ok(Self(true))
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}
pub(crate) fn enumerator() -> Result<IMMDeviceEnumerator> {
    Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? })
}
fn endpoint_id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let ptr = device.GetId()?;
        let result = ptr.to_string();
        CoTaskMemFree(Some(ptr.0.cast()));
        Ok(result?)
    }
}
fn name(device: &IMMDevice) -> Result<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ)?;
        let value = store.GetValue(&DEVPKEY_Device_FriendlyName as *const _ as *const _)?;
        let variant = &value.as_raw().Anonymous.Anonymous;
        if variant.vt != VT_LPWSTR.0 {
            bail!("Unexpected endpoint friendly-name property type");
        }
        let ptr = *(&variant.Anonymous as *const _ as *const *const u16);
        if ptr.is_null() {
            bail!("Missing endpoint name");
        }
        Ok(PCWSTR(ptr).to_string()?)
    }
}
fn default_id(enumerator: &IMMDeviceEnumerator, role: ERole) -> Result<String> {
    endpoint_id(&unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role)? })
}
/// Read only the actual default render endpoint, not every audio session.
pub fn default_render_id(multimedia: bool) -> Result<String> {
    let _com = Com::new()?;
    let en = enumerator()?;
    default_id(&en, if multimedia { eMultimedia } else { eConsole })
}
pub fn default_capture_id() -> Result<String> {
    let _com = Com::new()?;
    let en = enumerator()?;
    endpoint_id(&unsafe { en.GetDefaultAudioEndpoint(eCapture, eConsole)? })
}
pub fn active_name(id: &str, output: bool) -> Result<String> {
    let _com = Com::new()?;
    let en = enumerator()?;
    let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
    let dev = unsafe { en.GetDevice(PCWSTR(wide.as_ptr()))? };
    // windows 0.54 projects the HRESULT of IMMDevice::GetState as DEVICE_STATE.
    let mut state = 0u32;
    HRESULT(unsafe { dev.GetState(&mut state) }.0 as i32).ok()?;
    if state != DEVICE_STATE_ACTIVE.0 {
        bail!("Endpoint unavailable");
    }
    let ep = dev.cast::<IMMEndpoint>()?;
    if unsafe { ep.GetDataFlow()? } != if output { eRender } else { eCapture } {
        bail!("Endpoint has wrong direction");
    }
    name(&dev)
}
pub fn default_name() -> Result<String> {
    let _com = Com::new()?;
    let en = enumerator()?;
    name(&unsafe { en.GetDefaultAudioEndpoint(eRender, eMultimedia)? })
}
/// Current default device and actual Windows master-volume percentage.
pub fn default_status() -> Result<String> {
    let _com = Com::new()?;
    let en = enumerator()?;
    let dev = unsafe { en.GetDefaultAudioEndpoint(eRender, eMultimedia)? };
    let label = name(&dev)?;
    let volume = unsafe {
        dev.Activate::<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume>(
            CLSCTX_ALL, None,
        )
    }
    .and_then(|ep| unsafe { ep.GetMasterVolumeLevelScalar() })
    .ok();
    Ok(match volume {
        Some(v) => format!(
            "{}% - {}",
            (v.clamp(0.0, 1.0) * 100.0).round() as u32,
            label
        ),
        None => label,
    })
}
/// Change the current Windows master volume, without touching mute or mic gain.
pub fn adjust_default_volume(steps: i32) -> Result<u32> {
    let _com = Com::new()?;
    let en = enumerator()?;
    let dev = unsafe { en.GetDefaultAudioEndpoint(eRender, eMultimedia)? };
    let endpoint = unsafe {
        dev.Activate::<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume>(
            CLSCTX_ALL, None,
        )?
    };
    let current = unsafe { endpoint.GetMasterVolumeLevelScalar()? };
    let level = (current.clamp(0.0, 1.0) * 100.0).round() as u32;
    let next = crate::mouse_wheel::next_volume(level, steps);
    if next != level {
        unsafe {
            endpoint.SetMasterVolumeLevelScalar(next as f32 / 100.0, std::ptr::null())?;
        }
    }
    Ok((unsafe { endpoint.GetMasterVolumeLevelScalar()? }.clamp(0.0, 1.0) * 100.0).round() as u32)
}
pub fn list() -> Result<Vec<Endpoint>> {
    list_flow(eRender)
}
pub fn list_inputs() -> Result<Vec<Endpoint>> {
    list_flow(eCapture)
}
fn list_flow(flow: EDataFlow) -> Result<Vec<Endpoint>> {
    let _com = Com::new()?;
    let en = enumerator()?;
    let current = unsafe {
        en.GetDefaultAudioEndpoint(
            flow,
            if flow == eRender {
                eMultimedia
            } else {
                eConsole
            },
        )
    }
    .ok()
    .and_then(|d| endpoint_id(&d).ok());
    let collection = unsafe { en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)? };
    let mut result = Vec::new();
    for i in 0..unsafe { collection.GetCount()? } {
        let device = unsafe { collection.Item(i)? };
        let id = endpoint_id(&device)?;
        let name = name(&device).unwrap_or_else(|_| id.clone());
        let selected = current.as_ref() == Some(&id);
        result.push(Endpoint { id, name, selected });
    }
    result.sort_by(|a, b| {
        b.selected
            .cmp(&a.selected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(result)
}

// IPolicyConfig is an undocumented Windows COM interface. This is its
// Windows 7+ ABI, not the older IPolicyConfigVista ABI. Retain IUnknown
// ownership and only call the SetDefaultEndpoint slot on this exact IID.
#[repr(C)]
struct PolicyConfigVtable {
    base: [usize; 13],
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
}
const POLICY_CLSID: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const POLICY_IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
fn policy() -> Result<IUnknown> {
    let mut raw: *mut c_void = null_mut();
    let hr = unsafe {
        windows_sys::Win32::System::Com::CoCreateInstance(
            (&POLICY_CLSID as *const GUID).cast(),
            null_mut(),
            CLSCTX_ALL.0,
            (&POLICY_IID as *const GUID).cast(),
            &mut raw,
        )
    };
    HRESULT(hr)
        .ok()
        .context("Windows audio policy interface unavailable")?;
    if raw.is_null() {
        bail!("Windows returned a null policy interface");
    }
    Ok(unsafe { IUnknown::from_raw(raw) })
}
fn apply(policy: &IUnknown, id: &str, role: ERole) -> Result<()> {
    let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
    let raw = policy.as_raw();
    let vtable = unsafe { &**(raw as *const *const PolicyConfigVtable) };
    unsafe {
        (vtable.set_default_endpoint)(raw, PCWSTR(wide.as_ptr()), role).ok()?;
    }
    Ok(())
}
pub fn set_default(id: &str) -> Result<()> {
    let _com = Com::new()?;
    let en = enumerator()?;
    // Check that this ID is currently an active render endpoint.
    let collection = unsafe { en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
    let mut found = false;
    for i in 0..unsafe { collection.GetCount()? } {
        if endpoint_id(&unsafe { collection.Item(i)? })? == id {
            found = true;
            break;
        }
    }
    if !found {
        bail!("Playback device is no longer available");
    }
    let old_console = default_id(&en, eConsole).ok();
    let old_multimedia = default_id(&en, eMultimedia).ok();
    let policy = policy()?;
    // Leave the default communications device and input endpoint untouched.
    apply(&policy, id, eConsole)?;
    if let Err(err) = apply(&policy, id, eMultimedia) {
        if let Some(old) = &old_console {
            let _ = apply(&policy, old, eConsole);
        }
        return Err(err).context("Could not change multimedia output");
    }
    if default_id(&en, eConsole).ok().as_deref() != Some(id)
        || default_id(&en, eMultimedia).ok().as_deref() != Some(id)
    {
        if let Some(old) = &old_console {
            let _ = apply(&policy, old, eConsole);
        }
        if let Some(old) = &old_multimedia {
            let _ = apply(&policy, old, eMultimedia);
        }
        bail!("Windows did not confirm the new playback endpoint");
    }
    Ok(())
}

/// Test the real setter without rerouting existing playback: each role is
/// set to its current endpoint and then verified.
pub fn verify_unchanged() -> Result<()> {
    let _com = Com::new()?;
    let en = enumerator()?;
    let policy = policy()?;
    for role in [eConsole, eMultimedia] {
        let current = default_id(&en, role)?;
        apply(&policy, &current, role)?;
        if default_id(&en, role)? != current {
            bail!("Playback endpoint changed during no-op verification");
        }
    }
    Ok(())
}
