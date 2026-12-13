use cheesly_protocol::HardwareInfo;
use sysinfo::System;

/// Detects host CPU architecture, SIMD instruction sets, cores, logical threads, and RAM,
/// and selects the optimal Stockfish build target for CPU-only execution.
pub fn detect_hardware() -> HardwareInfo {
    let mut sys = System::new_all();
    sys.refresh_cpu_all();
    sys.refresh_memory();

    let arch = std::env::consts::ARCH.to_string();
    let cpu_brand = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown CPU".to_string());

    let logical_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or_else(|_| sys.cpus().len().max(1));
    let physical_cores = sys
        .physical_core_count()
        .unwrap_or((logical_threads / 2).max(1));

    let total_memory_mb = sys.total_memory() / (1024 * 1024);
    let available_memory_mb = sys.available_memory() / (1024 * 1024);

    let instruction_sets = detect_simd_features();
    let recommended_stockfish_arch = recommend_stockfish_arch(&arch, &instruction_sets);

    HardwareInfo {
        arch,
        cpu_brand,
        physical_cores,
        logical_threads,
        total_memory_mb,
        available_memory_mb,
        instruction_sets,
        recommended_stockfish_arch,
    }
}

fn detect_simd_features() -> Vec<String> {
    let mut features = Vec::new();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("sse4.1") {
            features.push("sse4.1".into());
        }
        if std::is_x86_feature_detected!("sse4.2") {
            features.push("sse4.2".into());
        }
        if std::is_x86_feature_detected!("popcnt") {
            features.push("popcnt".into());
        }
        if std::is_x86_feature_detected!("avx2") {
            features.push("avx2".into());
        }
        if std::is_x86_feature_detected!("bmi2") {
            features.push("bmi2".into());
        }
        if std::is_x86_feature_detected!("avx512f") {
            features.push("avx512f".into());
        }
        if std::is_x86_feature_detected!("avx512bw") {
            features.push("avx512bw".into());
        }
        if std::is_x86_feature_detected!("avx512dq") {
            features.push("avx512dq".into());
        }
        if std::is_x86_feature_detected!("avx512vl") {
            features.push("avx512vl".into());
        }
        if std::is_x86_feature_detected!("avx512vnni") {
            features.push("avx512vnni".into());
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        features.push("neon".into());
    }
    features
}

fn recommend_stockfish_arch(arch: &str, features: &[String]) -> String {
    let has = |f: &str| features.iter().any(|x| x == f);
    match arch {
        "x86_64" => {
            if has("avx512vnni") && has("avx512f") && has("avx512bw") && has("avx512vl") {
                "x86-64-vnni512".into()
            } else if has("avx512f") && has("avx512bw") && has("avx512dq") {
                "x86-64-avx512".into()
            } else if has("bmi2") && has("avx2") {
                "x86-64-bmi2".into()
            } else if has("avx2") {
                "x86-64-avx2".into()
            } else if has("sse4.1") && has("popcnt") {
                "x86-64-sse41-popcnt".into()
            } else {
                "x86-64".into()
            }
        }
        "aarch64" => "armv8".into(),
        other => other.to_string(),
    }
}
