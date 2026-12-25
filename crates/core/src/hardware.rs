use serde::{Deserialize, Serialize};

pub const HARDWARE_CONTRACT_VERSION: &str = "cortana.hardware.v1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct HardwareReport {
    pub contract_version: String,
    pub os: String,
    pub arch: String,
    pub cpu: CpuInfo,
    pub memory: MemoryInfo,
    pub disk_available_bytes: Option<u64>,
    pub gpus: Vec<GpuInfo>,
    pub backends: Vec<BackendInfo>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct CpuInfo {
    pub model: Option<String>,
    pub logical_cores: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct MemoryInfo {
    pub total_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct GpuInfo {
    pub vendor: String,
    pub model: String,
    pub total_memory_bytes: Option<u64>,
    pub available_memory_bytes: Option<u64>,
    pub unified_memory: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
pub struct BackendInfo {
    pub name: String,
    pub availability: Availability,
    pub version: Option<String>,
}

#[derive(Default, Deserialize)]
struct ProbeEvidence {
    os: String,
    arch: String,
    cpu_model: Option<String>,
    logical_cores: usize,
    total_memory_bytes: Option<u64>,
    available_memory_bytes: Option<u64>,
    disk_available_bytes: Option<u64>,
    apple_displays: Option<String>,
    nvidia_csv: Option<String>,
    nvidia_status: Option<String>,
    amd_gpus: Vec<GpuInfo>,
    rocm_info: Option<String>,
    rocm_version: Option<String>,
    vulkan_summary: Option<String>,
    #[serde(default)]
    intel_compute_runtime: bool,
}

pub async fn probe(data_directory: &std::path::Path) -> HardwareReport {
    let mut directory = if data_directory.is_absolute() {
        data_directory.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|current| current.join(data_directory))
            .unwrap_or_else(|_| data_directory.to_path_buf())
    };
    while !directory.is_dir() && directory.pop() {}
    let mut evidence = ProbeEvidence {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        logical_cores: std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1),
        disk_available_bytes: fs2::available_space(&directory).ok(),
        ..Default::default()
    };
    if evidence.os == "macos" {
        let (cpu, pages, displays) = tokio::join!(
            probe_command(
                "/usr/sbin/sysctl",
                &["-n", "machdep.cpu.brand_string", "hw.memsize"]
            ),
            probe_command("/usr/bin/vm_stat", &[]),
            probe_command(
                "/usr/sbin/system_profiler",
                &["SPDisplaysDataType", "-json"]
            ),
        );
        if let Some(cpu) = cpu {
            let mut lines = cpu.lines();
            evidence.cpu_model = lines.next().map(str::to_owned);
            evidence.total_memory_bytes = lines.next().and_then(|s| s.trim().parse().ok());
        }
        evidence.available_memory_bytes = pages.as_deref().and_then(mac_available_memory);
        evidence.apple_displays = displays;
    } else if evidence.os == "linux" {
        if let Some(cpu) = read_small("/proc/cpuinfo") {
            evidence.cpu_model = cpu.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                matches!(key.trim(), "model name" | "Hardware").then(|| value.trim().to_owned())
            });
        }
        if let Some(memory) = read_small("/proc/meminfo") {
            evidence.total_memory_bytes = linux_memory_field(&memory, "MemTotal");
            evidence.available_memory_bytes = linux_memory_field(&memory, "MemAvailable");
        }
        let mut memory = MemoryInfo {
            total_bytes: evidence.total_memory_bytes,
            available_bytes: evidence.available_memory_bytes,
        };
        apply_linux_memory_limits(&mut memory);
        evidence.total_memory_bytes = memory.total_bytes;
        evidence.available_memory_bytes = memory.available_bytes;
        evidence.amd_gpus = linux_gpus().await;
        evidence.rocm_version = read_small("/opt/rocm/.info/version")
            .map(|version| bounded_label(&version))
            .filter(|version| is_version_label(version));
        evidence.intel_compute_runtime = linux_intel_compute_runtime();
    } else if evidence.os == "windows" {
        collect_windows(&mut evidence).await;
        evidence.intel_compute_runtime = std::env::var_os("SYSTEMROOT").is_some_and(|root| {
            std::path::Path::new(&root)
                .join("System32")
                .join("ze_loader.dll")
                .is_file()
        });
    }
    if matches!(evidence.os.as_str(), "linux" | "windows") {
        let (nvidia, status, rocm, vulkan) = tokio::join!(
            probe_command(
                "nvidia-smi",
                &[
                    "--query-gpu=name,memory.total,memory.free",
                    "--format=csv,noheader,nounits"
                ]
            ),
            probe_command("nvidia-smi", &[]),
            probe_command("rocminfo", &[]),
            probe_command("vulkaninfo", &["--summary"]),
        );
        evidence.nvidia_csv = nvidia;
        evidence.nvidia_status = status;
        evidence.rocm_info = rocm;
        evidence.vulkan_summary = vulkan;
    }
    from_evidence(evidence)
}

