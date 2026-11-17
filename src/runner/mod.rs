//! Phase B: run a scenario of N concurrent OTP flows against the app under test.

pub mod catcher;
pub mod exec;
pub mod report;
pub mod scenario;
pub mod template;

use std::{
    io::IsTerminal,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::Value;
use tokio::{sync::Semaphore, task::JoinSet};

use crate::Config;
use catcher::Catcher;
use exec::Shared;
use report::Report;
use scenario::Scenario;

pub struct RunOptions {
    pub scenario: PathBuf,
    pub count: Option<usize>,
    pub concurrency: Option<usize>,
    pub allow_hosts: Vec<String>,
    /// Write the full JSON report here.
    pub report: Option<PathBuf>,
    /// Print the rendered steps for the first identity without sending anything.
    pub dry_run: bool,
    /// Use this R-Guard server instead of finding or starting one.
    pub server: Option<String>,
    /// Settings for the embedded server if one has to be started.
    pub serve: Config,
    pub quiet: bool,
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

/// Runs the scenario. Returns `None` for a dry run.
pub async fn run(opts: RunOptions) -> Result<Option<Report>, RunError> {
    let sc = prepare(&opts)?;
    if opts.dry_run {
        dry_run(&sc);
        return Ok(None);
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
    let shared = Arc::new(Shared { scenario: sc, catcher, client, run_id: run_id.clone(), allow_hosts: opts.allow_hosts.clone() });

    let started_at = chrono::Utc::now();
    let t0 = Instant::now();
    let done = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let total = shared.scenario.count;

    let progress = (!opts.quiet && std::io::stderr().is_terminal()).then(|| {
        let (done, failed) = (done.clone(), failed.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let (d, f) = (done.load(Ordering::Relaxed), failed.load(Ordering::Relaxed));
                eprint!("\r  running  {d}/{total}  ok {}  failed {f}  ({:.1}s)   ", d - f, t0.elapsed().as_secs_f64());
            }
        })
    });

    // Launch flows: at most `concurrency` in flight, optionally ramped up.
    let sem = Arc::new(Semaphore::new(shared.scenario.concurrency));
    let ramp = shared.scenario.ramp_up.map(|d| d.0);
    let mut set = JoinSet::new();
    let mut results = Vec::with_capacity(total);
    let mut interrupted = false;
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    let launch = async {
        for (i, ident) in new_run.identities.into_iter().enumerate() {
            if let Some(r) = ramp {
                tokio::time::sleep_until((t0 + r.mul_f64(i as f64 / total as f64)).into()).await;
            }
            let permit = sem.clone().acquire_owned().await.expect("semaphore open");
            let (sh, done, failed) = (shared.clone(), done.clone(), failed.clone());
            set.spawn(async move {
                let r = exec::run_flow(&sh, ident).await;
                drop(permit);
                done.fetch_add(1, Ordering::Relaxed);
                if !r.ok {
                    failed.fetch_add(1, Ordering::Relaxed);
                }
                r
            });
            // Collect finished flows as we go so memory stays flat.
            while let Some(Ok(r)) = set.try_join_next() {
                results.push(r);
            }
        }
    };
    tokio::select! {
        _ = launch => {}
        _ = &mut ctrl_c => interrupted = true,
    }
    if !interrupted {
        loop {
            tokio::select! {
                next = set.join_next() => match next {
                    Some(Ok(r)) => results.push(r),
                    Some(Err(_)) => {}
                    None => break,
                },
                _ = &mut ctrl_c => { interrupted = true; break; }
            }
        }
    }
    if interrupted {
        set.abort_all();
        while let Some(r) = set.join_next().await {
            if let Ok(r) = r {
                results.push(r);
            }
        }
    }
    if let Some(p) = progress {
        p.abort();
        eprint!("\r{:80}\r", "");
    }

    let report = report::build(
        &shared.scenario,
        report::RunMeta { rguard, run_id, started_at, duration_ms: t0.elapsed().as_millis() as u64, interrupted },
        results,
    );
    if !opts.quiet {
        report::print(&report);
    }
    if let Some(path) = &opts.report {
        let json = serde_json::to_string_pretty(&report).unwrap_or_default();
        std::fs::write(path, json).map_err(|e| RunError::Setup(format!("cannot write report {}: {e}", path.display())))?;
        if !opts.quiet {
            println!("  Full report: {}", path.display());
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
