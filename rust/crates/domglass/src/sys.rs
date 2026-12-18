//! What the top reads and sets on the system (C#: SystemControls.cs + SystemStats in ControlCenter.cs): volume (Core Audio), brightness
//! (DDC/CI), radios and the network name (WinRT), dark mode (registry), keep awake, power, battery, network kind, CPU / memory / GPU load.
//! The slow ones (DDC/CI, WinRT, PDH) run on worker threads and leave their answer in a snapshot the UI thread reads.
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::NetworkManagement::IpHelper::{GAA_FLAG_INCLUDE_GATEWAYS, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, GetSystemPowerStatus, SYSTEM_POWER_STATUS, SetSuspendState, SetThreadExecutionState,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
use windows::core::{GUID, PCWSTR, w};

use crate::lucide::Icon;

// ---------- pure parts (tested below) ----------

/// Speaker icon for a level: crossed out when silent, one wave, two waves (C#: TopBar.SoundGlyph had four steps; Lucide has three speakers).
pub fn sound_icon(level: f64) -> Icon {
    if level <= 0.001 {
        Icon::VolumeX
    } else if level < 0.5 {
        Icon::Volume1
    } else {
        Icon::Volume2
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Net {
    Offline,
    Wifi,
    Wired,
}

const IF_LOOPBACK: u32 = 24;
const IF_TUNNEL: u32 = 131;
const IF_WIFI: u32 = 71;

/// Adapters as (IfType, is up, has a gateway). Only the ones that count: up, not loopback or tunnel, with a gateway.
fn usable(a: &(u32, bool, bool)) -> bool {
    a.1 && a.0 != IF_LOOPBACK && a.0 != IF_TUNNEL && a.2
}

/// Cable beats Wi-Fi (C#: TopBar.NetGlyph: any usable adapter that is not wireless means cable).
pub fn net_kind(adapters: &[(u32, bool, bool)]) -> Net {
    let up: Vec<_> = adapters.iter().filter(|a| usable(a)).collect();
    if up.iter().any(|a| a.0 != IF_WIFI) {
        Net::Wired
    } else if !up.is_empty() {
        Net::Wifi
    } else {
        Net::Offline
    }
}

/// The control center shows the first usable adapter instead (C#: ControlCenter.ShowWiredNetwork).
pub fn net_first(adapters: &[(u32, bool, bool)]) -> Net {
    match adapters.iter().find(|a| usable(a)) {
        None => Net::Offline,
        Some(a) if a.0 == IF_WIFI => Net::Wifi,
        Some(_) => Net::Wired,
    }
}

pub fn net_icon(n: Net) -> Icon {
    match n {
        Net::Wired => Icon::EthernetPort,
        Net::Wifi => Icon::Wifi,
        Net::Offline => Icon::WifiOff,
    }
}

/// The bar's battery text: empty without a battery, else "73%". The bolt on the charger is an icon the bar draws after it (C#: TopBar.Tick).
pub fn battery_text(no_battery: bool, percent: u8) -> String {
    if no_battery || percent > 100 {
        return String::new();
    }
    format!("{percent}%")
}

pub fn gb(bytes: u64) -> f64 {
    bytes as f64 / 1_073_741_824.0
}

/// CPU load from two GetSystemTimes samples (kernel time includes idle).
pub fn cpu_percent(prev: (u64, u64), now: (u64, u64)) -> f64 {
    let d_total = now.1.saturating_sub(prev.1);
    let d_idle = now.0.saturating_sub(prev.0);
    if d_total == 0 { 0.0 } else { (100.0 * d_total.saturating_sub(d_idle) as f64 / d_total as f64).clamp(0.0, 100.0) }
}

// ---------- adapters, battery ----------

pub fn adapters() -> Vec<(u32, bool, bool)> {
    let mut out = Vec::new();
    unsafe {
        let mut size = 16 * 1024u32;
        let mut buf = vec![0u8; size as usize];
        let mut rc = GetAdaptersAddresses(0, GAA_FLAG_INCLUDE_GATEWAYS, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size);
        if rc == 111 {
            buf = vec![0u8; size as usize];
            rc = GetAdaptersAddresses(0, GAA_FLAG_INCLUDE_GATEWAYS, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size);
        }
        if rc != 0 {
            return out;
        }
        let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !p.is_null() {
            let a = &*p;
            out.push((a.IfType, a.OperStatus.0 == 1, !a.FirstGatewayAddress.is_null()));
            p = a.Next;
        }
    }
    out
}

/// (no battery, percent, on the charger)
pub fn power_status() -> (bool, u8, bool) {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe {
        if GetSystemPowerStatus(&mut s).is_err() {
            return (true, 255, false);
        }
    }
    (s.BatteryFlag & 128 != 0, s.BatteryLifePercent, s.ACLineStatus == 1)
}

// ---------- volume (Core Audio) ----------

thread_local! {
    static ENDPOINT: std::cell::RefCell<Option<IAudioEndpointVolume>> = const { std::cell::RefCell::new(None) };
}

/// Re-reads the default output (it may have changed: headset, USB). UI thread (COM apartment).
pub fn volume_reload() {
    let ep = unsafe {
        (|| -> windows::core::Result<IAudioEndpointVolume> {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
        })()
        .ok()
    };
    ENDPOINT.set(ep);
}

pub fn volume_level() -> f64 {
    ENDPOINT.with_borrow(|e| e.as_ref().and_then(|e| unsafe { e.GetMasterVolumeLevelScalar().ok() }).unwrap_or(0.0) as f64)
}

pub fn volume_set(v: f64) {
    ENDPOINT.with_borrow(|e| {
        if let Some(e) = e {
            unsafe {
                let _ = e.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0) as f32, &GUID::zeroed());
            }
        }
    });
}

pub fn volume_muted() -> bool {
    ENDPOINT.with_borrow(|e| e.as_ref().and_then(|e| unsafe { e.GetMute().ok() }).is_some_and(|m| m.as_bool()))
}

pub fn volume_set_muted(m: bool) {
    ENDPOINT.with_borrow(|e| {
        if let Some(e) = e {
            unsafe {
                let _ = e.SetMute(m, &GUID::zeroed());
            }
        }
    });
}

// ---------- brightness (DDC/CI) ----------

mod ddc {
    use super::*;
    use windows::Win32::Devices::Display::{
        DestroyPhysicalMonitor, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR, PHYSICAL_MONITOR,
        SetMonitorBrightness,
    };
    use windows::Win32::Foundation::{LPARAM as LP, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    use windows::core::BOOL;

    /// Physical monitor handles that answered DDC/CI, with their (min, max).
    pub static MONITORS: Mutex<Vec<(isize, u32, u32)>> = Mutex::new(Vec::new());

    unsafe extern "system" fn each(hmon: HMONITOR, _: HDC, _: *mut RECT, lp: LP) -> BOOL {
        unsafe {
            let first = &mut *(lp.0 as *mut Option<f64>);
            let mut n = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut n).is_err() || n == 0 {
                return BOOL(1);
            }
            let mut arr = vec![PHYSICAL_MONITOR::default(); n as usize];
            if GetPhysicalMonitorsFromHMONITOR(hmon, &mut arr).is_err() {
                return BOOL(1);
            }
            let Ok(mut list) = MONITORS.lock() else { return BOOL(1) };
            for pm in arr {
                let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
                if GetMonitorBrightness(pm.hPhysicalMonitor, &mut min, &mut cur, &mut max) != 0 && max > min {
                    list.push((pm.hPhysicalMonitor.0 as isize, min, max));
                    first.get_or_insert((cur - min) as f64 / (max - min) as f64);
                } else {
                    let _ = DestroyPhysicalMonitor(pm.hPhysicalMonitor);
                }
            }
        }
        BOOL(1)
    }

    /// Finds the monitors that answer DDC/CI and returns the first one's brightness (0..1). Each call talks to the monitor (~40 ms).
    pub fn load() -> Option<f64> {
        if let Ok(mut list) = MONITORS.lock() {
            for (h, _, _) in list.drain(..) {
                unsafe {
                    let _ = DestroyPhysicalMonitor(windows::Win32::Foundation::HANDLE(h as *mut _));
                }
            }
        }
        let mut first: Option<f64> = None;
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(each), LP(&mut first as *mut _ as isize));
        }
        first
    }

    pub fn set(level: f64) {
        let Ok(list) = MONITORS.lock() else { return };
        for &(h, min, max) in list.iter() {
            let v = min + ((max - min) as f64 * level.clamp(0.0, 1.0)).round() as u32;
            unsafe {
                SetMonitorBrightness(windows::Win32::Foundation::HANDLE(h as *mut _), v);
            }
        }
    }
}

