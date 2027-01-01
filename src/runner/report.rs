//! Aggregates flow results into a report, printed and optionally saved as JSON.
//!
//! Results are folded in one at a time (counters, histograms, a few samples
//! per failure kind), so memory stays flat however many flows run. Full
//! per-flow detail can be streamed to a JSON Lines file instead of being kept.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::{exec::FlowResult, scenario::Scenario};

/// A log-linear histogram of millisecond values: exact below 1,024 ms, about
/// 1.5% resolution above. A few KB regardless of how many values it holds.
#[derive(Debug, Clone, Default)]
pub struct Hist {
    counts: Vec<u64>,
    n: u64,
    sum: u128,
    max: u64,
}

const LINEAR: u64 = 1024;
const SUB: u64 = 64;

fn bucket(v: u64) -> usize {
    if v < LINEAR {
        return v as usize;
    }
    let k = 63 - u64::from(v.leading_zeros()); // floor(log2 v) >= 10
    let offset = ((v - (1 << k)) * SUB) >> k;
    (LINEAR + (k - 10) * SUB + offset) as usize
}

fn bucket_top(i: usize) -> u64 {
    let i = i as u64;
    if i < LINEAR {
        return i;
    }
    let j = i - LINEAR;
    let k = 10 + j / SUB;
    let off = j % SUB;
    (1u64 << k) + (((off + 1) << k) / SUB) - 1
}

impl Hist {
    pub fn add(&mut self, v: u64) {
        let b = bucket(v);
        if self.counts.len() <= b {
            self.counts.resize(b + 1, 0);
        }
        self.counts[b] += 1;
        self.n += 1;
        self.sum += u128::from(v);
        self.max = self.max.max(v);
    }

    pub fn percentile(&self, p: f64) -> u64 {
        let rank = ((self.n as f64 * p).ceil() as u64).clamp(1, self.n.max(1));
        let mut seen = 0;
        for (i, c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= rank {
                return bucket_top(i).min(self.max);
            }
        }
        self.max
    }
}

#[derive(Debug, Serialize)]
pub struct Latency {
    pub count: u64,
    pub avg_ms: u64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub p99_ms: u64,
    pub max_ms: u64,
}

