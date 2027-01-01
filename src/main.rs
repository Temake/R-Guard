use std::{net::SocketAddr, path::PathBuf, process::ExitCode, time::Duration};

use clap::{Args, Parser, Subcommand};
use r_guard::{
    Config, StoreConfig,
    discover::{self, Overrides},
    parse_duration,
    phone::PhoneScheme,
    runner::{self, RunError, RunOptions},
};

/// R-Guard: catch OTP SMS and email from the app under test, and run bulk
/// signup/login flows against it.
///
/// Point your app's SMS provider base URL (Twilio, Vonage, Termii, Africa's
/// Talking, AWS SNS, SendGrid, Resend) at the HTTP address and its SMTP host at
/// the SMTP address. No real messages are sent anywhere.
#[derive(Parser, Debug)]
#[command(version, about, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Start the catcher (the default when no command is given).
    Serve(ServeArgs),
    /// Run a scenario: N concurrent OTP flows against your app, then a report.
    Run(RunArgs),
    /// Read your app (NestJS / FastAPI / Express code, or an OpenAPI spec)
    /// and write a scenario for it. Nothing is uploaded anywhere.
    Discover(DiscoverArgs),
}

#[derive(Args, Debug)]
struct DiscoverArgs {
    /// Project folder, OpenAPI/Swagger file, or URL of the running app
    /// (e.g. http://localhost:8000 to read its /openapi.json).
    source: String,

    /// Where to write the scenario.
    #[arg(short, long, default_value = "rguard.yaml")]
    out: PathBuf,

    /// Overwrite --out if it exists.
    #[arg(long)]
    force: bool,

    /// Base URL of the app (default: guessed from the code or spec).
    #[arg(long)]
    target: Option<String>,

    /// Print everything that was found as JSON instead of writing a scenario.
    #[arg(long)]
    json: bool,

    /// Use this endpoint to sign up, e.g. "POST /api/auth/register".
    #[arg(long, value_name = "ENDPOINT")]
    signup: Option<String>,

    /// Use this endpoint to send the OTP, e.g. "POST /auth/otp/send".
    #[arg(long, value_name = "ENDPOINT")]
    send_otp: Option<String>,

    /// Use this endpoint to verify the OTP.
    #[arg(long, value_name = "ENDPOINT")]
    verify: Option<String>,

    /// Use this endpoint to check that login worked, e.g. "GET /users/me".
    #[arg(long, value_name = "ENDPOINT")]
    me: Option<String>,

    /// Allow reading the spec from a host that is not local or private.
    #[arg(long = "allow-host", value_name = "HOST")]
    allow_hosts: Vec<String>,
}

#[derive(Args, Debug, Clone)]
struct ServeArgs {
    /// HTTP address for the API, mock providers and web UI.
    #[arg(long, default_value = "127.0.0.1:7878")]
    http: SocketAddr,

    /// SMTP address for catching email.
    #[arg(long, default_value = "127.0.0.1:2525")]
    smtp: SocketAddr,

    /// How long a message lives before it is deleted.
    #[arg(long, default_value = "10m", value_parser = parse_duration)]
    ttl: Duration,

    /// How long a run (and its generated numbers/emails) lives.
    #[arg(long, default_value = "60m", value_parser = parse_duration)]
    run_ttl: Duration,

    /// Longest a single wait request may block.
    #[arg(long, default_value = "120s", value_parser = parse_duration)]
    max_wait: Duration,

    /// Largest number of identities one run may create.
    #[arg(long, default_value_t = 10_000)]
    max_run_size: usize,

    /// Messages kept per inbox; older ones are dropped first.
    #[arg(long, default_value_t = 100)]
    max_per_inbox: usize,

    /// Domain for generated email addresses (keep it on a reserved TLD like .test).
    #[arg(long, default_value = "rguard.test")]
    email_domain: String,

    /// Generate numbers as PREFIX + counter instead of US 555-01XX fictional numbers.
    /// Make sure the range is not in service.
    #[arg(long)]
    phone_prefix: Option<String>,

    /// Counter digits appended to --phone-prefix.
    #[arg(long, default_value_t = 6, requires = "phone_prefix")]
    phone_digits: u32,
}

#[derive(Args, Debug)]
struct RunArgs {
    /// Scenario file (YAML or JSON).
    scenario: PathBuf,

    /// Override the scenario's count (number of identities / flows).
    #[arg(short = 'n', long)]
    count: Option<usize>,

    /// Override the scenario's concurrency (flows in flight at once).
    #[arg(short = 'c', long)]
    concurrency: Option<usize>,

    /// At most this many requests per second to your app (across all flows).
    #[arg(long, value_name = "PER_SEC")]
    rate: Option<f64>,

    /// Stop after this many flows in a row fail (default 50; 0 = never stop).
    #[arg(long, value_name = "N")]
    stop_after_failures: Option<usize>,

    /// Run very high concurrency (above 500) without asking.
    #[arg(short, long)]
    yes: bool,

    /// Do not hold back new flows when this machine runs low on CPU or memory.
    #[arg(long)]
    no_guard: bool,

    /// Keep normal process priority (by default R-Guard runs below normal
    /// so your desktop and app stay responsive).
    #[arg(long)]
    normal_priority: bool,

    /// Allow a target host that is not local or private (your own staging server).
    /// Repeat for several hosts.
    #[arg(long = "allow-host", value_name = "HOST")]
    allow_hosts: Vec<String>,

    /// Write the JSON report to this file, and every flow to <name>.flows.jsonl next to it.
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,

    /// Show what the first identity would send, without sending anything.
    #[arg(long)]
    dry_run: bool,