/// Brightness of the first monitor that answers DDC/CI, `None` when none does. Blocks: call from a worker.
pub fn brightness_load() -> Option<f64> {
    ddc::load()
}

static BRIGHT_TARGET: AtomicU64 = AtomicU64::new(0);
static BRIGHT_WORKER: AtomicBool = AtomicBool::new(false);

/// DDC/CI is slow: one background worker applies only the latest value (C#: ControlCenter.SetBrightness).
pub fn brightness_set(v: f64) {
    BRIGHT_TARGET.store(v.to_bits(), Ordering::SeqCst);
    if BRIGHT_WORKER.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let mut applied = f64::NAN;
        loop {
            let t = f64::from_bits(BRIGHT_TARGET.load(Ordering::SeqCst));
            if t == applied {
                break;
            }
            ddc::set(t);
            applied = t;
        }
        BRIGHT_WORKER.store(false, Ordering::SeqCst);
    });
}

// ---------- dark mode, keep awake, power ----------

const PERSONALIZE: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");

pub fn dark_mode() -> bool {
    let mut v = 1u32;
    let mut size = 4u32;
    unsafe {
        let rc = RegGetValueW(HKEY_CURRENT_USER, PERSONALIZE, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as *mut _), Some(&mut size));
        rc.is_ok() && v == 0
    }
}

