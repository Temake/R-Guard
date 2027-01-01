//! Phase B: run a scenario of N concurrent OTP flows against the app under test.

pub mod catcher;
pub mod exec;
pub mod limits;
pub mod report;
pub mod scenario;
pub mod template;

use std::{
    io::{BufWriter, IsTerminal, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::Value;
use tokio::{
    sync::{Semaphore, mpsc, watch},
    task::JoinSet,
};

use crate::Config;
use catcher::Catcher;
use exec::{FlowResult, Shared};
use limits::{GuardConfig, RateLimiter, ResourceGuard};
use report::Report;
use scenario::Scenario;

/// Concurrency above which a run needs `--yes` (or an interactive "y").
pub const CONFIRM_ABOVE: usize = 500;

pub struct RunOptions {
    pub scenario: PathBuf,
    pub count: Option<usize>,
    pub concurrency: Option<usize>,
    /// Override the scenario's `rate:` (requests per second).
    pub rate: Option<f64>,
    /// Override the scenario's `stop_after_failures:` (0 = never stop).
    pub stop_after_failures: Option<usize>,
    pub allow_hosts: Vec<String>,
    /// Write the JSON summary here, and per-flow detail next to it as `<name>.flows.jsonl`.
    pub report: Option<PathBuf>,
    /// Print the rendered steps for the first identity without sending anything.
    pub dry_run: bool,
    /// Use this R-Guard server instead of finding or starting one.
    pub server: Option<String>,
    /// Settings for the embedded server if one has to be started.
    pub serve: Config,
    pub quiet: bool,
    /// Skip the confirmation for very high concurrency.
    pub yes: bool,
    /// Do not hold back flows when this machine runs out of CPU or memory.
    pub no_guard: bool,
    /// Keep normal process priority instead of running below normal.
    pub normal_priority: bool,
}

#[derive(Debug)]
pub enum RunError {
    /// The scenario file or options are wrong.
    Config(String),
    /// R-Guard itself could not be started or reached.
    Setup(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Config(m) | RunError::Setup(m) => f.write_str(m),
        }
    }
}

/// Loads and validates a scenario, applying command-line overrides.
pub fn prepare(opts: &RunOptions) -> Result<Scenario, RunError> {
    let mut sc = scenario::load(&opts.scenario).map_err(RunError::Config)?;
    if let Some(c) = opts.count {
        sc.count = c;
    }
    if let Some(c) = opts.concurrency {
        sc.concurrency = c;
    }
    if let Some(r) = opts.rate {
        sc.rate = Some(r);
    }
    if let Some(n) = opts.stop_after_failures {
        sc.stop_after_failures = Some(n);
    }
    if opts.no_guard {
        sc.guard.enabled = Some(false);
    }
    sc.validate(&opts.allow_hosts).map_err(|errs| {
        RunError::Config(format!(
            "{} has {} problem(s):\n{}",
            opts.scenario.display(),
            errs.len(),
            errs.iter().map(|e| format!("  - {e}")).collect::<Vec<_>>().join("\n")
        ))
    })?;
    Ok(sc)
}

/// Asks before starting a very large run. Non-interactive or `--quiet`
/// runs never prompt: they need `--yes`.
fn confirm_big_run(sc: &Scenario, yes: bool, quiet: bool) -> Result<(), RunError> {
    if sc.concurrency <= CONFIRM_ABOVE || yes {
        return Ok(());
    }
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let question = format!(
        "{} flows at once is a lot for one machine ({cores} CPU threads here); your app, its database and R-Guard will share it.",
        sc.concurrency
    );
    if quiet || !std::io::stdin().is_terminal() {
        return Err(RunError::Config(format!("{question} Pass --yes to run it anyway, or lower -c.")));
    }
    eprint!("{question}\nContinue? [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(RunError::Config("cancelled".into()))
    }
}

/// `report.json` → `report.flows.jsonl`.
fn flows_path(report: &std::path::Path) -> PathBuf {
    let stem = report.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "report".into());
    report.with_file_name(format!("{stem}.flows.jsonl"))
}