    /// Use an R-Guard server that is already running at this URL.
    /// By default one answering on --http is used, otherwise one is started.
    #[arg(long, value_name = "URL")]
    server: Option<String>,

    /// Only print errors; rely on the exit code and --report.
    #[arg(short, long)]
    quiet: bool,

    #[command(flatten)]
    serve: ServeArgs,
}

impl ServeArgs {
    fn config(&self) -> Result<Config, String> {
        let phone_scheme = match &self.phone_prefix {
            Some(prefix) => {
                let digits: String = prefix.chars().filter(char::is_ascii_digit).collect();
                if digits.is_empty() || self.phone_digits == 0 || digits.len() as u32 + self.phone_digits > 15 {
                    return Err("--phone-prefix needs digits, and prefix + --phone-digits must be at most 15 digits (E.164)".into());
                }
                PhoneScheme::Prefix { prefix: format!("+{digits}"), width: self.phone_digits }
            }
            None => PhoneScheme::UsFictional,
        };
        Ok(Config {
            http_addr: self.http,
            smtp_addr: self.smtp,
            sweep_interval: Duration::from_secs(5),
            store: StoreConfig {
                message_ttl: self.ttl,
                run_ttl: self.run_ttl,
                max_wait: self.max_wait,
                max_run_size: self.max_run_size,
                max_messages_per_inbox: self.max_per_inbox.max(1),
                email_domain: self.email_domain.trim().to_ascii_lowercase(),
                phone_scheme,
            },
        })
    }
}

fn init_logging(default: &str) {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| default.into()))
        .init();
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Run(args)) => run(args).await,
        Some(Command::Serve(args)) => serve(args).await,
        Some(Command::Discover(args)) => discover_cmd(args).await,
        None => serve(cli.serve).await,
    }
}

async fn serve(args: ServeArgs) -> ExitCode {
    init_logging("r_guard=info,rguard=info");
    let cfg = match args.config() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    for (name, addr) in [("--http", cfg.http_addr), ("--smtp", cfg.smtp_addr)] {
        if !addr.ip().is_loopback() {
            tracing::warn!(
                "{name} {addr} is reachable from other machines. R-Guard has no authentication: \
                 anyone who can reach it can read every captured code."
            );
        }
    }

    let mut server = match r_guard::start(cfg).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: could not start R-Guard: {e}");
            return ExitCode::FAILURE;
        }
    };

    tracing::info!("R-Guard {} running", env!("CARGO_PKG_VERSION"));
    tracing::info!("  web UI / API / mock providers: {}", server.http_url());
    tracing::info!("  SMTP:                          {}", server.smtp_addr);
    tracing::info!("  messages expire after {:?}, runs after {:?}", server.store.cfg.message_ttl, server.store.cfg.run_ttl);

    tokio::select! {
        _ = server.wait() => {}
        _ = tokio::signal::ctrl_c() => tracing::info!("shutting down"),
    }
    ExitCode::SUCCESS
}

/// Exit codes: 0 all flows passed, 1 some flows failed, 2 bad scenario or options, 3 setup error.
async fn run(args: RunArgs) -> ExitCode {
    // Per-message logs would drown the progress line during a bulk run.
    init_logging("r_guard=warn,rguard=warn");
    let serve = match args.serve.config() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let opts = RunOptions {
        scenario: args.scenario,
        count: args.count,
        concurrency: args.concurrency,
        rate: args.rate,
        stop_after_failures: args.stop_after_failures,
        allow_hosts: args.allow_hosts,
        report: args.report,
        dry_run: args.dry_run,
        server: args.server,
        serve,
        quiet: args.quiet,
        yes: args.yes,
        no_guard: args.no_guard,
        normal_priority: args.normal_priority,
    };
    match runner::run(opts).await {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(report)) if report.flows_failed == 0 && !report.interrupted => ExitCode::SUCCESS,
        Ok(Some(_)) => ExitCode::FAILURE,
        Err(RunError::Config(e)) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
        Err(RunError::Setup(e)) => {
            eprintln!("error: {e}");
            ExitCode::from(3)
        }
    }
}

/// Exit codes: 0 scenario written, 2 nothing usable found or bad options.
async fn discover_cmd(args: DiscoverArgs) -> ExitCode {
    let d = match discover::discover(&args.source, &args.allow_hosts).await {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&discover::generate::roles_json(&d)).unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    discover::print_summary(&d);
    if d.endpoints.is_empty() {
        return ExitCode::from(2);
    }

    let target = args.target.clone().or_else(|| d.target.clone()).unwrap_or_else(|| "http://localhost:3000".into());
    let over = Overrides { signup: args.signup, send_otp: args.send_otp, verify: args.verify, me: args.me };
    let generated = match discover::generate::generate(&d, &target, &args.source, &over) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("
error: {e}");
            return ExitCode::from(2);
        }
    };

    println!("
Flow:");
    for (i, (role, label)) in generated.flow.iter().enumerate() {
        println!("  {}. {:<22}{label}", i + 1, role.label());
    }
    for n in &generated.notes {
        println!("  check: {n}");
    }
    if args.out.exists() && !args.force {
        eprintln!("
error: {} already exists (use --force to overwrite, or -o another file)", args.out.display());
        return ExitCode::from(2);
    }
    if let Err(e) = std::fs::write(&args.out, &generated.yaml) {
        eprintln!("error: cannot write {}: {e}", args.out.display());
        return ExitCode::from(3);
    }
    println!("
Wrote {} (target {target}). Next:", args.out.display());
    println!("  rguard run {} --dry-run", args.out.display());
    println!("  rguard run {}", args.out.display());
    ExitCode::SUCCESS
}