pub fn set_dark_mode(on: bool) {
    let v: u32 = if on { 0 } else { 1 };
    unsafe {
        for name in [w!("AppsUseLightTheme"), w!("SystemUsesLightTheme")] {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, PERSONALIZE, name, REG_DWORD.0, Some(&v as *const _ as *const _), 4);
        }
        // tell the open apps the theme changed
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(w!("ImmersiveColorSet").0 as isize), SMTO_ABORTIFHUNG, 200, None);
    }
}

/// Keeps the PC and the screen awake while on. Per thread: call from the UI thread, always.
pub fn keep_awake(on: bool) {
    unsafe {
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS });
    }
}

pub fn power_lock() {
    unsafe {
        let _ = LockWorkStation();
    }
}

pub fn power_sleep() {
    unsafe {
        let _ = SetSuspendState(false, false, false);
    }
}

pub fn power_restart() {
    shutdown("/r /t 0");
}

pub fn power_off() {
    shutdown("/s /t 0");
}

fn shutdown(args: &str) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("shutdown").raw_arg(args).creation_flags(0x0800_0000).spawn();
}

/// ShellExecute for ms-settings:, taskmgr.exe and the like.
pub fn launch(target: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let t: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
    unsafe {
        ShellExecuteW(Some(HWND::default()), w!("open"), PCWSTR(t.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

// ---------- CPU, memory, GPU ----------

#[derive(Clone, Copy, Default)]
pub struct Stats {
    pub cpu: f64,
    pub mem_used_gb: f64,
    pub mem_total_gb: f64,
    pub gpu: Option<f64>,
    pub ready: bool,
}

pub static STATS: Mutex<Stats> = Mutex::new(Stats { cpu: 0.0, mem_used_gb: 0.0, mem_total_gb: 0.0, gpu: None, ready: false });
static STATS_ON: AtomicBool = AtomicBool::new(false);
static STATS_THREAD: AtomicBool = AtomicBool::new(false);

pub fn stats() -> Stats {
    STATS.lock().map(|s| *s).unwrap_or_default()
}

/// Sampling runs only while the control center is open.
pub fn stats_start() {
    STATS_ON.store(true, Ordering::SeqCst);
    if STATS_THREAD.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let publish = |cpu: f64, gpu: Option<f64>| {
            let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
            unsafe {
                let _ = GlobalMemoryStatusEx(&mut m);
            }
            if let Ok(mut s) = STATS.lock() {
                *s = Stats { cpu, mem_used_gb: gb(m.ullTotalPhys - m.ullAvailPhys), mem_total_gb: gb(m.ullTotalPhys), gpu, ready: true };
            }
        };
        // the first CPU sample needs a second one: a quick one so the panel fills almost at once, before the GPU query
        // (slow to build, it expands over every process) holds things up
        let mut prev = cpu_times();
        std::thread::sleep(std::time::Duration::from_millis(250));
        let now = cpu_times();
        publish(cpu_percent(prev, now), None);
        prev = now;
        let mut gpu = gpu::Gpu::new();
        while STATS_ON.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(1000));
            let now = cpu_times();
            let cpu = cpu_percent(prev, now);
            prev = now;
            publish(cpu, gpu.sample());
        }
        STATS_THREAD.store(false, Ordering::SeqCst);
    });
}

