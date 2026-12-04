use std::{fs, path::Path, process::Command};

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Cpu,
}

impl GpuVendor {
    pub fn as_str(&self) -> &'static str {
        match self {
            GpuVendor::Nvidia => "nvidia",
            GpuVendor::Amd => "amd",
            GpuVendor::Intel => "intel",
            GpuVendor::Cpu => "cpu",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HardwareProfile {
    pub cpu_physical_cores: usize,
    pub cpu_logical_threads: usize,
    pub gpu_vendor: GpuVendor,
    pub gpu_name: String,
    pub hwaccel_mode: &'static str,
    pub ffmpeg_hwaccel: Option<&'static str>,
    pub ffmpeg_hwaccel_device: Option<String>,
}

pub fn parse_pci_vendor_id(raw: &str) -> Option<GpuVendor> {
    let norm = raw.trim().to_ascii_lowercase();
    match norm.as_str() {
        "0x10de" => Some(GpuVendor::Nvidia),
        "0x1002" => Some(GpuVendor::Amd),
        "0x8086" => Some(GpuVendor::Intel),
        _ => None,
    }
}

pub fn parse_ffmpeg_hwaccels_output(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_section = false;
    for line in raw.lines() {
        let t = line.trim().to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("hardware acceleration methods") {
            in_section = true;
            continue;
        }
        if in_section || (!t.contains(' ') && t.len() <= 24) {
            out.push(t);
        }
    }
    out
}

fn scan_pci_gpu_vendors() -> Vec<GpuVendor> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/bus/pci/devices") else {
        return found;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let class_ok = fs::read_to_string(p.join("class"))
            .map(|c| {
                let t = c.trim().to_ascii_lowercase();
                // PCI class 0x03xxxx = Display controller (VGA / 3D / Display)
                t.starts_with("0x03")
            })
            .unwrap_or(false);
        if !class_ok {
            continue;
        }
        if let Ok(vendor_raw) = fs::read_to_string(p.join("vendor")) {
            if let Some(v) = parse_pci_vendor_id(&vendor_raw) {
                if !found.contains(&v) {
                    found.push(v);
                }
            }
        }
    }
    found
}

fn has_nvidia_device() -> bool {
    Path::new("/dev/nvidia0").exists()
        || Path::new("/dev/nvidiactl").exists()
        || Path::new("/proc/driver/nvidia/version").exists()
        || Path::new("/usr/lib/x86_64-linux-gnu/libcuda.so.1").exists()
        || Path::new("/usr/lib/x86_64-linux-gnu/libnvcuvid.so.1").exists()
}