fn first_stop(stop: &watch::Sender<Option<String>>, reason: String) {
    stop.send_if_modified(|r| {
        if r.is_none() {
            *r = Some(reason);
            true
        } else {
            false
        }
    });
}

/// Runs the scenario. Returns `None` for a dry run.
pub async fn run(opts: RunOptions) -> Result<Option<Report>, RunError> {
    let sc = prepare(&opts)?;
    if opts.dry_run {
        dry_run(&sc);
        return Ok(None);
    }
    confirm_big_run(&sc, opts.yes, opts.quiet)?;
    if !opts.normal_priority {
        limits::lower_priority();
    }

    // Find or start the R-Guard that will catch the codes. It must be the one
    // the app under test sends its SMS/email to.
    let client = reqwest::Client::builder()
        .user_agent(concat!("rguard/", env!("CARGO_PKG_VERSION")))
        .pool_max_idle_per_host(sc.concurrency)
        .build()
        .map_err(|e| RunError::Setup(e.to_string()))?;
    let mut _embedded = None;
    let catcher = match &opts.server {
        Some(url) => {
            let base = url.trim_end_matches('/').to_string();
            if !is_rguard(&client, &base).await {
                return Err(RunError::Setup(format!("no R-Guard server answering at {base}")));
            }
            Catcher::Remote { base, client: client.clone() }
        }
        None => {
            let base = format!("http://{}", opts.serve.http_addr);
            if is_rguard(&client, &base).await {
                Catcher::Remote { base, client: client.clone() }
            } else {
                let mut cfg = opts.serve.clone();
                cfg.store.max_run_size = cfg.store.max_run_size.max(sc.count);
                let server = crate::start(cfg).await.map_err(|e| {
                    RunError::Setup(format!(
                        "could not start R-Guard on {} / {}: {e} (if one is already running elsewhere, pass --server)",
                        opts.serve.http_addr, opts.serve.smtp_addr
                    ))
                })?;
                if !opts.quiet {
                    eprintln!(
                        "Started R-Guard: mock providers at {}, SMTP at {}. Your app must send its SMS/email there.",
                        server.http_url(),
                        server.smtp_addr
                    );
                }
                let c = Catcher::Local(server.store.clone());
                _embedded = Some(server);
                c
            }
        }
    };

    let new_run = catcher
        .create_run(sc.count, sc.name.clone().or_else(|| Some("rguard run".into())))
        .await
        .map_err(RunError::Setup)?;
    let rguard = catcher.describe();
    let run_id = new_run.id.clone();
    let limiter = sc.rate.map(RateLimiter::new);
    let shared = Arc::new(Shared { scenario: sc, catcher, client, run_id: run_id.clone(), allow_hosts: opts.allow_hosts.clone(), limiter });
    let sc = &shared.scenario;

    // Per-flow detail goes straight to disk, not memory.
    let flows_file = opts.report.as_deref().map(flows_path);
    let mut flows_out = match &flows_file {
        Some(p) => Some(BufWriter::new(
            std::fs::File::create(p).map_err(|e| RunError::Setup(format!("cannot write {}: {e}", p.display())))?,
        )),
        None => None,
    };

    let started_at = chrono::Utc::now();
    let t0 = Instant::now();
    let total = sc.count;
    let (stop_tx, mut stop_rx) = watch::channel::<Option<String>>(None);
    let stop_tx = Arc::new(stop_tx);
    let guard_cfg = GuardConfig {
        enabled: sc.guard.enabled.unwrap_or(true),
        max_cpu: sc.guard.max_cpu.unwrap_or(90.0),
        min_free_memory_mb: sc.guard.min_free_memory_mb,
        max_pause: sc.guard.max_pause.map_or(Duration::from_secs(60), |d| d.0),
    };
    let guard = ResourceGuard::start(guard_cfg, stop_tx.clone());

    let done = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let progress = (!opts.quiet && std::io::stderr().is_terminal()).then(|| {
        let (done, failed, guard) = (done.clone(), failed.clone(), guard.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let (d, f) = (done.load(Ordering::Relaxed), failed.load(Ordering::Relaxed));
                let note = if guard.is_paused() { "  (machine busy: holding new flows)" } else { "" };
                eprint!("\r  running  {d}/{total}  ok {}  failed {f}  ({:.1}s){note}          ", d - f, t0.elapsed().as_secs_f64());
            }
        })
    });

    // The launcher starts flows (ramp-up, guard, concurrency limit) and sends
    // each result back; this task folds results in and decides when to stop.
    let (tx, mut rx) = mpsc::unbounded_channel::<FlowResult>();
    let launcher = {
        let (shared, guard, mut stop_rx, done, failed) = (shared.clone(), guard.clone(), stop_rx.clone(), done.clone(), failed.clone());
        let identities = new_run.identities;
        tokio::spawn(async move {
            let concurrency = shared.scenario.concurrency;
            let ramp = shared.scenario.effective_ramp_up();
            let sem = Arc::new(Semaphore::new(concurrency));
            let mut set = JoinSet::new();
            for (i, ident) in identities.into_iter().enumerate() {
                if stop_rx.borrow().is_some() {
                    break;
                }
                // Ramp up: the first `concurrency` flows start spread over `ramp`.
                if i < concurrency && !ramp.is_zero() {
                    let at = t0 + ramp.mul_f64(i as f64 / concurrency as f64);
                    tokio::select! {
                        _ = tokio::time::sleep_until(at.into()) => {}
                        _ = stop_rx.changed() => break,
                    }
                }
                guard.wait_ok(&mut stop_rx).await;
                let permit = tokio::select! {
                    p = sem.clone().acquire_owned() => p.expect("semaphore open"),
                    _ = stop_rx.changed() => break,
                };
                if stop_rx.borrow().is_some() {
                    break;
                }
                let (sh, tx, done, failed) = (shared.clone(), tx.clone(), done.clone(), failed.clone());
                set.spawn(async move {
                    let r = exec::run_flow(&sh, ident).await;
                    drop(permit);
                    done.fetch_add(1, Ordering::Relaxed);
                    if !r.ok {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                    let _ = tx.send(r);
                });
                while set.try_join_next().is_some() {}
            }
            drop(tx);
            // Let in-flight flows finish, unless the run is stopping.
            loop {
                if stop_rx.borrow().is_some() {
                    set.abort_all();
                }
                tokio::select! {
                    next = set.join_next() => if next.is_none() { break },
                    _ = stop_rx.changed() => {}
                }
            }
        })
    };

    let mut agg = report::Aggregator::new(sc);
    let stop_after = sc.stop_after();
    let mut consecutive_failures = 0usize;
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut ctrl_c_done = false;
    loop {
        tokio::select! {
            r = rx.recv() => {
                let Some(r) = r else { break };
                if r.ok {
                    consecutive_failures = 0;
                } else {
                    consecutive_failures += 1;
                    if stop_after > 0 && consecutive_failures >= stop_after {
                        let last = r.steps.last().and_then(|s| s.error.clone()).unwrap_or_default();
                        first_stop(&stop_tx, format!("{consecutive_failures} flows in a row failed (last: {last}); the app looks down or broken"));
                    }
                }
                if let Some(out) = flows_out.as_mut() {
                    let _ = serde_json::to_writer(&mut *out, &r);
                    let _ = out.write_all(b"\n");
                }
                agg.add(&r);
            }
            _ = &mut ctrl_c, if !ctrl_c_done => {
                ctrl_c_done = true;
                first_stop(&stop_tx, "interrupted (Ctrl-C)".into());
            }
            _ = stop_rx.changed() => {}
        }
    }
    let _ = launcher.await;
    let machine = guard.finish();
    if let Some(p) = progress {
        p.abort();
        eprint!("\r{:100}\r", "");
    }
    if let Some(mut out) = flows_out {
        let _ = out.flush();
    }

    let stopped_reason = stop_rx.borrow().clone();
    let report = agg.finish(
        sc,
        report::RunMeta {
            rguard,
            run_id,
            started_at,
            duration_ms: t0.elapsed().as_millis() as u64,
            stopped_reason,
            // No readings (run shorter than a second, or no system info): report nothing
            // rather than placeholder values.
            machine: Some(machine).filter(|m| m.samples > 0),
            flows_file: flows_file.as_ref().map(|p| p.display().to_string()),
            rate_per_sec: sc.rate,
        },
    );
    if !opts.quiet {
        report::print(&report);
    }
    if let Some(path) = &opts.report {
        let json = serde_json::to_string_pretty(&report).unwrap_or_default();
        std::fs::write(path, json).map_err(|e| RunError::Setup(format!("cannot write report {}: {e}", path.display())))?;
        if !opts.quiet {
            println!("  Report: {}  (every flow: {})", path.display(), flows_file.as_ref().map_or(String::new(), |p| p.display().to_string()));
        }
    }
    Ok(Some(report))
}

