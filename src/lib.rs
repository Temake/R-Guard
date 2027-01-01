//! R-Guard: a local catcher for OTP SMS and email, built for bulk testing of
//! apps and APIs that authenticate with one-time codes.
//!
//! * Mock SMS/email provider endpoints and an SMTP server receive what the app sends.
//! * Runs hand out N fictional phone numbers and emails at once.
//! * Tests wait for codes over a REST API; everything expires after a TTL.

pub mod api;
pub mod discover;
pub mod otp;
pub mod phone;
pub mod providers;
pub mod runner;
pub mod smtp;
pub mod store;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use tokio::{net::TcpListener, task::JoinHandle};

pub use store::{Store, StoreConfig};

#[derive(Debug, Clone)]
pub struct Config {
    pub http_addr: SocketAddr,
    pub smtp_addr: SocketAddr,
    pub sweep_interval: Duration,
    pub store: StoreConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            http_addr: ([127, 0, 0, 1], 7878).into(),
            smtp_addr: ([127, 0, 0, 1], 2525).into(),
            sweep_interval: Duration::from_secs(5),
            store: StoreConfig::default(),
        }
    }
}

/// A running server. Dropping it stops all its tasks.
pub struct Server {
    pub http_addr: SocketAddr,
    pub smtp_addr: SocketAddr,
    pub store: Arc<Store>,
    tasks: Vec<JoinHandle<()>>,
}

impl Server {
    pub fn http_url(&self) -> String {
        format!("http://{}", self.http_addr)
    }

    /// Resolves when any server task stops (normally never).
    pub async fn wait(&mut self) {
        if let Some(t) = self.tasks.first_mut() {
            let _ = t.await;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

pub async fn start(cfg: Config) -> std::io::Result<Server> {
    let store = Arc::new(Store::new(cfg.store.clone()));
    let http = TcpListener::bind(cfg.http_addr).await?;
    let smtp = TcpListener::bind(cfg.smtp_addr).await?;
    let http_addr = http.local_addr()?;
    let smtp_addr = smtp.local_addr()?;

    let app = api::router(store.clone());
    let http_task = tokio::spawn(async move {
        if let Err(e) = axum::serve(http, app).await {
            tracing::error!(error = %e, "http server stopped");
        }
    });
    let smtp_task = tokio::spawn(smtp::serve(smtp, store.clone()));
    let sweeper = {
        let store = store.clone();
        let every = cfg.sweep_interval;
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            loop {
                tick.tick().await;
                store.sweep();
            }
        })
    };

    Ok(Server { http_addr, smtp_addr, store, tasks: vec![http_task, smtp_task, sweeper] })
}

/// Parses `500ms`, `30s`, `10m`, `1h`, or a bare number of seconds (`2.5`).
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (num, mult) = if let Some(n) = s.strip_suffix("ms") {
        (n, 0.001)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60.0)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3600.0)
    } else {
        (s, 1.0)
    };
    let v: f64 = num.trim().parse().map_err(|_| format!("invalid duration `{s}` (use e.g. 500ms, 30s, 10m, 1h)"))?;
    if !v.is_finite() || v < 0.0 {
        return Err(format!("invalid duration `{s}`"));
    }
    Ok(Duration::from_secs_f64(v * mult))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("30").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("-1").is_err());
    }
}