async fn probe_command(program: &str, arguments: &[&str]) -> Option<String> {
    probe_command_within(program, arguments, std::time::Duration::from_secs(2)).await
}

async fn probe_command_within(
    program: &str,
    arguments: &[&str],
    limit: std::time::Duration,
) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new(program)
        .args(arguments)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut output = child.stdout.take()?.take(64 * 1024 + 1);
    let result = tokio::time::timeout(limit, async {
        let mut bytes = Vec::new();
        output.read_to_end(&mut bytes).await.ok()?;
        if bytes.len() > 64 * 1024 {
            return None;
        }
        let status = child.wait().await.ok()?;
        status
            .success()
            .then(|| String::from_utf8(bytes).ok())
            .flatten()
    })
    .await;
    let _ = child.kill().await;
    result.ok().flatten()
}

fn read_small(path: impl AsRef<std::path::Path>) -> Option<String> {
    use std::io::Read;
    let mut output = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(64 * 1024)
        .read_to_string(&mut output)
        .ok()?;
    Some(output)
}

/// An installed Intel OpenCL ICD is the compute runtime OpenVINO's GPU plugin
/// loads; the pinned OpenVINO bundle ships the runtime but not this driver.
fn linux_intel_compute_runtime() -> bool {
    let Ok(entries) = std::fs::read_dir("/etc/OpenCL/vendors") else {
        return false;
    };
    entries.flatten().take(64).any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        name.contains("intel") && name.ends_with(".icd")
    })
}

fn is_version_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        && value.as_bytes()[0].is_ascii_digit()
}

fn linux_memory_field(raw: &str, field: &str) -> Option<u64> {
    let line = raw
        .lines()
        .find(|line| line.starts_with(&format!("{field}:")))?;
    let mut values = line.split_whitespace().skip(1);
    let number = values.next()?.parse::<u64>().ok()?;
    (values.next()? == "kB")
        .then(|| number.checked_mul(1024))
        .flatten()
}

fn apply_memory_limit(memory: &mut MemoryInfo, limit: Option<u64>, used: Option<u64>) {
    let Some(limit) = limit else {
        return;
    };
    memory.total_bytes = Some(memory.total_bytes.map_or(limit, |total| total.min(limit)));
    memory.available_bytes = memory
        .available_bytes
        .zip(used)
        .map(|(available, used)| available.min(limit.saturating_sub(used)));
}

/// Cgroup usage counts the page cache, which the kernel gives back as soon as
/// a process needs the memory. Leave it out, as `MemAvailable` does for the
/// host, or a container that has read one large file looks full.
fn cgroup_unreclaimable(used: u64, stat: &str) -> u64 {
    let field = |name: &str| {
        stat.lines().find_map(|line| {
            let (key, value) = line.split_once(' ')?;
            (key == name).then(|| value.trim().parse::<u64>().ok())?
        })
    };
    // cgroup v1 reports the whole subtree under `total_` names; its plain
    // names, like all of v2's subtree-wide ones, must not be mixed with them.
    let file = |name: &str| field(&format!("total_{name}")).or_else(|| field(name));
    let reclaimable = file("inactive_file")
        .unwrap_or_default()
        .saturating_add(file("active_file").unwrap_or_default());
    used.saturating_sub(reclaimable)
}

