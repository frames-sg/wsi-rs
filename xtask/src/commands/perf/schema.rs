use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct CaptureDocument {
    pub(super) schema_version: u32,
    pub(super) kind: String,
    pub(super) label: String,
    pub(super) repeat_count: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) slides: Vec<String>,
    pub(super) slide_manifest: Vec<SlideDeclaration>,
    pub(super) metadata: CaptureMetadata,
    pub(super) runs: Vec<CaptureRun>,
    /// Whether the parsed JSON had a `runs` array. An absent one reads as
    /// no runs.
    #[serde(skip)]
    has_runs: bool,
}

impl CaptureDocument {
    pub(super) fn parse(value: &Value) -> Result<Self, String> {
        let mut capture: Self = serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid performance capture JSON: {error}"))?;
        capture.has_runs = value.get("runs").is_some_and(Value::is_array);
        Ok(capture)
    }

    /// The engine the capture measured, as its benchmark metadata names it.
    pub(super) fn library(&self) -> &str {
        &self.metadata.benchmark.library
    }

    /// Fails for a capture whose JSON had no `runs` array.
    pub(super) fn require_runs(&self) -> Result<(), String> {
        if self.has_runs {
            Ok(())
        } else {
            Err("capture JSON missing runs array".into())
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct SlideDeclaration {
    pub(super) path: String,
    pub(super) alias: String,
    pub(super) format: String,
    pub(super) benchmark_group: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) manifest_sha256: Option<String>,
    /// The corpus entry's parity tolerance at capture time. Captures written
    /// before it was recorded, and slides outside the manifest, have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pixel_tolerance: Option<wsi_rs_test_support::corpus::Tolerance>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct CaptureMetadata {
    pub(super) host: Value,
    pub(super) build: Value,
    pub(super) benchmark: BenchmarkMetadata,
    #[serde(flatten)]
    pub(super) extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct BenchmarkMetadata {
    pub(super) library: String,
    pub(super) cache_bytes: u64,
    pub(super) planned_workloads: Vec<String>,
    pub(super) workloads: Vec<String>,
    pub(super) client_worker_matrix: Vec<u64>,
    pub(super) physical_core_count: u64,
    pub(super) internal_codec_thread_budget: Value,
    #[serde(flatten)]
    pub(super) extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct CaptureRun {
    pub(super) schema_version: u32,
    pub(super) kind: String,
    pub(super) engine: String,
    pub(super) library_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) library_sha256: Option<String>,
    pub(super) library_version: String,
    pub(super) slide_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) slide_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) repeat_index: Option<u64>,
    pub(super) cache_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) worker_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) level0_bounds: Option<wsi_rs_perf::Level0Bounds>,
    pub(super) levels: Vec<wsi_rs_perf::LevelInfo>,
    pub(super) workloads: Vec<CaptureWorkload>,
    /// Untimed numerical comparison, attached once per slide after the paired runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pixel_comparison: Option<wsi_rs_perf::PixelComparison>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) benchmark_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) manifest_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) engine_position: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) engine_order: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) decode_cpu_concurrency: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) peak_rss_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) rss_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cpu_user_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cpu_system_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cpu_time_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cpu_time_method: Option<String>,
    #[serde(flatten)]
    pub(super) extra: BTreeMap<String, Value>,
}

impl CaptureRun {
    pub(super) fn from_worker(worker: wsi_rs_perf::WorkerResult) -> Self {
        Self {
            schema_version: worker.schema_version,
            kind: worker.kind,
            engine: worker.engine,
            library_path: worker.library_path,
            library_sha256: Some(worker.library_sha256),
            library_version: worker.library_version,
            slide_path: worker.slide_path,
            slide_sha256: Some(worker.slide_sha256),
            repeat_index: Some(u64::from(worker.repeat_index)),
            cache_bytes: worker.cache_bytes as u64,
            worker_count: Some(worker.worker_count as u64),
            level0_bounds: Some(worker.level0_bounds),
            levels: worker.levels,
            workloads: worker
                .workloads
                .into_iter()
                .map(CaptureWorkload::from)
                .collect(),
            ..Self::default()
        }
    }

    pub(super) fn alias(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.slide_path)
    }

    pub(super) fn format(&self) -> &str {
        self.format.as_deref().unwrap_or_else(|| self.alias())
    }

    pub(super) fn benchmark_group(&self) -> &str {
        self.benchmark_group
            .as_deref()
            .unwrap_or_else(|| self.format())
    }

    pub(super) fn worker_count(&self) -> u64 {
        self.worker_count.unwrap_or(1)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct CaptureWorkload {
    pub(super) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) n: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) samples_us: Vec<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) p50_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) p95_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) p99_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) mean_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) bytes_read: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) workers: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) effective_elapsed_us: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) throughput_bytes_per_second: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) checksum_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) diagnostics: Option<Value>,
    #[serde(flatten)]
    pub(super) extra: BTreeMap<String, Value>,
}

impl CaptureWorkload {
    pub(super) fn sample_count(&self) -> Option<u64> {
        self.n.or_else(|| {
            (!self.samples_us.is_empty())
                .then(|| u64::try_from(self.samples_us.len()).unwrap_or(u64::MAX))
        })
    }

    pub(super) fn metric(&self, metric: &str) -> Option<u64> {
        match metric {
            "p50_us" => self.p50_us,
            "p95_us" => self.p95_us,
            "p99_us" => self.p99_us,
            "mean_us" => self.mean_us,
            "throughput_bytes_per_second" => self.throughput_bytes_per_second,
            _ => None,
        }
    }
}

impl From<wsi_rs_perf::WorkloadResult> for CaptureWorkload {
    fn from(workload: wsi_rs_perf::WorkloadResult) -> Self {
        Self {
            name: workload.name,
            n: Some(workload.n as u64),
            samples_us: workload.samples_us,
            p50_us: Some(workload.p50_us),
            p95_us: Some(workload.p95_us),
            p99_us: Some(workload.p99_us),
            mean_us: Some(workload.mean_us),
            bytes_read: Some(workload.bytes_read),
            workers: Some(workload.workers as u64),
            effective_elapsed_us: Some(workload.effective_elapsed_us),
            throughput_bytes_per_second: Some(workload.throughput_bytes_per_second),
            checksum_sha256: Some(workload.checksum_sha256),
            diagnostics: workload.diagnostics,
            ..Self::default()
        }
    }
}
