use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::acceptance::{
    evaluate_openslide_acceptance, validate_comparison_context, OPENSLIDE_HEADLINE_RATIO,
};
use super::checksum::{
    validate_capture_checksums, validate_cross_capture_checksums, validate_declared_capture_plan,
};
use super::process_metrics::PEAK_RSS_METRIC;
use super::schema::{CaptureDocument, CaptureWorkload};
use super::GATED_REPEAT_COUNT;

const REQUIRED_REGRESSED_REPEATS: usize = 3;
pub(super) const REGRESSION_RATIO: f64 = 1.05;
const THROUGHPUT_FLOOR_RATIO: f64 = 0.95;
const RSS_REGRESSION_RATIO: f64 = 1.10;
pub(super) const P95_MIN_SAMPLE_COUNT: u64 = 20;
pub(super) const P99_MIN_SAMPLE_COUNT: u64 = 100;
const PROCESS_METRICS_WORKLOAD: &str = "__process__";
const WORKLOAD_METRICS: [&str; 5] = [
    "p50_us",
    "p95_us",
    "p99_us",
    "mean_us",
    "throughput_bytes_per_second",
];
const DIAGNOSTIC_METRICS: [DiagnosticMetric; 8] = [
    DiagnosticMetric::cache("shared_cache_misses", "shared_cache", "misses"),
    DiagnosticMetric::cache("shared_cache_puts", "shared_cache", "puts"),
    DiagnosticMetric::cache("shared_cache_evictions", "shared_cache", "evictions"),
    DiagnosticMetric::cache(
        "shared_cache_rejected_oversize",
        "shared_cache",
        "rejected_oversize",
    ),
    DiagnosticMetric::cache("display_cache_misses", "display_cache", "misses"),
    DiagnosticMetric::cache("display_cache_puts", "display_cache", "puts"),
    DiagnosticMetric::cache("display_cache_evictions", "display_cache", "evictions"),
    DiagnosticMetric::cache(
        "display_cache_rejected_oversize",
        "display_cache",
        "rejected_oversize",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct MetricKey {
    pub(super) slide_path: String,
    pub(super) alias: String,
    pub(super) format: String,
    pub(super) benchmark_group: String,
    pub(super) workload: String,
    pub(super) worker_count: u64,
    pub(super) metric: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct MetricPair {
    before: u64,
    after: u64,
}

#[derive(Debug, Clone, Copy)]
struct DiagnosticMetric {
    metric: &'static str,
    cache_name: &'static str,
    field_name: &'static str,
}

impl DiagnosticMetric {
    const fn cache(
        metric: &'static str,
        cache_name: &'static str,
        field_name: &'static str,
    ) -> Self {
        Self {
            metric,
            cache_name,
            field_name,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct MetricSummary {
    pub(super) cell: MetricKey,
    pub(super) comparable_runs: usize,
    pub(super) regressed_runs: usize,
    pub(super) median_before: u64,
    pub(super) median_after: u64,
    pub(super) ratio: f64,
}

pub(in crate::commands) fn compare(args: Vec<String>) -> Result<(), String> {
    if args.len() != 2 {
        return Err("usage: cargo xtask perf-compare <before.json> <after.json>".into());
    }
    let before_json = read_json(Path::new(&args[0]))?;
    let after_json = read_json(Path::new(&args[1]))?;
    // Report errors in the first capture before parsing the second.
    let before = CaptureDocument::parse(&before_json)?;
    validate_capture_checksums(&before)?;
    let after = CaptureDocument::parse(&after_json)?;
    validate_capture_checksums(&after)?;
    if let Some((openslide, wsi_rs)) = openslide_capture_pair(&before, &after) {
        let report = evaluate_openslide_acceptance(openslide, wsi_rs)?;
        println!(
            "OpenSlide acceptance: viewer_ratio={:.3} cells={} target<={OPENSLIDE_HEADLINE_RATIO:.2}",
            report.headline_ratio, report.headline_cells
        );
        if report.failures.is_empty() {
            if report.headline_ratio <= 0.50 {
                println!("OpenSlide 2x viewer p50 win observed (evidence only)");
            }
            println!("OpenSlide viewer p50, tail-latency, cell, and RSS gates passed");
            return Ok(());
        }
        for failure in &report.failures {
            println!("OpenSlide acceptance failure: {failure}");
        }
        return Err(format!(
            "{} OpenSlide acceptance gate(s) failed",
            report.failures.len()
        ));
    }
    validate_same_engine_inputs(&before, &after)?;
    let summaries = comparison_summaries(&before, &after)?;
    if summaries.is_empty() {
        println!("no comparable benchmark metric groups found");
    } else {
        println!("benchmark comparison summary:");
        for summary in &summaries {
            println!(
                "{} alias={} format={} group={} workers={} {} {} median_before={} median_after={} ratio={:.3} regressed_runs={}/{}",
                summary.cell.slide_path,
                summary.cell.alias,
                summary.cell.format,
                summary.cell.benchmark_group,
                summary.cell.worker_count,
                summary.cell.workload,
                summary.cell.metric,
                summary.median_before,
                summary.median_after,
                summary.ratio,
                summary.regressed_runs,
                summary.comparable_runs
            );
        }
    }
    let summaries = comparable_previous_summaries(&before, &after, summaries)?;
    let regressions = regressions_from_summaries(&summaries);
    if regressions.is_empty() {
        println!(
            "no benchmark regressions for unchanged pixels above {:.0}% noise guard",
            (REGRESSION_RATIO - 1.0) * 100.0
        );
        return Ok(());
    }

    println!("benchmark regressions:");
    for regression in &regressions {
        println!(
            "{} alias={} format={} group={} workers={} {} {} regressed in {}/{} comparable runs",
            regression.cell.slide_path,
            regression.cell.alias,
            regression.cell.format,
            regression.cell.benchmark_group,
            regression.cell.worker_count,
            regression.cell.workload,
            regression.cell.metric,
            regression.regressed_runs,
            regression.comparable_runs
        );
    }
    Err(format!(
        "{} benchmark regression group(s) exceeded guard",
        regressions.len()
    ))
}

fn comparable_previous_summaries(
    before: &CaptureDocument,
    after: &CaptureDocument,
    summaries: Vec<MetricSummary>,
) -> Result<Vec<MetricSummary>, String> {
    let output_map = |capture: &CaptureDocument| {
        capture
            .runs
            .iter()
            .flat_map(|run| {
                run.workloads.iter().map(move |workload| {
                    (
                        (
                            run.slide_path.clone(),
                            run.worker_count(),
                            workload.name.clone(),
                        ),
                        workload.checksum_sha256.clone(),
                    )
                })
            })
            .collect::<BTreeMap<_, _>>()
    };
    let previous = output_map(before);
    let current = output_map(after);
    let changed = current
        .iter()
        .filter_map(|(key, value)| (previous.get(key) != Some(value)).then_some(key.clone()))
        .collect::<BTreeSet<_>>();
    for (slide, workers, workload) in &changed {
        println!("{slide} workers={workers} {workload}: pixels changed; previous timing is not equivalent, OpenSlide numerical and performance gates apply");
    }
    // `validate_same_engine_inputs` already requires OpenSlide evidence for changed pixels.
    // Comparing their timing or process RSS would penalize correctness fixes.
    let comparable = summaries
        .into_iter()
        .filter(|summary| {
            if summary.cell.workload == PROCESS_METRICS_WORKLOAD {
                !changed.iter().any(|(slide, workers, _)| {
                    slide == &summary.cell.slide_path && *workers == summary.cell.worker_count
                })
            } else {
                !changed.contains(&(
                    summary.cell.slide_path.clone(),
                    summary.cell.worker_count,
                    summary.cell.workload.clone(),
                ))
            }
        })
        .collect::<Vec<_>>();
    if !comparable.iter().any(|summary| {
        summary.cell.workload != PROCESS_METRICS_WORKLOAD
            && summary.cell.workload != "open_latency"
            && is_previous_release_gate_metric(summary.cell.metric)
    }) {
        return Err("previous-release comparison has no equivalent image workloads".into());
    }
    Ok(comparable)
}

fn validate_same_engine_inputs(
    before: &CaptureDocument,
    after: &CaptureDocument,
) -> Result<(), String> {
    validate_declared_capture_plan(before)?;
    validate_declared_capture_plan(after)?;
    for (label, capture) in [("baseline", before), ("candidate", after)] {
        let repeats = capture.repeat_count;
        if repeats != u64::from(GATED_REPEAT_COUNT) {
            return Err(format!(
                "previous-release comparison {label} requires exactly {GATED_REPEAT_COUNT} repeats, found {repeats}"
            ));
        }
    }
    validate_comparison_context(before, after)?;
    validate_cross_capture_checksums(before, after)
}

fn read_json(path: &Path) -> Result<Value, String> {
    let bytes =
        std::fs::read(path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map_err(|err| format!("failed to parse {}: {err}", path.display()))
}

fn openslide_capture_pair<'a>(
    first: &'a CaptureDocument,
    second: &'a CaptureDocument,
) -> Option<(&'a CaptureDocument, &'a CaptureDocument)> {
    match (first.library(), second.library()) {
        ("openslide", "wsi_rs") => Some((first, second)),
        ("wsi_rs", "openslide") => Some((second, first)),
        _ => None,
    }
}

pub(super) fn comparison_summaries(
    before: &CaptureDocument,
    after: &CaptureDocument,
) -> Result<Vec<MetricSummary>, String> {
    let before_metrics = metric_map(before)?;
    let after_metrics = metric_map(after)?;
    let mut groups: BTreeMap<MetricKey, Vec<MetricPair>> = BTreeMap::new();

    for (key, before_value) in before_metrics {
        if let Some(after_value) = after_metrics.get(&key) {
            groups.entry(key.cell).or_default().push(MetricPair {
                before: before_value,
                after: *after_value,
            });
        }
    }

    Ok(groups
        .into_iter()
        .filter_map(|(key, pairs)| {
            if pairs.len() < GATED_REPEAT_COUNT as usize {
                return None;
            }
            let regressed = pairs
                .iter()
                .filter(|pair| metric_pair_regressed(key.metric, pair))
                .count();
            let mut before_values = pairs.iter().map(|pair| pair.before).collect::<Vec<_>>();
            let mut after_values = pairs.iter().map(|pair| pair.after).collect::<Vec<_>>();
            let median_before = median_u64(&mut before_values)?;
            let median_after = median_u64(&mut after_values)?;
            let ratio = metric_ratio(median_before, median_after);
            Some(MetricSummary {
                cell: key,
                comparable_runs: pairs.len(),
                regressed_runs: regressed,
                median_before,
                median_after,
                ratio,
            })
        })
        .collect())
}

fn metric_pair_regressed(metric: &str, pair: &MetricPair) -> bool {
    let ratio = metric_ratio(pair.before, pair.after);
    match metric {
        "throughput_bytes_per_second" => ratio < THROUGHPUT_FLOOR_RATIO,
        PEAK_RSS_METRIC => ratio > RSS_REGRESSION_RATIO,
        _ => ratio > REGRESSION_RATIO,
    }
}

fn regressions_from_summaries(summaries: &[MetricSummary]) -> Vec<MetricSummary> {
    summaries
        .iter()
        .filter(|summary| metric_summary_regressed(summary))
        .cloned()
        .collect()
}

fn metric_summary_regressed(summary: &MetricSummary) -> bool {
    is_previous_release_gate_metric(summary.cell.metric)
        && summary.comparable_runs >= GATED_REPEAT_COUNT as usize
        && summary.regressed_runs >= REQUIRED_REGRESSED_REPEATS
}

fn is_previous_release_gate_metric(metric: &str) -> bool {
    matches!(
        metric,
        "p50_us" | "p95_us" | "p99_us" | "throughput_bytes_per_second" | PEAK_RSS_METRIC
    )
}

fn metric_ratio(before: u64, after: u64) -> f64 {
    match (before, after) {
        (0, 0) => 1.0,
        (0, _) => f64::INFINITY,
        _ => after as f64 / before as f64,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RunMetricKey {
    cell: MetricKey,
    repeat_index: u32,
}

fn metric_map(capture: &CaptureDocument) -> Result<BTreeMap<RunMetricKey, u64>, String> {
    capture.require_runs()?;
    let mut out = BTreeMap::new();
    for run in &capture.runs {
        if run.slide_path.is_empty() {
            return Err("run missing slide_path".into());
        }
        let repeat_index = run
            .repeat_index
            .ok_or_else(|| "run missing repeat_index".to_string())
            .and_then(|value| {
                u32::try_from(value).map_err(|_| format!("repeat_index {value} exceeds u32"))
            })?;
        let key = |workload: &str, metric: &'static str| RunMetricKey {
            cell: MetricKey {
                slide_path: run.slide_path.clone(),
                alias: run.alias().to_string(),
                format: run.format().to_string(),
                benchmark_group: run.benchmark_group().to_string(),
                workload: workload.to_string(),
                worker_count: run.worker_count(),
                metric,
            },
            repeat_index,
        };
        for workload in &run.workloads {
            if workload.name.is_empty() {
                continue;
            }
            for metric in WORKLOAD_METRICS {
                if !workload_metric_is_comparable(workload, metric) {
                    continue;
                }
                if let Some(value) = workload.metric(metric) {
                    out.insert(key(&workload.name, metric), value);
                }
            }
            for diagnostic in DIAGNOSTIC_METRICS {
                let Some(value) = workload
                    .diagnostics
                    .as_ref()
                    .and_then(|diagnostics| diagnostics.get(diagnostic.cache_name))
                    .and_then(|cache| cache.get(diagnostic.field_name))
                    .and_then(Value::as_u64)
                else {
                    continue;
                };
                out.insert(key(&workload.name, diagnostic.metric), value);
            }
        }
        if let Some(value) = run.peak_rss_bytes {
            out.insert(key(PROCESS_METRICS_WORKLOAD, PEAK_RSS_METRIC), value);
        }
    }
    Ok(out)
}

fn workload_metric_is_comparable(workload: &CaptureWorkload, metric: &str) -> bool {
    let Some(min_samples) = tail_metric_min_samples(metric) else {
        return true;
    };
    workload
        .sample_count()
        .is_none_or(|sample_count| sample_count >= min_samples)
}

fn tail_metric_min_samples(metric: &str) -> Option<u64> {
    match metric {
        "p95_us" => Some(P95_MIN_SAMPLE_COUNT),
        "p99_us" => Some(P99_MIN_SAMPLE_COUNT),
        _ => None,
    }
}

fn median_u64(values: &mut [u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    Some(values[values.len() / 2])
}

#[cfg(test)]
#[path = "tests/comparison.rs"]
mod tests;
