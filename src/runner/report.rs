//! Aggregates flow results into a report, printed and optionally saved as JSON.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::{exec::FlowResult, scenario::Scenario};

#[derive(Debug, Serialize)]
pub struct Latency {
    pub count: usize,
    pub avg_ms: u64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub p99_ms: u64,
    pub max_ms: u64,
}

impl Latency {
    pub fn of(mut v: Vec<u64>) -> Option<Latency> {
        if v.is_empty() {
            return None;
        }
        v.sort_unstable();
        let pct = |p: f64| v[(((v.len() as f64) * p).ceil() as usize).clamp(1, v.len()) - 1];
        Some(Latency {
            count: v.len(),
            avg_ms: v.iter().sum::<u64>() / v.len() as u64,
            p50_ms: pct(0.50),
            p95_ms: pct(0.95),
            p99_ms: pct(0.99),
            max_ms: *v.last().unwrap(),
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

#[derive(Debug, Serialize)]
pub struct Report {
    pub scenario: Option<String>,
    pub target: String,
    pub rguard: String,
    pub run_id: String,
    pub count: usize,
    pub concurrency: usize,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub interrupted: bool,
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
    pub flows: Vec<FlowResult>,
}

pub struct RunMeta {
    pub rguard: String,
    pub run_id: String,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub interrupted: bool,
}

pub fn build(sc: &Scenario, meta: RunMeta, mut flows: Vec<FlowResult>) -> Report {
    flows.sort_by_key(|f| f.index);
    let completed = flows.len();
    let ok = flows.iter().filter(|f| f.ok).count();

    let mut steps: Vec<StepReport> = sc
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| StepReport { step: i + 1, name: s.display_name(i), kind: s.kind().label(), ok: 0, failed: 0, skipped: 0, latency: None })
        .collect();
    let mut lat: Vec<Vec<u64>> = vec![Vec::new(); sc.steps.len()];
    let mut delivery = Vec::new();
    let mut groups: BTreeMap<(usize, String), FailureGroup> = BTreeMap::new();

    for f in &flows {
        for o in &f.steps {
            lat[o.step].push(o.elapsed_ms);
            if let Some(d) = o.delivery_ms {
                delivery.push(d);
            }
            if o.ok {
                steps[o.step].ok += 1;
            } else {
                steps[o.step].failed += 1;
                let reason = o.error.clone().unwrap_or_default();
                let g = groups.entry((o.step, reason.clone())).or_insert_with(|| FailureGroup {
                    step: o.step + 1,
                    step_name: steps[o.step].name.clone(),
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
        for s in steps.iter_mut().skip(f.steps.len()) {
            s.skipped += 1;
        }
    }
    for (s, l) in steps.iter_mut().zip(lat) {
        s.latency = Latency::of(l);
    }
    let mut failures: Vec<FailureGroup> = groups.into_values().collect();
    failures.sort_by(|a, b| b.count.cmp(&a.count).then(a.step.cmp(&b.step)));

    let secs = (meta.duration_ms as f64 / 1000.0).max(0.001);
    Report {
        scenario: sc.name.clone(),
        target: sc.target.clone(),
        rguard: meta.rguard,
        run_id: meta.run_id,
        count: sc.count,
        concurrency: sc.concurrency,
        started_at: meta.started_at,
        duration_ms: meta.duration_ms,
        interrupted: meta.interrupted,
        flows_completed: completed,
        flows_ok: ok,
        flows_failed: completed - ok,
        success_rate: if completed == 0 { 0.0 } else { ok as f64 / completed as f64 },
        flows_per_sec: completed as f64 / secs,
        otp_delivery: Latency::of(delivery),
        flow_duration: Latency::of(flows.iter().map(|f| f.elapsed_ms).collect()),
        steps,
        failures,
        flows,
    }
}

fn ms(v: u64) -> String {
    if v >= 10_000 { format!("{:.1}s", v as f64 / 1000.0) } else { format!("{v}ms") }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}

pub fn print(r: &Report) {
    println!();
    println!("R-Guard run{}", r.scenario.as_ref().map(|n| format!("  {n}")).unwrap_or_default());
    println!("  target      {}", r.target);
    println!("  run         {} ({} identities, concurrency {}, codes via {})", r.run_id, r.count, r.concurrency, r.rguard);
    println!("  duration    {:.1}s ({:.1} flows/s)", r.duration_ms as f64 / 1000.0, r.flows_per_sec);
    if r.interrupted {
        println!("  INTERRUPTED after {} of {} flows", r.flows_completed, r.count);
    }
    println!();
    let verdict = if r.flows_failed == 0 { "PASS" } else { "FAIL" };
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

    #[test]
    fn percentiles() {
        let l = Latency::of((1..=100).collect()).unwrap();
        assert_eq!((l.p50_ms, l.p95_ms, l.p99_ms, l.max_ms, l.avg_ms), (50, 95, 99, 100, 50));
        let one = Latency::of(vec![7]).unwrap();
        assert_eq!((one.p50_ms, one.p99_ms), (7, 7));
        assert!(Latency::of(vec![]).is_none());
    }
}
