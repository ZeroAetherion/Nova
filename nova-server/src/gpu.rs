//! Which GPU encodes, and with which vendor's encoder.
//!
//! `[stream] encoder` in nova.toml is `"auto"` (default), `"nvenc"`, `"amf"` or
//! `"qsv"`. The choice has to be made where the process's ONE D3D11 device is
//! created (`WgcCapturer::create_d3d11_device`): capture and encode share that
//! device for the whole Worker lifetime, and a hardware encoder can only encode
//! textures that live on its own GPU. So this module decides the ADAPTER, and
//! `encoder.rs` then reads the backend straight off the device's vendor.
//!
//! * `auto`: the system's default adapter (the one Nova has always used) when
//!   its vendor's encoder runtime is installed — on an NVIDIA PC that is the
//!   untouched NVENC path, created exactly as before. Otherwise the first
//!   adapter, NVIDIA → AMD → Intel, whose runtime IS installed.
//! * an explicit backend: the first adapter of that vendor with its runtime
//!   installed. None found falls back to `auto`, loudly.
//!
//! Capturing on one GPU and encoding on another works because both capture
//! backends already copy across adapters: WGC delivers frames on whatever
//! device the frame pool was made with, and DDA's secure-desktop thread copies
//! through system memory into the encoder's device.

use std::sync::{Mutex, OnceLock};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
};

pub const VENDOR_NVIDIA: u32 = 0x10DE;
pub const VENDOR_AMD: u32 = 0x1002;
pub const VENDOR_INTEL: u32 = 0x8086;

/// What nova.toml asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderPref {
    Auto,
    Nvenc,
    Amf,
    Qsv,
}

impl EncoderPref {
    /// `None` for a value that is not one of the four, so the caller can say so.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "nvenc" | "nvidia" => Some(Self::Nvenc),
            "amf" | "amd" | "vce" | "vcn" => Some(Self::Amf),
            "qsv" | "intel" | "vpl" | "quicksync" => Some(Self::Qsv),
            _ => None,
        }
    }
}

/// A hardware encoder implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Nvenc,
    Amf,
    Qsv,
}

impl Backend {
    pub fn for_vendor(vendor: u32) -> Option<Self> {
        match vendor {
            VENDOR_NVIDIA => Some(Self::Nvenc),
            VENDOR_AMD => Some(Self::Amf),
            VENDOR_INTEL => Some(Self::Qsv),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Nvenc => "NVENC",
            Self::Amf => "AMF",
            Self::Qsv => "QSV",
        }
    }

    fn of_pref(pref: EncoderPref) -> Option<Self> {
        match pref {
            EncoderPref::Auto => None,
            EncoderPref::Nvenc => Some(Self::Nvenc),
            EncoderPref::Amf => Some(Self::Amf),
            EncoderPref::Qsv => Some(Self::Qsv),
        }
    }
}

/// One hardware DXGI adapter, in `EnumAdapters1` order.
#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub index: u32,
    pub vendor: u32,
    pub name: String,
}

/// Where the D3D11 device goes and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// `None` = the system default adapter, created exactly as Nova always has.
    pub adapter: Option<u32>,
    pub backend: Option<Backend>,
    pub reason: String,
}

/// The decision, separated from Windows so it can be tested. `runtime_ok`
/// answers whether a backend's vendor runtime is installed.
pub fn choose(pref: EncoderPref, adapters: &[AdapterInfo], runtime_ok: impl Fn(Backend) -> bool) -> Choice {
    choose_dyn(pref, adapters, &runtime_ok)
}

fn choose_dyn(pref: EncoderPref, adapters: &[AdapterInfo], runtime_ok: &dyn Fn(Backend) -> bool) -> Choice {
    let usable = |a: &AdapterInfo| Backend::for_vendor(a.vendor).filter(|b| runtime_ok(*b));
    let pick = |a: &AdapterInfo, b: Backend, reason: String| Choice {
        // Adapter 0 IS the system default; keep the default creation path for
        // it so an NVIDIA PC's device is built byte-for-byte as before.
        adapter: (a.index != 0).then_some(a.index),
        backend: Some(b),
        reason,
    };

    if let Some(want) = Backend::of_pref(pref) {
        if let Some(a) = adapters.iter().find(|a| usable(a) == Some(want)) {
            return pick(a, want, format!("nova.toml asks for {} — using \"{}\"", want.name(), a.name));
        }
        let mut auto = choose_dyn(EncoderPref::Auto, adapters, runtime_ok);
        auto.reason = format!(
            "nova.toml asks for {} but no adapter with its runtime is installed — {}",
            want.name(),
            auto.reason
        );
        return auto;
    }

    if let Some(a) = adapters.first() {
        if let Some(b) = usable(a) {
            return pick(a, b, format!("the default adapter \"{}\" has {}", a.name, b.name()));
        }
    }
    for vendor in [VENDOR_NVIDIA, VENDOR_AMD, VENDOR_INTEL] {
        if let Some(a) = adapters.iter().find(|a| a.vendor == vendor) {
            if let Some(b) = usable(a) {
                return pick(a, b, format!("the default adapter has no encoder runtime — \"{}\" has {}", a.name, b.name()));
            }
        }
    }
    Choice {
        adapter: None,
        backend: adapters.first().and_then(|a| Backend::for_vendor(a.vendor)),
        reason: "no adapter with an installed NVENC/AMF/QSV runtime — keeping the default adapter".into(),
    }
}