fn apply_linux_memory_limits(memory: &mut MemoryInfo) {
    let groups = read_small("/proc/self/cgroup").unwrap_or_default();
    for (base, controller, limit_file, usage_file) in [
        ("/sys/fs/cgroup", "", "memory.max", "memory.current"),
        (
            "/sys/fs/cgroup/memory",
            "memory",
            "memory.limit_in_bytes",
            "memory.usage_in_bytes",
        ),
    ] {
        let relative = groups
            .lines()
            .find_map(|line| {
                let mut parts = line.splitn(3, ':');
                parts.next()?;
                let controllers = parts.next()?;
                let path = parts.next()?;
                (controllers == controller || controllers.split(',').any(|c| c == controller))
                    .then_some(path.trim_start_matches('/'))
            })
            .unwrap_or("");
        let base = std::path::Path::new(base);
        let relative = std::path::Path::new(relative);
        let safe = relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
        let mut path = if safe {
            base.join(relative)
        } else {
            base.to_path_buf()
        };
        for _ in 0..64 {
            let limit = read_small(path.join(limit_file)).and_then(|s| s.trim().parse().ok());
            let used = read_small(path.join(usage_file)).and_then(|s| s.trim().parse().ok());
            let stat = read_small(path.join("memory.stat")).unwrap_or_default();
            let used = used.map(|used| cgroup_unreclaimable(used, &stat));
            apply_memory_limit(memory, limit, used);
            if path == base || !path.pop() || !path.starts_with(base) {
                break;
            }
        }
    }
}

fn mac_available_memory(raw: &str) -> Option<u64> {
    let page_size = raw
        .lines()
        .next()?
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    let mut pages = 0_u64;
    let mut found = false;
    for line in raw.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if matches!(name, "Pages free" | "Pages inactive" | "Pages speculative") {
            pages = pages.checked_add(value.trim().trim_end_matches('.').parse().ok()?)?;
            found = true;
        }
    }
    found.then(|| pages.checked_mul(page_size)).flatten()
}

async fn linux_gpus() -> Vec<GpuInfo> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut gpus = Vec::new();
    for entry in entries.flatten().take(128) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name
            .strip_prefix("card")
            .is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        {
            continue;
        }
        let device = entry.path().join("device");
        let vendor_id = read_small(device.join("vendor"));
        let vendor = match vendor_id.as_deref().map(str::trim) {
            Some("0x1002") => "amd",
            Some("0x10de") => "nvidia",
            Some("0x8086") => "intel",
            _ => "unknown",
        };
        let total = read_small(device.join("mem_info_vram_total"))
            .and_then(|s| s.trim().parse::<u64>().ok());
        let used = read_small(device.join("mem_info_vram_used"))
            .and_then(|s| s.trim().parse::<u64>().ok());
        let slot = read_small(device.join("uevent")).and_then(|s| {
            s.lines()
                .find_map(|line| line.strip_prefix("PCI_SLOT_NAME=").map(str::to_owned))
        });
        let model = if let Some(slot) = slot {
            probe_command("lspci", &["-s", &slot, "-mm"])
                .await
                .and_then(|s| s.split('"').nth(5).map(str::to_owned))
        } else {
            None
        };
        gpus.push(GpuInfo {
            vendor: vendor.into(),
            model: model.unwrap_or_else(|| format!("Unknown {vendor} GPU")),
            total_memory_bytes: total,
            available_memory_bytes: total
                .zip(used)
                .and_then(|(total, used)| total.checked_sub(used)),
            unified_memory: false,
        });
        if gpus.len() == 16 {
            break;
        }
    }
    gpus
}

async fn collect_windows(evidence: &mut ProbeEvidence) {
    let script = "[Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false); $os=Get-CimInstance Win32_OperatingSystem; $cpu=Get-CimInstance Win32_Processor | Select-Object -First 1; @{cpu=$cpu.Name; total=[uint64]$os.TotalVisibleMemorySize*1024; available=[uint64]$os.FreePhysicalMemory*1024; gpus=@(Get-CimInstance Win32_VideoController | Select-Object -ExpandProperty Name)} | ConvertTo-Json -Compress";
    let Some(raw) = probe_command(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", script],
    )
    .await
    else {
        return;
    };
    apply_windows_evidence(evidence, &raw);
}