impl Latency {
    pub fn of(h: &Hist) -> Option<Latency> {
        (h.n > 0).then(|| Latency {
            count: h.n,
            avg_ms: (h.sum / u128::from(h.n)) as u64,
            p50_ms: h.percentile(0.50),
            p95_ms: h.percentile(0.95),
            p99_ms: h.percentile(0.99),
            max_ms: h.max,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct StepReport {
    pub step: usize,
    pub name: String,
    pub kind: &'static str,
    pub ok: usize,
    pub failed: usize,
    /// Flows that never got to this step because an earlier one failed.
    pub skipped: usize,
    pub latency: Option<Latency>,
}

#[derive(Debug, Serialize)]
pub struct FailureGroup {
    pub step: usize,
    pub step_name: String,
    pub reason: String,
    pub count: usize,
    pub sample_indexes: Vec<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_detail: Option<String>,
}

/// How hard this machine was working during the run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MachineStats {
    pub cpu_avg_pct: f32,
    pub cpu_peak_pct: f32,
    /// Share of the run with CPU at or above 85%.
    pub cpu_busy_share: f32,
    pub free_memory_min_mb: u64,
    pub total_memory_mb: u64,
    pub rguard_memory_peak_mb: u64,
    /// Times new flows were held back to keep the machine responsive.
    pub pauses: u32,
    pub paused_ms: u64,
    /// Number of once-a-second readings behind these figures. Runs shorter
    /// than a second have none, and then no machine figures are reported.
    pub samples: u32,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub scenario: Option<String>,
    pub target: String,
    pub rguard: String,
    pub run_id: String,
    pub count: usize,
    pub concurrency: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_per_sec: Option<f64>,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    /// True when the run ended before every flow was started or finished.
    pub interrupted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_reason: Option<String>,
    pub flows_completed: usize,
    pub flows_ok: usize,
    pub flows_failed: usize,
    pub success_rate: f64,
    pub flows_per_sec: f64,
    /// Time from the request that triggered a message to the message arriving.
    pub otp_delivery: Option<Latency>,
    pub flow_duration: Option<Latency>,
    pub steps: Vec<StepReport>,
    pub failures: Vec<FailureGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineStats>,
    /// Where per-flow detail was written (JSON Lines), if anywhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flows_file: Option<String>,
}

pub struct RunMeta {
    pub rguard: String,
    pub run_id: String,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub stopped_reason: Option<String>,
    pub machine: Option<MachineStats>,
    pub flows_file: Option<String>,
    pub rate_per_sec: Option<f64>,
}

struct StepAcc {
    ok: usize,
    failed: usize,
    reached: usize,
    hist: Hist,
}

/// Folds flow results into totals as they arrive.
pub struct Aggregator {
    names: Vec<(String, &'static str)>,
    steps: Vec<StepAcc>,
    delivery: Hist,
    flow: Hist,
    groups: BTreeMap<(usize, String), FailureGroup>,
    completed: usize,
    ok: usize,
}

impl Aggregator {
    pub fn new(sc: &Scenario) -> Self {
        Aggregator {
            names: sc.steps.iter().enumerate().map(|(i, s)| (s.display_name(i), s.kind().label())).collect(),
            steps: sc.steps.iter().map(|_| StepAcc { ok: 0, failed: 0, reached: 0, hist: Hist::default() }).collect(),
            delivery: Hist::default(),
            flow: Hist::default(),
            groups: BTreeMap::new(),
            completed: 0,
            ok: 0,
        }
    }

    pub fn add(&mut self, f: &FlowResult) {
        self.completed += 1;
        if f.ok {
            self.ok += 1;
        }
        self.flow.add(f.elapsed_ms);
        for o in &f.steps {
            let s = &mut self.steps[o.step];
            s.reached += 1;
            s.hist.add(o.elapsed_ms);
            if let Some(d) = o.delivery_ms {
                self.delivery.add(d);
            }
            if o.ok {
                s.ok += 1;
                continue;
            }
            s.failed += 1;
            let reason = o.error.clone().unwrap_or_default();
            let g = self.groups.entry((o.step, reason.clone())).or_insert_with(|| FailureGroup {
                step: o.step + 1,
                step_name: self.names[o.step].0.clone(),
                reason,
                count: 0,
                sample_indexes: Vec::new(),
                sample_detail: o.detail.clone(),
            });
            g.count += 1;
            if g.sample_indexes.len() < 10 {
                g.sample_indexes.push(f.index);
            }
        }
    }

    pub fn completed(&self) -> usize {
        self.completed
    }

    pub fn finish(self, sc: &Scenario, meta: RunMeta) -> Report {
        let completed = self.completed;
        let steps = self
            .steps
            .into_iter()
            .zip(&self.names)
            .enumerate()
            .map(|(i, (s, (name, kind)))| StepReport {
                step: i + 1,
                name: name.clone(),
                kind,
                ok: s.ok,
                failed: s.failed,
                skipped: completed - s.reached,
                latency: Latency::of(&s.hist),
            })
            .collect();
        let mut failures: Vec<FailureGroup> = self.groups.into_values().collect();
        failures.sort_by(|a, b| b.count.cmp(&a.count).then(a.step.cmp(&b.step)));

        let secs = (meta.duration_ms as f64 / 1000.0).max(0.001);
        Report {
            scenario: sc.name.clone(),
            target: sc.target.clone(),
            rguard: meta.rguard,
            run_id: meta.run_id,
            count: sc.count,
            concurrency: sc.concurrency,
            rate_per_sec: meta.rate_per_sec,
            started_at: meta.started_at,
            duration_ms: meta.duration_ms,
            interrupted: meta.stopped_reason.is_some() || completed < sc.count,
            stopped_reason: meta.stopped_reason,
            flows_completed: completed,
            flows_ok: self.ok,
            flows_failed: completed - self.ok,
            success_rate: if completed == 0 { 0.0 } else { self.ok as f64 / completed as f64 },
            flows_per_sec: completed as f64 / secs,
            otp_delivery: Latency::of(&self.delivery),
            flow_duration: Latency::of(&self.flow),
            steps,
            failures,
            machine: meta.machine,
            flows_file: meta.flows_file,
        }
    }
}

fn ms(v: u64) -> String {
    if v >= 10_000 { format!("{:.1}s", v as f64 / 1000.0) } else { format!("{v}ms") }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}

fn mb(v: u64) -> String {
    if v >= 1024 { format!("{:.1} GB", v as f64 / 1024.0) } else { format!("{v} MB") }
}

pub fn print(r: &Report) {
    println!();
    println!("R-Guard run{}", r.scenario.as_ref().map(|n| format!("  {n}")).unwrap_or_default());
    println!("  target      {}", r.target);
    let rate = r.rate_per_sec.map(|x| format!(", max {x} requests/s")).unwrap_or_default();
    println!("  run         {} ({} identities, concurrency {}{rate}, codes via {})", r.run_id, r.count, r.concurrency, r.rguard);
    println!("  duration    {:.1}s ({:.1} flows/s)", r.duration_ms as f64 / 1000.0, r.flows_per_sec);
    if let Some(m) = &r.machine {
        println!(
            "  machine     CPU avg {:.0}% / peak {:.0}%, free memory min {} of {}, R-Guard used {}",
            m.cpu_avg_pct,
            m.cpu_peak_pct,
            mb(m.free_memory_min_mb),
            mb(m.total_memory_mb),
            mb(m.rguard_memory_peak_mb)
        );
        if m.pauses > 0 {
            println!("              held back new flows {} time(s), {:.1}s in total, to keep this machine responsive", m.pauses, m.paused_ms as f64 / 1000.0);
        }
    }
    if let Some(reason) = &r.stopped_reason {
        println!("  STOPPED     after {} of {} flows: {reason}", r.flows_completed, r.count);
    }
    println!();
    let verdict = if r.flows_failed == 0 && !r.interrupted { "PASS" } else { "FAIL" };
    println!(
        "  {verdict}  {}/{} flows passed ({:.1}%), {} failed",
        r.flows_ok,
        r.flows_completed,
        r.success_rate * 100.0,
        r.flows_failed
    );
    println!();

    println!("  {:<3} {:<34} {:>7} {:>7} {:>7} {:>8} {:>8} {:>8} {:>8}", "#", "step", "ok", "failed", "skipped", "p50", "p95", "p99", "max");
    for s in &r.steps {
        let (p50, p95, p99, max) = s
            .latency
            .as_ref()
            .map(|l| (ms(l.p50_ms), ms(l.p95_ms), ms(l.p99_ms), ms(l.max_ms)))
            .unwrap_or_else(|| ("-".into(), "-".into(), "-".into(), "-".into()));
        println!(
            "  {:<3} {:<34} {:>7} {:>7} {:>7} {:>8} {:>8} {:>8} {:>8}",
            s.step,
            truncate(&s.name, 34),
            s.ok,
            s.failed,
            s.skipped,
            p50,
            p95,
            p99,
            max
        );
    }
    if let Some(d) = &r.otp_delivery {
        println!();
        println!(
            "  OTP delivery (request sent -> message caught): p50 {}  p95 {}  p99 {}  max {}",
            ms(d.p50_ms),
            ms(d.p95_ms),
            ms(d.p99_ms),
            ms(d.max_ms)
        );
    }
    if let Some(m) = &r.machine
        && m.cpu_busy_share >= 0.5
    {
        println!();
        println!(
            "  Note: this machine's CPU was above 85% for {:.0}% of the run. If your app runs on the same machine, \
             slow timings may come from the machine, not the app. Lower -c, add `rate:`, or run against a separate server.",
            m.cpu_busy_share * 100.0
        );
    }

    if !r.failures.is_empty() {
        println!();
        println!("  Failures");
        for g in r.failures.iter().take(10) {
            let samples = g.sample_indexes.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
            println!("  {:>6} x  step {} {}: {}", g.count, g.step, g.step_name, g.reason);
            println!("            identities {samples}{}", if g.count > g.sample_indexes.len() { ", ..." } else { "" });
            if let Some(d) = &g.sample_detail
                && !d.is_empty()
            {
                println!("            e.g. {}", truncate(d, 200));
            }
        }
        if r.failures.len() > 10 {
            println!("  ... {} more kinds of failure in the JSON report", r.failures.len() - 10);
        }
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hist(values: impl IntoIterator<Item = u64>) -> Hist {
        let mut h = Hist::default();
        values.into_iter().for_each(|v| h.add(v));
        h
    }

    #[test]
    fn exact_percentiles_below_a_second() {
        let l = Latency::of(&hist(1..=100)).unwrap();
        assert_eq!((l.p50_ms, l.p95_ms, l.p99_ms, l.max_ms, l.avg_ms), (50, 95, 99, 100, 50));
        let one = Latency::of(&hist([7])).unwrap();
        assert_eq!((one.p50_ms, one.p99_ms), (7, 7));
        assert!(Latency::of(&Hist::default()).is_none());
    }

    #[test]
    fn large_values_within_two_percent() {
        let h = hist((1..=100_000).map(|i| i * 3)); // up to 300 s
        for (p, exact) in [(0.5, 150_000.0), (0.95, 285_000.0), (0.99, 297_000.0)] {
            let got = h.percentile(p) as f64;
            assert!((got - exact).abs() / exact < 0.02, "p{p}: {got} vs {exact}");
        }
        assert_eq!(Latency::of(&h).unwrap().max_ms, 300_000);
    }

    #[test]
    fn buckets_are_monotonic() {
        let mut last = 0;
        for v in [0, 1, 1023, 1024, 1500, 2047, 2048, 10_000, 1 << 30] {
            let b = bucket(v);
            assert!(b >= last && bucket_top(b) >= v, "{v}");
            last = b;
        }
    }
}