// ── Process state ───────────────────────────────────────────────────────────

static PREF: Mutex<EncoderPref> = Mutex::new(EncoderPref::Auto);
static CHOICE: OnceLock<(Choice, Option<IDXGIAdapter1>)> = OnceLock::new();

/// Record `[stream] encoder`. Must run before the first D3D11 device is made
/// (both capture loops call it from `apply_encoder_tuning`); later calls are
/// accepted but cannot move an existing device.
pub fn set_encoder_preference(value: &str) {
    let pref = EncoderPref::parse(value).unwrap_or_else(|| {
        println!("⚠️  nova.toml: encoder = \"{value}\" is not one of auto/nvenc/amf/qsv — using auto");
        EncoderPref::Auto
    });
    *PREF.lock().unwrap_or_else(|p| p.into_inner()) = pref;
    if CHOICE.get().is_some() {
        println!("⚠️  encoder = \"{value}\" set after the GPU was chosen — it applies from the next Worker start");
    }
}

/// Every hardware adapter, in DXGI order (index 0 = the system default).
pub fn enumerate_adapters() -> Vec<(AdapterInfo, IDXGIAdapter1)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        let mut i = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            if let Ok(d) = adapter.GetDesc1() {
                let software = (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
                if !software {
                    let len = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                    out.push((
                        AdapterInfo {
                            index: i,
                            vendor: d.VendorId,
                            name: String::from_utf16_lossy(&d.Description[..len]),
                        },
                        adapter,
                    ));
                }
            }
            i += 1;
        }
    }
    out
}

/// Whether a backend's runtime DLL can be loaded on this PC.
pub fn runtime_available(backend: Backend) -> bool {
    match backend {
        Backend::Nvenc => crate::encoder::nvenc_runtime_available(),
        Backend::Amf => crate::encoder::hw_runtime_available(Backend::Amf),
        Backend::Qsv => crate::encoder::hw_runtime_available(Backend::Qsv),
    }
}

/// The adapter the process's D3D11 device must be created on: `None` = the
/// system default (unchanged behaviour). Decided once, logged once.
pub fn encoder_adapter() -> Option<IDXGIAdapter1> {
    CHOICE
        .get_or_init(|| {
            let pref = *PREF.lock().unwrap_or_else(|p| p.into_inner());
            let adapters = enumerate_adapters();
            let infos: Vec<AdapterInfo> = adapters.iter().map(|(a, _)| a.clone()).collect();
            for a in &infos {
                println!(
                    "🖥️  GPU {}: \"{}\" vendor 0x{:04X}{}",
                    a.index,
                    a.name,
                    a.vendor,
                    Backend::for_vendor(a.vendor)
                        .map(|b| format!(" — {} runtime {}", b.name(), if runtime_available(b) { "installed" } else { "NOT installed" }))
                        .unwrap_or_default()
                );
            }
            let choice = choose(pref, &infos, runtime_available);
            println!(
                "🎛️  Encoder GPU: {} ({:?}, {})",
                choice.adapter.map(|i| format!("adapter {i}")).unwrap_or_else(|| "system default adapter".into()),
                choice.backend.map(Backend::name).unwrap_or("no known encoder"),
                choice.reason
            );
            let adapter = choice
                .adapter
                .and_then(|i| adapters.iter().find(|(a, _)| a.index == i).map(|(_, h)| h.clone()));
            (choice, adapter)
        })
        .1
        .clone()
}

/// The PCI vendor id of the adapter a D3D11 device lives on.
pub fn device_vendor(device: &ID3D11Device) -> Option<u32> {
    unsafe {
        let dxgi: IDXGIDevice = device.cast().ok()?;
        let adapter = dxgi.GetAdapter().ok()?;
        Some(adapter.GetDesc().ok()?.VendorId)
    }
}