pub fn stats_stop() {
    STATS_ON.store(false, Ordering::SeqCst);
}

fn cpu_times() -> (u64, u64) {
    let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u));
    }
    let q = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
    (q(i), q(k) + q(u))
}

mod gpu {
    use std::time::{Duration, Instant};
    use windows::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };
    use windows::core::w;

    /// GPU 3D engine load from the "GPU Engine" counters. The wildcard expands when the counter is added, so the query is rebuilt every 10 s
    /// (apps come and go). ponytail: ETW would be exact but heavy.
    pub struct Gpu {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
        built: Instant,
    }

    impl Gpu {
        pub fn new() -> Gpu {
            let mut g = Gpu { query: PDH_HQUERY::default(), counter: PDH_HCOUNTER::default(), built: Instant::now() - Duration::from_secs(60) };
            g.rebuild();
            g
        }

        fn rebuild(&mut self) {
            unsafe {
                if !self.query.is_invalid() {
                    PdhCloseQuery(self.query);
                }
                self.query = PDH_HQUERY::default();
                self.counter = PDH_HCOUNTER::default();
                let mut q = PDH_HQUERY::default();
                if PdhOpenQueryW(None, 0, &mut q) != 0 {
                    return;
                }
                let mut c = PDH_HCOUNTER::default();
                if PdhAddEnglishCounterW(q, w!(r"\GPU Engine(*engtype_3D)\Utilization Percentage"), 0, &mut c) != 0 {
                    PdhCloseQuery(q);
                    return;
                }
                PdhCollectQueryData(q); // the first sample is always 0
                self.query = q;
                self.counter = c;
                self.built = Instant::now();
            }
        }

        pub fn sample(&mut self) -> Option<f64> {
            if self.built.elapsed() > Duration::from_secs(10) {
                self.rebuild();
                return None;
            }
            if self.query.is_invalid() {
                return None;
            }
            unsafe {
                if PdhCollectQueryData(self.query) != 0 {
                    return None;
                }
                let (mut bytes, mut count) = (0u32, 0u32);
                PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None);
                if bytes == 0 {
                    return None;
                }
                // u64 backing keeps the items 8-aligned
                let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
                let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, Some(items)) != 0 {
                    return None;
                }
                let sum: f64 = (0..count as usize).map(|i| (*items.add(i)).FmtValue.Anonymous.doubleValue).sum();
                Some(sum.clamp(0.0, 100.0))
            }
        }
    }

    impl Drop for Gpu {
        fn drop(&mut self) {
            if !self.query.is_invalid() {
                unsafe {
                    PdhCloseQuery(self.query);
                }
            }
        }
    }
}

// ---------- radios, network name, output device (WinRT) ----------

#[derive(Clone, Default)]
pub struct Wireless {
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub network_name: Option<String>,
    pub device: Option<String>,
    pub ready: bool,
}

pub static WIRELESS: Mutex<Wireless> = Mutex::new(Wireless { wifi: None, bluetooth: None, network_name: None, device: None, ready: false });
static WIRELESS_BUSY: AtomicBool = AtomicBool::new(false);
/// Bumped when a worker finished, so the panel knows to redraw.
pub static WIRELESS_GEN: AtomicU64 = AtomicU64::new(0);

pub fn wireless() -> Wireless {
    WIRELESS.lock().map(|w| w.clone()).unwrap_or_default()
}

fn find_radio(kind: windows::Devices::Radios::RadioKind) -> Option<windows::Devices::Radios::Radio> {
    use windows::Devices::Radios::{Radio, RadioAccessStatus};
    if Radio::RequestAccessAsync().ok()?.join().ok()? != RadioAccessStatus::Allowed {
        return None;
    }
    Radio::GetRadiosAsync().ok()?.join().ok()?.into_iter().find(|r| r.Kind().ok() == Some(kind))
}