fn apply_windows_evidence(evidence: &mut ProbeEvidence, raw: &str) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return;
    };
    evidence.cpu_model = value["cpu"].as_str().map(str::to_owned);
    evidence.total_memory_bytes = value["total"].as_u64();
    evidence.available_memory_bytes = value["available"].as_u64();
    for name in value["gpus"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .take(16)
    {
        let upper = name.to_ascii_uppercase();
        let vendor = if upper.contains("NVIDIA") {
            "nvidia"
        } else if upper.contains("AMD") || upper.contains("RADEON") {
            "amd"
        } else if upper.contains("INTEL") {
            "intel"
        } else {
            "unknown"
        };
        evidence.amd_gpus.push(GpuInfo {
            vendor: vendor.into(),
            model: bounded_label(name),
            total_memory_bytes: None,
            available_memory_bytes: None,
            unified_memory: false,
        });
    }
}

fn from_evidence(evidence: ProbeEvidence) -> HardwareReport {
    let mut gpus = evidence.amd_gpus;
    let mut metal = false;
    if let Some(raw) = evidence.apple_displays.as_deref()
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(raw)
        && let Some(displays) = value["SPDisplaysDataType"].as_array()
    {
        for display in displays.iter().take(16) {
            let Some(model) = display["sppci_model"].as_str() else {
                continue;
            };
            let apple = model.starts_with("Apple ");
            metal |= display["spdisplays_mtlgpufamilysupport"]
                .as_str()
                .is_some_and(|v| v.starts_with("spdisplays_metal"));
            gpus.push(GpuInfo {
                vendor: if apple { "apple" } else { "unknown" }.into(),
                model: bounded_label(model),
                total_memory_bytes: if apple {
                    evidence.total_memory_bytes
                } else {
                    None
                },
                available_memory_bytes: if apple {
                    evidence.available_memory_bytes
                } else {
                    None
                },
                unified_memory: apple,
            });
        }
    }
    if let Some(raw) = evidence.nvidia_csv.as_deref() {
        let mut replaced_fallback = false;
        for line in raw.lines().take(16) {
            let parts: Vec<_> = line.rsplitn(3, ',').map(str::trim).collect();
            if parts.len() != 3 {
                continue;
            }
            let total = parts[1]
                .parse::<u64>()
                .ok()
                .and_then(|v| v.checked_mul(1024 * 1024));
            let free = parts[0]
                .parse::<u64>()
                .ok()
                .and_then(|v| v.checked_mul(1024 * 1024));
            if !replaced_fallback {
                gpus.retain(|gpu| gpu.vendor != "nvidia");
                replaced_fallback = true;
            }
            gpus.push(GpuInfo {
                vendor: "nvidia".into(),
                model: bounded_label(parts[2]),
                total_memory_bytes: total,
                available_memory_bytes: free,
                unified_memory: false,
            });
        }
    }
    gpus.truncate(16);
    for gpu in &mut gpus {
        gpu.available_memory_bytes = gpu
            .available_memory_bytes
            .zip(gpu.total_memory_bytes)
            .map(|(free, total)| free.min(total));
    }
    let cuda_version = evidence
        .nvidia_status
        .as_deref()
        .and_then(|s| s.split("CUDA Version:").nth(1))
        .and_then(|s| s.split_whitespace().next())
        .filter(|s| s.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .map(str::to_owned);
    let cuda = gpus.iter().any(|g| g.vendor == "nvidia") && cuda_version.is_some();
    let rocm = gpus.iter().any(|g| g.vendor == "amd")
        && evidence
            .rocm_info
            .as_deref()
            .is_some_and(|s| s.contains("gfx"));
    let rocm_version = evidence.rocm_version.filter(|_| rocm);
    let vulkan = evidence
        .vulkan_summary
        .as_deref()
        .is_some_and(|s| s.contains("deviceName") && s.contains("apiVersion"));
    let openvino = evidence.intel_compute_runtime && gpus.iter().any(|g| g.vendor == "intel");
    let backends = [
        ("cpu", true, None),
        ("metal", metal, None),
        ("cuda", cuda, cuda_version),
        ("rocm", rocm, rocm_version),
        ("vulkan", vulkan, None),
        ("openvino", openvino, None),
        ("mlx", metal && evidence.arch == "aarch64", None),
    ]
    .into_iter()
    .map(|(name, available, version)| BackendInfo {
        name: name.into(),
        availability: if available {
            Availability::Available
        } else {
            Availability::Unknown
        },
        version,
    })
    .collect();
    let mut warnings = Vec::new();
    if evidence.total_memory_bytes.is_none() || evidence.available_memory_bytes.is_none() {
        warnings.push("memory_unknown".into());
    }
    if evidence.disk_available_bytes.is_none() {
        warnings.push("disk_unknown".into());
    }
    HardwareReport {
        contract_version: HARDWARE_CONTRACT_VERSION.into(),
        os: evidence.os,
        arch: evidence.arch,
        cpu: CpuInfo {
            model: evidence.cpu_model.as_deref().map(bounded_label),
            logical_cores: evidence.logical_cores.max(1),
        },
        memory: MemoryInfo {
            total_bytes: evidence.total_memory_bytes,
            available_bytes: evidence
                .available_memory_bytes
                .zip(evidence.total_memory_bytes)
                .map(|(free, total)| free.min(total)),
        },
        disk_available_bytes: evidence.disk_available_bytes,
        gpus,
        backends,
        warnings,
    }
}

fn bounded_label(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_absent_relative_destination_probes_its_current_volume_without_creation() {
        let relative = std::path::PathBuf::from(format!(
            "cortana-synthetic-uncreated-{}",
            uuid::Uuid::new_v4()
        ));
        assert!(!relative.exists());
        let report = super::probe(&relative).await;
        assert!(
            report.disk_available_bytes.is_some(),
            "relative destination lost its volume: {:?}",
            report.warnings
        );
        assert!(!relative.exists());
    }

    #[test]
    fn missing_optional_tools_leave_accelerators_unknown() {
        let report = from_evidence(ProbeEvidence {
            os: "linux".into(),
            arch: "x86_64".into(),
            logical_cores: 4,
            ..Default::default()
        });
        assert_eq!(report.contract_version, HARDWARE_CONTRACT_VERSION);
        assert!(report.gpus.is_empty());
        assert!(
            report
                .backends
                .iter()
                .any(|b| b.name == "cpu" && b.availability == Availability::Available)
        );
        assert!(
            report
                .backends
                .iter()
                .filter(|b| b.name != "cpu")
                .all(|b| b.availability == Availability::Unknown)
        );
        assert_eq!(report.memory.available_bytes, None);
    }
    #[test]
    fn recorded_platform_evidence_preserves_memory_and_backends() {
        for (fixture, vendor, backend) in [
            (
                include_str!("../tests/fixtures/hardware/apple.json"),
                "apple",
                "metal",
            ),
            (
                include_str!("../tests/fixtures/hardware/nvidia.json"),
                "nvidia",
                "cuda",
            ),
            (
                include_str!("../tests/fixtures/hardware/amd.json"),
                "amd",
                "rocm",
            ),
            (
                include_str!("../tests/fixtures/hardware/cpu.json"),
                "",
                "cpu",
            ),
        ] {
            let report = from_evidence(serde_json::from_str(fixture).unwrap());
            assert_eq!(report.memory.total_bytes, Some(32 * 1024_u64.pow(3)));
            assert_eq!(report.memory.available_bytes, Some(16 * 1024_u64.pow(3)));
            assert!(
                report
                    .backends
                    .iter()
                    .any(|b| b.name == backend && b.availability == Availability::Available)
            );
            if vendor.is_empty() {
                assert!(report.gpus.is_empty());
            } else {
                assert_eq!(report.gpus[0].vendor, vendor);
            }
            if vendor == "nvidia" {
                assert_eq!(report.gpus[0].total_memory_bytes, Some(24564 * 1024 * 1024));
            }
            if vendor == "apple" {
                assert!(report.gpus[0].unified_memory);
            }
            if vendor == "amd" {
                assert_eq!(
                    report.gpus[0].available_memory_bytes,
                    Some(20 * 1024_u64.pow(3))
                );
            }
        }
    }

    fn backend<'a>(report: &'a HardwareReport, name: &str) -> &'a BackendInfo {
        report.backends.iter().find(|b| b.name == name).unwrap()
    }

    #[test]
    fn accelerator_fixtures_prove_only_their_own_backend() {
        let fixture = |raw: &str| from_evidence(serde_json::from_str(raw).unwrap());
        let apple = fixture(include_str!("../tests/fixtures/hardware/apple.json"));
        assert_eq!(backend(&apple, "mlx").availability, Availability::Available);
        let mut intel_mac: ProbeEvidence =
            serde_json::from_str(include_str!("../tests/fixtures/hardware/apple.json")).unwrap();
        intel_mac.arch = "x86_64".into();
        assert_eq!(
            backend(&from_evidence(intel_mac), "mlx").availability,
            Availability::Unknown
        );

        let amd = fixture(include_str!("../tests/fixtures/hardware/amd.json"));
        assert_eq!(backend(&amd, "rocm").version.as_deref(), Some("10.0.1-70"));
        assert_eq!(backend(&amd, "vulkan").availability, Availability::Unknown);

        let vulkan = fixture(include_str!("../tests/fixtures/hardware/vulkan.json"));
        assert_eq!(
            backend(&vulkan, "vulkan").availability,
            Availability::Available
        );
        assert_eq!(backend(&vulkan, "rocm").availability, Availability::Unknown);
        assert_eq!(backend(&vulkan, "rocm").version, None);

        let intel = fixture(include_str!("../tests/fixtures/hardware/intel.json"));
        assert_eq!(
            backend(&intel, "openvino").availability,
            Availability::Available
        );
        assert_eq!(intel.gpus[0].vendor, "intel");
        for name in ["cuda", "rocm", "vulkan", "metal", "mlx"] {
            assert_eq!(backend(&intel, name).availability, Availability::Unknown);
        }

        let mut no_driver: ProbeEvidence =
            serde_json::from_str(include_str!("../tests/fixtures/hardware/intel.json")).unwrap();
        no_driver.intel_compute_runtime = false;
        assert_eq!(
            backend(&from_evidence(no_driver), "openvino").availability,
            Availability::Unknown,
            "an Intel GPU without its compute runtime cannot run the OpenVINO GPU plugin"
        );
        let mut runtime_without_gpu: ProbeEvidence =
            serde_json::from_str(include_str!("../tests/fixtures/hardware/cpu.json")).unwrap();
        runtime_without_gpu.intel_compute_runtime = true;
        assert_eq!(
            backend(&from_evidence(runtime_without_gpu), "openvino").availability,
            Availability::Unknown
        );
    }

    #[test]
    fn rocm_versions_must_be_plain_release_labels() {
        assert!(is_version_label("10.0.1-70"));
        assert!(is_version_label("6.4.1"));
        assert!(!is_version_label(""));
        assert!(!is_version_label("rocm 10.0"));
        assert!(!is_version_label("v10.0"));
        assert!(!is_version_label(&"1".repeat(33)));
    }

    #[test]
    fn malformed_and_overflowing_memory_never_becomes_a_budget() {
        let report = from_evidence(ProbeEvidence {
            nvidia_csv: Some("GPU, 99999999999999999999, N/A\n".into()),
            ..Default::default()
        });
        assert_eq!(report.gpus[0].total_memory_bytes, None);
        assert_eq!(report.gpus[0].available_memory_bytes, None);
        assert!(
            report
                .backends
                .iter()
                .any(|b| b.name == "cuda" && b.availability == Availability::Unknown)
        );
    }

    #[test]
    fn platform_memory_units_and_overflow_are_conservative() {
        assert_eq!(
            linux_memory_field("MemTotal: 2048 kB\nMemAvailable: 1024 kB\n", "MemAvailable"),
            Some(1024 * 1024)
        );
        assert_eq!(
            linux_memory_field("MemTotal: 9999999999999999999 kB", "MemTotal"),
            None
        );
        assert_eq!(linux_memory_field("MemTotal: 2048 MB", "MemTotal"), None);
        let mac = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free: 2.\nPages inactive: 3.\nPages speculative: 1.\nPages active: 9999.\n";
        assert_eq!(mac_available_memory(mac), Some(6 * 16384));
        assert_eq!(mac_available_memory("unavailable"), None);
    }

    #[tokio::test]
    async fn missing_probe_tool_is_unknown() {
        assert!(
            probe_command("cortana-nonexistent-probe-tool-019122", &[])
                .await
                .is_none()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn overflowing_and_stuck_probe_tools_are_stopped() {
        assert!(
            probe_command("/bin/sh", &["-c", "while :; do printf '0123456789'; done"])
                .await
                .is_none()
        );
        let started = std::time::Instant::now();
        assert!(
            probe_command_within(
                "/bin/sh",
                &["-c", "while :; do :; done"],
                std::time::Duration::from_millis(50),
            )
            .await
            .is_none()
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }
    #[test]
    fn windows_cim_ignores_truncated_adapter_ram_and_nvidia_replaces_fallback() {
        let mut evidence = ProbeEvidence {
            os: "windows".into(),
            arch: "x86_64".into(),
            nvidia_csv: Some("NVIDIA RTX 4090, 24564, 20000\n".into()),
            ..Default::default()
        };
        apply_windows_evidence(
            &mut evidence,
            r#"{"cpu":"Fixture CPU","total":34359738368,"available":17179869184,"gpus":["NVIDIA GeForce RTX 4090","Intel UHD Graphics"],"AdapterRAM":4293918720}"#,
        );
        let report = from_evidence(evidence);
        assert_eq!(report.cpu.model.as_deref(), Some("Fixture CPU"));
        assert_eq!(report.memory.available_bytes, Some(16 * 1024_u64.pow(3)));
        assert_eq!(report.gpus.len(), 2);
        assert_eq!(
            report
                .gpus
                .iter()
                .find(|g| g.vendor == "nvidia")
                .unwrap()
                .total_memory_bytes,
            Some(24564 * 1024 * 1024)
        );
        assert_eq!(
            report
                .gpus
                .iter()
                .find(|g| g.vendor == "intel")
                .unwrap()
                .total_memory_bytes,
            None
        );
    }
    #[test]
    fn page_cache_does_not_make_a_container_look_full() {
        const GIB: u64 = 1024_u64.pow(3);
        let v2 = format!(
            "anon {GIB}\nfile {}\ninactive_file {}\nactive_file {GIB}\n",
            10 * GIB,
            9 * GIB
        );
        assert_eq!(cgroup_unreclaimable(12 * GIB, &v2), 2 * GIB);
        // cgroup v1: the plain counters cover only the group itself.
        let v1 = format!(
            "inactive_file 4096\nactive_file 0\ntotal_inactive_file {}\ntotal_active_file {GIB}\n",
            7 * GIB
        );
        assert_eq!(cgroup_unreclaimable(12 * GIB, &v1), 4 * GIB);
        assert_eq!(cgroup_unreclaimable(12 * GIB, ""), 12 * GIB);
        assert_eq!(cgroup_unreclaimable(GIB, &v2), 0);
    }

    #[test]
    fn container_memory_cannot_exceed_cgroup_headroom() {
        let mut memory = MemoryInfo {
            total_bytes: Some(32 * 1024_u64.pow(3)),
            available_bytes: Some(24 * 1024_u64.pow(3)),
        };
        apply_memory_limit(
            &mut memory,
            Some(16 * 1024_u64.pow(3)),
            Some(12 * 1024_u64.pow(3)),
        );
        assert_eq!(memory.total_bytes, Some(16 * 1024_u64.pow(3)));
        assert_eq!(memory.available_bytes, Some(4 * 1024_u64.pow(3)));
        apply_memory_limit(&mut memory, Some(8 * 1024_u64.pow(3)), None);
        assert_eq!(memory.available_bytes, None);
        apply_memory_limit(&mut memory, Some(32 * 1024_u64.pow(3)), Some(1024));
        assert_eq!(memory.available_bytes, None);
    }
}