async fn is_rguard(client: &reqwest::Client, base: &str) -> bool {
    let Ok(r) = client.get(format!("{base}/health")).timeout(Duration::from_secs(1)).send().await else {
        return false;
    };
    r.json::<Value>().await.is_ok_and(|v| v["status"] == "ok" && v.get("max_run_size").is_some())
}

/// Shows what identity 1 would send, with placeholders for values that only
/// exist at run time.
fn dry_run(sc: &Scenario) {
    use template::{Vars, render_text, render_value};

    let ident = crate::store::Identity { index: 1, phone: "+12015550100".into(), email: "u1.rDRYRUN@rguard.test".into() };
    let mut vars: Vars = exec::identity_vars(sc, "rDRYRUN", &ident);
    println!("Dry run of {} ({} identities, concurrency {}) - nothing is sent.", sc.name.as_deref().unwrap_or("scenario"), sc.count, sc.concurrency);
    println!("Identity 1: phone {}  email {}\n", ident.phone, ident.email);

    let show = |r: Result<String, String>| r.unwrap_or_else(|e| format!("<{e}>"));
    for (i, step) in sc.steps.iter().enumerate() {
        println!("{}. {}", i + 1, step.display_name(i));
        if let Some(r) = &step.request {
            let target = match (&r.url, &r.path) {
                (Some(u), _) => show(render_text(u, &vars)),
                (_, Some(p)) => format!("{}{}", sc.target.trim_end_matches('/'), show(render_text(p, &vars))),
                _ => String::new(),
            };
            println!("   {} {target}", r.method.to_ascii_uppercase());
            for (k, v) in sc.headers.iter().chain(&r.headers) {
                println!("   {k}: {}", show(render_text(v, &vars)));
            }
            if let Some(j) = &r.json {
                let rendered = render_value(j, &vars).map(|v| v.to_string());
                println!("   json {}", show(rendered));
            }
            if let Some(f) = &r.form {
                let rendered = render_value(&serde_json::to_value(f).unwrap_or_default(), &vars).map(|v| v.to_string());
                println!("   form {}", show(rendered));
            }
            if let Some(b) = &r.body {
                println!("   body {}", show(render_text(b, &vars)));
            }
            for var in step.extract.keys() {
                vars.set(var.clone(), Value::String(format!("<{var}>")));
            }
        }
        if let Some(w) = &step.wait_otp {
            let var = w.var.clone().unwrap_or_else(|| "otp".into());
            println!("   wait up to {:?} for a code -> {{{{{var}}}}}", w.timeout.map_or(sc.otp_timeout(), |d| d.0));
            vars.set(var.clone(), Value::String(format!("<{var}>")));
        }
        if let Some(w) = &step.wait_message {
            let var = w.var.clone().unwrap_or_else(|| "link".into());
            println!("   wait up to {:?} for a message link -> {{{{{var}}}}}", w.timeout.map_or(sc.otp_timeout(), |d| d.0));
            vars.set(var.clone(), Value::String(format!("<{var}>")));
        }
        if let Some(d) = step.sleep {
            println!("   sleep {:?}", d.0);
        }
    }
}