/// Re-reads the radios, the network name and the output device's name on a worker; `toggle` flips one first.
pub fn wireless_refresh(toggle: Option<windows::Devices::Radios::RadioKind>, airplane: bool) {
    if WIRELESS_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        use windows::Devices::Radios::{RadioKind, RadioState};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let wifi = find_radio(RadioKind::WiFi);
        let bt = find_radio(RadioKind::Bluetooth);
        let flip = |r: &windows::Devices::Radios::Radio| {
            if let (Ok(st), true) = (r.State(), true) {
                let _ = r.SetStateAsync(if st == RadioState::On { RadioState::Off } else { RadioState::On }).and_then(|a| a.join());
            }
        };
        if airplane {
            // C#: every radio that is on goes off; when none is on, all go on
            let radios: Vec<_> = [&wifi, &bt].into_iter().flatten().collect();
            let any_on = radios.iter().any(|r| r.State().ok() == Some(RadioState::On));
            for r in radios {
                if (r.State().ok() == Some(RadioState::On)) == any_on {
                    flip(r);
                }
            }
        } else if let Some(kind) = toggle {
            if let Some(r) = if kind == RadioKind::WiFi { &wifi } else { &bt } {
                flip(r);
            }
        }
        let on = |r: &Option<windows::Devices::Radios::Radio>| r.as_ref().and_then(|r| r.State().ok()).map(|s| s == RadioState::On);
        let name = windows::Networking::Connectivity::NetworkInformation::GetInternetConnectionProfile()
            .ok()
            .and_then(|p| p.ProfileName().ok())
            .map(|h| h.to_string());
        let device = (|| {
            use windows::Devices::Enumeration::DeviceInformation;
            use windows::Media::Devices::{AudioDeviceRole, MediaDevice};
            let id = MediaDevice::GetDefaultAudioRenderId(AudioDeviceRole::Default).ok()?;
            Some(DeviceInformation::CreateFromIdAsync(&id).ok()?.join().ok()?.Name().ok()?.to_string())
        })();
        if let Ok(mut s) = WIRELESS.lock() {
            *s = Wireless { wifi: on(&wifi), bluetooth: on(&bt), network_name: name, device, ready: true };
        }
        WIRELESS_GEN.fetch_add(1, Ordering::SeqCst);
        WIRELESS_BUSY.store(false, Ordering::SeqCst);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_icon_has_three_steps() {
        assert_eq!(sound_icon(0.0), Icon::VolumeX);
        assert_eq!(sound_icon(0.2), Icon::Volume1);
        assert_eq!(sound_icon(0.5), Icon::Volume2);
        assert_eq!(sound_icon(0.9), Icon::Volume2);
    }

    #[test]
    fn cable_beats_wifi_and_loopback_does_not_count() {
        let wifi = (71, true, true);
        let eth = (6, true, true);
        let lo = (24, true, true);
        let tun = (131, true, true);
        assert_eq!(net_kind(&[wifi, eth]), Net::Wired);
        assert_eq!(net_kind(&[wifi]), Net::Wifi);
        assert_eq!(net_kind(&[lo, tun]), Net::Offline);
        assert_eq!(net_kind(&[(6, false, true), (6, true, false)]), Net::Offline);
        assert_eq!(net_kind(&[]), Net::Offline);
    }

    #[test]
    fn control_center_takes_the_first_usable_adapter() {
        assert_eq!(net_first(&[(71, true, true), (6, true, true)]), Net::Wifi);
        assert_eq!(net_first(&[(24, true, true), (6, true, true)]), Net::Wired);
    }

    #[test]
    fn battery_text_follows_the_bar() {
        assert_eq!(battery_text(true, 80), "");
        assert_eq!(battery_text(false, 73), "73%");
        assert_eq!(battery_text(false, 255), "");
    }

    #[test]
    fn cpu_percent_is_busy_over_total() {
        assert_eq!(cpu_percent((100, 1000), (300, 2000)), 80.0);
        assert_eq!(cpu_percent((0, 0), (0, 0)), 0.0);
    }
}