fn find_dri_render_node() -> Option<String> {
    let preferred = Path::new("/dev/dri/renderD128");
    if preferred.exists() {
        return Some(preferred.to_string_lossy().into_owned());
    }
    let Ok(entries) = fs::read_dir("/dev/dri") else {
        return None;
    };
    let mut nodes: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("renderD") {
                Some(e.path().to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    nodes.sort();
    nodes.into_iter().next()
}

fn query_ffmpeg_hwaccels(ffmpeg_bin: &str) -> Vec<String> {
    let Ok(out) = Command::new(ffmpeg_bin)
        .args(["-hide_banner", "-hwaccels"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let txt = String::from_utf8_lossy(&out.stdout);
    parse_ffmpeg_hwaccels_output(&txt)
}

pub fn detect_hardware_profile(ffmpeg_bin: &str) -> HardwareProfile {
    let cpu_physical_cores = num_cpus::get_physical().max(1);
    let cpu_logical_threads = num_cpus::get().max(cpu_physical_cores);
    let requested = std::env::var("RTSP_HWACCEL")
        .unwrap_or_else(|_| "auto".to_string())
        .trim()
        .to_ascii_lowercase();

    if matches!(requested.as_str(), "cpu" | "off" | "none" | "0" | "false") {
        return HardwareProfile {
            cpu_physical_cores,
            cpu_logical_threads,
            gpu_vendor: GpuVendor::Cpu,
            gpu_name: "CPU Only (RTSP_HWACCEL=cpu)".to_string(),
            hwaccel_mode: "cpu",
            ffmpeg_hwaccel: None,
            ffmpeg_hwaccel_device: None,
        };
    }

    let pci_vendors = scan_pci_gpu_vendors();
    let has_nv = has_nvidia_device() || pci_vendors.contains(&GpuVendor::Nvidia);
    let dri_node = find_dri_render_node();
    let has_amd = Path::new("/dev/kfd").exists() || pci_vendors.contains(&GpuVendor::Amd);
    let has_intel = pci_vendors.contains(&GpuVendor::Intel);
    let ff_accels = query_ffmpeg_hwaccels(ffmpeg_bin);
    let ff_has_cuda = ff_accels.iter().any(|a| a == "cuda" || a == "nvdec");
    let ff_has_vaapi = ff_accels.iter().any(|a| a == "vaapi");

    let want_nvidia = requested == "nvidia" || requested == "cuda" || (requested == "auto" && has_nv);
    if want_nvidia && (has_nv || requested == "nvidia" || requested == "cuda") {
        let hw = if ff_has_cuda && has_nvidia_device() {
            Some("cuda")
        } else {
            None
        };
        let label = if hw.is_some() {
            "NVIDIA GPU (NVDEC/CUDA siap)"
        } else {
            "NVIDIA GPU terdeteksi (driver container tidak lengkap — fallback CPU)"
        };
        return HardwareProfile {
            cpu_physical_cores,
            cpu_logical_threads,
            gpu_vendor: GpuVendor::Nvidia,
            gpu_name: label.to_string(),
            hwaccel_mode: if hw.is_some() { "nvidia_cuda" } else { "cpu" },
            ffmpeg_hwaccel: hw,
            ffmpeg_hwaccel_device: None,
        };
    }

    let want_amd = requested == "amd" || requested == "vaapi" || (requested == "auto" && has_amd);
    if want_amd && (has_amd || (requested == "vaapi" && dri_node.is_some())) {
        let hw = if ff_has_vaapi && dri_node.is_some() {
            Some("vaapi")
        } else {
            None
        };
        let label = if hw.is_some() {
            "AMD GPU (VA-API hardware decode siap)"
        } else {
            "AMD GPU terdeteksi (/dev/dri tidak terpasang — fallback CPU)"
        };
        return HardwareProfile {
            cpu_physical_cores,
            cpu_logical_threads,
            gpu_vendor: GpuVendor::Amd,
            gpu_name: label.to_string(),
            hwaccel_mode: if hw.is_some() { "amd_vaapi" } else { "cpu" },
            ffmpeg_hwaccel: hw,
            ffmpeg_hwaccel_device: if hw.is_some() { dri_node } else { None },
        };
    }

    if requested == "auto" && has_intel && dri_node.is_some() && ff_has_vaapi {
        return HardwareProfile {
            cpu_physical_cores,
            cpu_logical_threads,
            gpu_vendor: GpuVendor::Intel,
            gpu_name: "Intel GPU / iGPU (VA-API hardware decode siap)".to_string(),
            hwaccel_mode: "intel_vaapi",
            ffmpeg_hwaccel: Some("vaapi"),
            ffmpeg_hwaccel_device: dri_node,
        };
    }

    HardwareProfile {
        cpu_physical_cores,
        cpu_logical_threads,
        gpu_vendor: GpuVendor::Cpu,
        gpu_name: format!("CPU ({} core / {} thread)", cpu_physical_cores, cpu_logical_threads),
        hwaccel_mode: "cpu",
        ffmpeg_hwaccel: None,
        ffmpeg_hwaccel_device: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_pci_vendor_id_recognizes_nvidia_amd_intel() {
        assert_eq!(parse_pci_vendor_id("0x10de\n"), Some(GpuVendor::Nvidia));
        assert_eq!(parse_pci_vendor_id("0x1002"), Some(GpuVendor::Amd));
        assert_eq!(parse_pci_vendor_id("0x8086"), Some(GpuVendor::Intel));
        assert_eq!(parse_pci_vendor_id("0x1234"), None);
    }

    #[test]
    fn test_parse_ffmpeg_hwaccels_output_extracts_methods() {
        let sample = "Hardware acceleration methods:\nvdpau\ncuda\nvaapi\nqsv\n";
        let list = parse_ffmpeg_hwaccels_output(sample);
        assert!(list.contains(&"cuda".to_string()));
        assert!(list.contains(&"vaapi".to_string()));
        assert!(list.contains(&"qsv".to_string()));
    }
}