/// The adapter of the first hardware GPU from `vendor`, for tests and probes.
#[allow(dead_code)]
pub fn first_adapter_of(vendor: u32) -> Option<(AdapterInfo, IDXGIAdapter1)> {
    enumerate_adapters().into_iter().find(|(a, _)| a.vendor == vendor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(index: u32, vendor: u32, name: &str) -> AdapterInfo {
        AdapterInfo { index, vendor, name: name.into() }
    }

    fn all(_: Backend) -> bool { true }

    #[test]
    fn parse_accepts_the_four_values_and_common_aliases() {
        assert_eq!(EncoderPref::parse("auto"), Some(EncoderPref::Auto));
        assert_eq!(EncoderPref::parse(""), Some(EncoderPref::Auto));
        assert_eq!(EncoderPref::parse(" NVENC "), Some(EncoderPref::Nvenc));
        assert_eq!(EncoderPref::parse("amf"), Some(EncoderPref::Amf));
        assert_eq!(EncoderPref::parse("QSV"), Some(EncoderPref::Qsv));
        assert_eq!(EncoderPref::parse("intel"), Some(EncoderPref::Qsv));
        assert_eq!(EncoderPref::parse("x264"), None);
    }

    /// The NVIDIA dev box with its Radeon iGPU enabled: auto must keep the
    /// RTX on the default creation path, i.e. the NVENC session of before.
    #[test]
    fn auto_on_an_nvidia_default_keeps_the_default_device() {
        let gpus = [gpu(0, VENDOR_NVIDIA, "RTX 5070"), gpu(1, VENDOR_AMD, "Radeon iGPU")];
        let c = choose(EncoderPref::Auto, &gpus, all);
        assert_eq!(c.adapter, None);
        assert_eq!(c.backend, Some(Backend::Nvenc));
    }

    #[test]
    fn explicit_amf_moves_the_device_to_the_amd_adapter() {
        let gpus = [gpu(0, VENDOR_NVIDIA, "RTX 5070"), gpu(1, VENDOR_AMD, "Radeon iGPU")];
        let c = choose(EncoderPref::Amf, &gpus, all);
        assert_eq!(c.adapter, Some(1));
        assert_eq!(c.backend, Some(Backend::Amf));
    }

    #[test]
    fn explicit_backend_without_its_runtime_falls_back_to_auto() {
        let gpus = [gpu(0, VENDOR_NVIDIA, "RTX 5070"), gpu(1, VENDOR_AMD, "Radeon iGPU")];
        let c = choose(EncoderPref::Amf, &gpus, |b| b != Backend::Amf);
        assert_eq!(c.adapter, None);
        assert_eq!(c.backend, Some(Backend::Nvenc));
        assert!(c.reason.contains("no adapter with its runtime"), "{}", c.reason);
    }

    #[test]
    fn explicit_backend_with_no_such_gpu_falls_back_to_auto() {
        let gpus = [gpu(0, VENDOR_NVIDIA, "RTX 5070")];
        let c = choose(EncoderPref::Qsv, &gpus, all);
        assert_eq!((c.adapter, c.backend), (None, Some(Backend::Nvenc)));
    }

    #[test]
    fn amd_only_and_intel_only_pcs_pick_their_own_encoder() {
        let c = choose(EncoderPref::Auto, &[gpu(0, VENDOR_AMD, "RX 7800 XT")], all);
        assert_eq!((c.adapter, c.backend), (None, Some(Backend::Amf)));
        let c = choose(EncoderPref::Auto, &[gpu(0, VENDOR_INTEL, "Arc A770")], all);
        assert_eq!((c.adapter, c.backend), (None, Some(Backend::Qsv)));
    }

    /// A laptop whose default adapter is an Intel iGPU without a usable
    /// runtime, with an NVIDIA dGPU beside it: auto moves to the dGPU.
    #[test]
    fn auto_skips_a_default_adapter_without_a_runtime() {
        let gpus = [gpu(0, VENDOR_INTEL, "UHD 620"), gpu(1, VENDOR_NVIDIA, "RTX 4060 Laptop")];
        let c = choose(EncoderPref::Auto, &gpus, |b| b != Backend::Qsv);
        assert_eq!((c.adapter, c.backend), (Some(1), Some(Backend::Nvenc)));
    }

    /// Order of preference when the default has nothing: NVIDIA, AMD, Intel.
    #[test]
    fn auto_fallback_order_is_nvidia_amd_intel() {
        let gpus = [
            gpu(0, 0x1414, "Microsoft Basic Render"),
            gpu(1, VENDOR_INTEL, "Iris Xe"),
            gpu(2, VENDOR_AMD, "Radeon 780M"),
        ];
        let c = choose(EncoderPref::Auto, &gpus, all);
        assert_eq!((c.adapter, c.backend), (Some(2), Some(Backend::Amf)));
    }

    #[test]
    fn nothing_usable_keeps_the_default_adapter() {
        let gpus = [gpu(0, VENDOR_NVIDIA, "GTX 1050")];
        let c = choose(EncoderPref::Auto, &gpus, |_| false);
        assert_eq!(c.adapter, None);
        assert_eq!(c.backend, Some(Backend::Nvenc));
        assert_eq!(choose(EncoderPref::Auto, &[], all).backend, None);
    }
}
