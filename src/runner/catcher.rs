//! Where the runner gets identities and codes from: the R-Guard store in this
//! process, or an R-Guard server that is already running.

use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::store::{Channel, Identity, Message, Store, WaitQuery};

pub struct NewRun {
    pub id: String,
    pub identities: Vec<Identity>,
}

/// A message the runner waited for.
pub struct Caught {
    pub code: Option<String>,
    pub links: Vec<String>,
    pub received_at: Option<DateTime<Utc>>,
}

pub enum Catcher {
    Local(Arc<Store>),
    Remote { base: String, client: reqwest::Client },
}

pub struct WaitFor<'a> {
    pub channel: Option<Channel>,
    pub wait: Duration,
    pub pattern: Option<&'a str>,
    pub require_code: bool,
}

impl Catcher {
    pub fn describe(&self) -> String {
        match self {
            Catcher::Local(_) => "in-process".into(),
            Catcher::Remote { base, .. } => base.clone(),
        }
    }

    pub async fn create_run(&self, count: usize, label: Option<String>) -> Result<NewRun, String> {
        match self {
            Catcher::Local(store) => {
                let run = store.create_run(count, label).map_err(|e| e.to_string())?;
                Ok(NewRun { id: run.id.clone(), identities: run.identities.clone() })
            }
            Catcher::Remote { base, client } => {
                let r = client
                    .post(format!("{base}/api/runs"))
                    .json(&json!({ "count": count, "label": label }))
                    .send()
                    .await
                    .map_err(|e| format!("R-Guard at {base}: {e}"))?;
                let status = r.status();
                let body: Value = r.json().await.map_err(|e| e.to_string())?;
                if !status.is_success() {
                    return Err(body["detail"].as_str().unwrap_or("could not create run").to_string());
                }
                #[derive(Deserialize)]
                struct R {
                    id: String,
                    identities: Vec<Identity>,
                }
                let r: R = serde_json::from_value(body).map_err(|e| e.to_string())?;
                Ok(NewRun { id: r.id, identities: r.identities })
            }
        }
    }

    /// Waits for a code (or any message) for one identity. `Ok(None)` = timed out.
    pub async fn wait(&self, run_id: &str, ident: &Identity, w: &WaitFor<'_>) -> Result<Option<Caught>, String> {
        match self {
            Catcher::Local(store) => {
                let q = WaitQuery {
                    channel: w.channel,
                    pattern: w.pattern.map(Regex::new).transpose().map_err(|e| e.to_string())?,
                    wait: w.wait,
                    require_code: w.require_code,
                    mark_read: true,
                    include_read: false,
                };
                let found = match w.channel {
                    Some(Channel::Sms) => store.wait(&ident.phone, &q).await,
                    Some(Channel::Email) => store.wait(&ident.email, &q).await,
                    None => tokio::select! {
                        r = store.wait(&ident.phone, &q) => r,
                        r = store.wait(&ident.email, &q) => r,
                    },
                };
                Ok(found.map(|(m, code): (Message, _)| Caught { code, links: m.links, received_at: Some(m.received_at) }))
            }
            Catcher::Remote { base, client } => {
                let mut q: Vec<(&str, String)> = vec![("wait", format!("{}ms", w.wait.as_millis()))];
                if let Some(c) = w.channel {
                    q.push(("channel", super::scenario::channel_name(c).into()));
                }
                if let Some(p) = w.pattern {
                    q.push(("pattern", p.into()));
                }
                let qs = serde_urlencoded::to_string(&q).unwrap_or_default();
                let what = if w.require_code { "otp" } else { "latest" };
                let url = format!("{base}/api/runs/{run_id}/identities/{}/{what}?{qs}", ident.index);
                // The server caps a single wait; allow it a little extra time to answer.
                let r = client
                    .get(url)
                    .timeout(w.wait + Duration::from_secs(10))
                    .send()
                    .await
                    .map_err(|e| format!("R-Guard at {base}: {e}"))?;
                let status = r.status().as_u16();
                let body: Value = r.json().await.unwrap_or(Value::Null);
                match status {
                    200 => Ok(Some(Caught {
                        code: body["code"].as_str().map(str::to_string),
                        links: body["links"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|l| l.as_str().map(str::to_string)).collect())
                            .unwrap_or_default(),
                        received_at: body["message"]["received_at"].as_str().and_then(|t| t.parse().ok()),
                    })),
                    404 if body["error"] == "timeout" => Ok(None),
                    _ => Err(format!("R-Guard answered {status}: {}", body["detail"].as_str().unwrap_or(""))),
                }
            }
        }
    }
}
