//! In-memory storage of runs, inboxes and messages, with TTL expiry.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use dashmap::{DashMap, mapref::entry::Entry};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::{
    otp,
    phone::{self, PhoneScheme},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Sms,
    Email,
}

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub id: String,
    pub channel: Channel,
    /// Which mock received it: "twilio", "smtp", "sendgrid", ...
    pub provider: String,
    pub to: String,
    pub from: Option<String>,
    pub subject: Option<String>,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    pub otp: Option<String>,
    pub links: Vec<String>,
    pub received_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub read: bool,
    #[serde(skip)]
    born: Instant,
}

/// A message as handed over by a mock provider or the SMTP server.
pub struct NewMessage {
    pub channel: Channel,
    pub provider: &'static str,
    pub to: String,
    pub from: Option<String>,
    pub subject: Option<String>,
    pub body: String,
    pub html: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunLink {
    pub run_id: String,
    pub index: usize,
}

struct InboxState {
    messages: Vec<Message>,
    last_activity: Instant,
    expired: u64,
}

pub struct Inbox {
    pub address: String,
    /// Set when the address was generated for a run; such inboxes live as long
    /// as the run, unlinked (catch-all) inboxes vanish once idle and empty.
    pub run: Option<RunLink>,
    state: Mutex<InboxState>,
    notify: Notify,
}

impl Inbox {
    fn new(address: String, run: Option<RunLink>) -> Self {
        Inbox {
            address,
            run,
            state: Mutex::new(InboxState { messages: Vec::new(), last_activity: Instant::now(), expired: 0 }),
            notify: Notify::new(),
        }
    }

    pub fn messages(&self) -> Vec<Message> {
        self.state.lock().unwrap().messages.clone()
    }

    pub fn expired_count(&self) -> u64 {
        self.state.lock().unwrap().expired
    }

    fn take(&self, q: &WaitQuery) -> Option<(Message, Option<String>)> {
        let mut st = self.state.lock().unwrap();
        st.last_activity = Instant::now();
        let channel_ok = |m: &Message| q.channel.is_none_or(|c| c == m.channel);
        let code_of = |m: &Message| match &q.pattern {
            Some(re) => {
                let scan = format!("{}\n{}", m.subject.as_deref().unwrap_or(""), m.body);
                otp::extract_with(re, &scan)
            }
            None => m.otp.clone(),
        };
        // Newest first: after a "resend code" the latest code is the valid one.
        let (pos, code) = st.messages.iter().enumerate().rev().find_map(|(i, m)| {
            if !channel_ok(m) || (m.read && !q.include_read) {
                return None;
            }
            let code = code_of(m);
            (code.is_some() || !q.require_code).then_some((i, code))
        })?;
        if q.mark_read {
            for m in st.messages[..=pos].iter_mut().filter(|m| q.channel.is_none_or(|c| c == m.channel)) {
                m.read = true;
            }
        }
        Some((st.messages[pos].clone(), code))
    }
}

#[derive(Debug, Clone)]
pub struct WaitQuery {
    pub channel: Option<Channel>,
    pub pattern: Option<Regex>,
    pub wait: Duration,
    /// Only return messages that contain a code.
    pub require_code: bool,
    /// Mark the returned message (and older ones) as read so the next call
    /// waits for a fresh message.
    pub mark_read: bool,
    pub include_read: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub index: usize,
    pub phone: String,
    pub email: String,
}

#[derive(Debug, Serialize)]
pub struct Run {
    pub id: String,
    pub label: Option<String>,
    pub count: usize,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub identities: Vec<Identity>,
    #[serde(skip)]
    born: Instant,
}

#[derive(Debug, Default, Serialize)]
pub struct ChannelStats {
    pub identities_received: usize,
    pub identities_missing: usize,
    pub identities_with_otp: usize,
    pub identities_with_multiple: usize,
    pub total_messages: usize,
    pub missing_indexes: Vec<usize>,
}

#[derive(Debug, Serialize)]
pub struct RunReport {
    pub run_id: String,
    pub label: Option<String>,
    pub count: usize,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub sms: ChannelStats,
    pub email: ChannelStats,
}

/// A pending Twilio Verify style verification.
#[derive(Debug, Clone)]
pub struct Verification {
    pub sid: String,
    pub service: String,
    pub to: String,
    pub channel: String,
    pub code: String,
    pub created_at: DateTime<Utc>,
    born: Instant,
}

#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub message_ttl: Duration,
    pub run_ttl: Duration,
    pub max_wait: Duration,
    pub max_run_size: usize,
    pub max_messages_per_inbox: usize,
    pub email_domain: String,
    pub phone_scheme: PhoneScheme,
}

impl Default for StoreConfig {
    fn default() -> Self {
        StoreConfig {
            message_ttl: Duration::from_secs(10 * 60),
            run_ttl: Duration::from_secs(60 * 60),
            max_wait: Duration::from_secs(120),
            max_run_size: 10_000,
            max_messages_per_inbox: 100,
            email_domain: "rguard.test".into(),
            phone_scheme: PhoneScheme::UsFictional,
        }
    }
}

#[derive(Debug)]
pub enum StoreError {
    InvalidCount(String),
    PoolExhausted,
    RunNotFound,
    RunExpired,
    IdentityNotFound,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::InvalidCount(m) => f.write_str(m),
            StoreError::PoolExhausted => f.write_str("phone number pool exhausted; delete old runs or use --phone-prefix with more digits"),
            StoreError::RunNotFound => f.write_str("run not found"),
            StoreError::RunExpired => f.write_str("run expired and was deleted"),
            StoreError::IdentityNotFound => f.write_str("identity not found in run"),
        }
    }
}

pub struct Store {
    pub cfg: StoreConfig,
    inboxes: DashMap<String, Arc<Inbox>>,
    runs: DashMap<String, Arc<Run>>,
    /// Recently expired run ids, so lookups can answer 410 instead of 404.
    expired_runs: DashMap<String, Instant>,
    pub verifications: DashMap<String, Verification>,
    phone_cursor: AtomicU64,
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}

pub fn random_digits(len: usize) -> String {
    let mut n = uuid::Uuid::new_v4().as_u128();
    (0..len.clamp(1, 30))
        .map(|_| {
            let d = (n % 10) as u8;
            n /= 10;
            char::from(b'0' + d)
        })
        .collect()
}

fn add_ttl(t: DateTime<Utc>, ttl: Duration) -> DateTime<Utc> {
    t + chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::MAX)
}

impl Store {
    pub fn new(cfg: StoreConfig) -> Self {
        Store {
            cfg,
            inboxes: DashMap::new(),
            runs: DashMap::new(),
            expired_runs: DashMap::new(),
            verifications: DashMap::new(),
            phone_cursor: AtomicU64::new(0),
        }
    }

    // ---- messages -------------------------------------------------------

    pub fn deliver(&self, new: NewMessage) -> Message {
        let to = phone::normalize_address(&new.to);
        let body = if new.body.trim().is_empty() {
            new.html.as_deref().map(otp::html_to_text).unwrap_or_default()
        } else {
            new.body
        };
        let scan = match &new.subject {
            Some(s) => format!("{s}\n{body}"),
            None => body.clone(),
        };
        let mut links = otp::extract_links(&body);
        if let Some(html) = &new.html {
            for l in otp::extract_links(html) {
                if !links.contains(&l) {
                    links.push(l);
                }
            }
        }
        let now = Utc::now();
        let msg = Message {
            id: new_id("m"),
            channel: new.channel,
            provider: new.provider.to_string(),
            to: to.clone(),
            from: new.from,
            subject: new.subject,
            otp: otp::extract_otp(&scan),
            body,
            html: new.html,
            links,
            received_at: now,
            expires_at: add_ttl(now, self.cfg.message_ttl),
            read: false,
            born: Instant::now(),
        };
        let inbox = self.inbox_or_create(&to);
        {
            let mut st = inbox.state.lock().unwrap();
            if st.messages.len() >= self.cfg.max_messages_per_inbox {
                st.messages.remove(0);
            }
            st.messages.push(msg.clone());
            st.last_activity = Instant::now();
        }
        inbox.notify.notify_waiters();
        tracing::info!(
            channel = ?msg.channel, provider = %msg.provider, to = %msg.to,
            otp = msg.otp.as_deref().unwrap_or("-"), "message received"
        );
        msg
    }

    fn inbox_or_create(&self, address: &str) -> Arc<Inbox> {
        if let Some(i) = self.inboxes.get(address) {
            return i.value().clone();
        }
        self.inboxes
            .entry(address.to_string())
            .or_insert_with(|| Arc::new(Inbox::new(address.to_string(), None)))
            .value()
            .clone()
    }

    pub fn inbox(&self, address: &str) -> Option<Arc<Inbox>> {
        self.inboxes.get(&phone::normalize_address(address)).map(|i| i.value().clone())
    }

    pub fn delete_inbox(&self, address: &str) -> bool {
        match self.inbox(address) {
            Some(inbox) => {
                inbox.state.lock().unwrap().messages.clear();
                if inbox.run.is_none() {
                    self.inboxes.remove(&inbox.address);
                }
                true
            }
            None => false,
        }
    }

    /// Most recent messages across all inboxes, newest first.
    pub fn recent(&self, limit: usize, channel: Option<Channel>) -> Vec<Message> {
        let mut all: Vec<Message> = self
            .inboxes
            .iter()
            .flat_map(|i| i.value().messages())
            .filter(|m| channel.is_none_or(|c| c == m.channel))
            .collect();
        all.sort_by_key(|m| std::cmp::Reverse(m.received_at));
        all.truncate(limit);
        all
    }

    pub fn clear_messages(&self) -> usize {
        let mut n = 0;
        for i in self.inboxes.iter() {
            let mut st = i.value().state.lock().unwrap();
            n += st.messages.len();
            st.messages.clear();
        }
        self.inboxes.retain(|_, i| i.run.is_some());
        n
    }

    /// Waits until `address` has a matching unread message, or `q.wait` elapses.
    pub async fn wait(&self, address: &str, q: &WaitQuery) -> Option<(Message, Option<String>)> {
        let inbox = self.inbox_or_create(&phone::normalize_address(address));
        let deadline = tokio::time::Instant::now() + q.wait.min(self.cfg.max_wait);
        loop {
            // Register interest before checking, so a message that arrives
            // between the check and the await still wakes us.
            let notified = inbox.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(found) = inbox.take(q) {
                return Some(found);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return None;
            }
        }
    }

    // ---- runs -----------------------------------------------------------

    pub fn create_run(&self, count: usize, label: Option<String>) -> Result<Arc<Run>, StoreError> {
        if count == 0 || count > self.cfg.max_run_size {
            return Err(StoreError::InvalidCount(format!(
                "count must be between 1 and {} (raise it with --max-run-size)",
                self.cfg.max_run_size
            )));
        }
        let capacity = self.cfg.phone_scheme.capacity();
        let in_use: usize = self.runs.iter().map(|r| r.count).sum();
        if (in_use + count) as u64 > capacity {
            return Err(StoreError::PoolExhausted);
        }

        let id = format!("r{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let mut identities = Vec::with_capacity(count);
        for index in 1..=count {
            let link = RunLink { run_id: id.clone(), index };
            let Some(phone) = self.allocate_phone(&link) else {
                self.unlink_identities(&id, &identities);
                return Err(StoreError::PoolExhausted);
            };
            let email = format!("u{index}.{id}@{}", self.cfg.email_domain).to_ascii_lowercase();
            self.link_inbox(email.clone(), link);
            identities.push(Identity { index, phone, email });
        }

        let now = Utc::now();
        let run = Arc::new(Run {
            id: id.clone(),
            label,
            count,
            created_at: now,
            expires_at: add_ttl(now, self.cfg.run_ttl),
            identities,
            born: Instant::now(),
        });
        self.runs.insert(id, run.clone());
        tracing::info!(run = %run.id, count, "run created");
        Ok(run)
    }

    fn allocate_phone(&self, link: &RunLink) -> Option<String> {
        let capacity = self.cfg.phone_scheme.capacity();
        for _ in 0..capacity {
            let n = self.phone_cursor.fetch_add(1, Ordering::Relaxed) % capacity;
            let phone = self.cfg.phone_scheme.nth(n);
            if self.link_inbox(phone.clone(), link.clone()) {
                return Some(phone);
            }
        }
        None
    }

    /// Creates a fresh inbox owned by a run. Fails if a live run owns it already.
    fn link_inbox(&self, address: String, link: RunLink) -> bool {
        match self.inboxes.entry(address.clone()) {
            Entry::Occupied(e) if e.get().run.is_some() => false,
            Entry::Occupied(mut e) => {
                e.insert(Arc::new(Inbox::new(address, Some(link))));
                true
            }
            Entry::Vacant(e) => {
                e.insert(Arc::new(Inbox::new(address, Some(link))));
                true
            }
        }
    }

    fn unlink_identities(&self, run_id: &str, identities: &[Identity]) {
        for ident in identities {
            for addr in [&ident.phone, &ident.email] {
                self.inboxes
                    .remove_if(addr, |_, i| i.run.as_ref().is_some_and(|l| l.run_id == run_id));
            }
        }
    }

    pub fn run(&self, id: &str) -> Result<Arc<Run>, StoreError> {
        if let Some(r) = self.runs.get(id) {
            return Ok(r.value().clone());
        }
        if self.expired_runs.contains_key(id) {
            Err(StoreError::RunExpired)
        } else {
            Err(StoreError::RunNotFound)
        }
    }

    pub fn runs(&self) -> Vec<Arc<Run>> {
        let mut v: Vec<_> = self.runs.iter().map(|r| r.value().clone()).collect();
        v.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        v
    }

    pub fn identity(&self, run_id: &str, index: usize) -> Result<(Arc<Run>, Identity), StoreError> {
        let run = self.run(run_id)?;
        let ident = run
            .identities
            .get(index.wrapping_sub(1))
            .cloned()
            .ok_or(StoreError::IdentityNotFound)?;
        Ok((run, ident))
    }

    pub fn delete_run(&self, id: &str) -> bool {
        match self.runs.remove(id) {
            Some((_, run)) => {
                self.unlink_identities(&run.id, &run.identities);
                true
            }
            None => false,
        }
    }

    pub fn report(&self, run_id: &str) -> Result<RunReport, StoreError> {
        let run = self.run(run_id)?;
        let mut sms = ChannelStats::default();
        let mut email = ChannelStats::default();
        for ident in &run.identities {
            for (addr, stats) in [(&ident.phone, &mut sms), (&ident.email, &mut email)] {
                let msgs = self.inbox(addr).map(|i| i.messages()).unwrap_or_default();
                if msgs.is_empty() {
                    stats.identities_missing += 1;
                    stats.missing_indexes.push(ident.index);
                    continue;
                }
                stats.identities_received += 1;
                stats.total_messages += msgs.len();
                if msgs.len() > 1 {
                    stats.identities_with_multiple += 1;
                }
                if msgs.iter().any(|m| m.otp.is_some()) {
                    stats.identities_with_otp += 1;
                }
            }
        }
        Ok(RunReport {
            run_id: run.id.clone(),
            label: run.label.clone(),
            count: run.count,
            created_at: run.created_at,
            expires_at: run.expires_at,
            sms,
            email,
        })
    }

    // ---- stats & expiry ---------------------------------------------------

    pub fn counts(&self) -> (usize, usize) {
        (self.inboxes.len(), self.runs.len())
    }

    /// Deletes expired messages, runs and verifications. Called periodically.
    pub fn sweep(&self) {
        let now = Instant::now();
        let ttl = self.cfg.message_ttl;

        let expired: Vec<String> = self
            .runs
            .iter()
            .filter(|r| now.duration_since(r.born) >= self.cfg.run_ttl)
            .map(|r| r.id.clone())
            .collect();
        for id in expired {
            self.delete_run(&id);
            self.expired_runs.insert(id.clone(), now);
            tracing::info!(run = %id, "run expired");
        }
        self.expired_runs
            .retain(|_, t| now.duration_since(*t) < Duration::from_secs(24 * 3600));

        let mut removed = 0u64;
        self.inboxes.retain(|_, inbox| {
            let mut st = inbox.state.lock().unwrap();
            let before = st.messages.len();
            st.messages.retain(|m| now.duration_since(m.born) < ttl);
            let gone = (before - st.messages.len()) as u64;
            st.expired += gone;
            removed += gone;
            inbox.run.is_some() || !st.messages.is_empty() || now.duration_since(st.last_activity) < ttl
        });
        if removed > 0 {
            tracing::debug!(removed, "expired messages deleted");
        }

        self.verifications.retain(|_, v| now.duration_since(v.born) < ttl);
    }

    // ---- verify-style APIs --------------------------------------------------

    pub fn start_verification(&self, service: &str, to: &str, channel: &str, code: String) -> Verification {
        let v = Verification {
            sid: new_id("VE"),
            service: service.to_string(),
            to: to.to_string(),
            channel: channel.to_string(),
            code,
            created_at: Utc::now(),
            born: Instant::now(),
        };
        let key = format!("{service}|{}", phone::normalize_address(to));
        self.verifications.insert(key, v.clone());
        v
    }

    /// Looks up a verification by recipient or by sid.
    pub fn find_verification(&self, service: &str, to: Option<&str>, sid: Option<&str>) -> Option<(String, Verification)> {
        if let Some(to) = to {
            let key = format!("{service}|{}", phone::normalize_address(to));
            return self.verifications.get(&key).map(|v| (key, v.value().clone()));
        }
        let sid = sid?;
        self.verifications
            .iter()
            .find(|v| v.service == service && v.sid == sid)
            .map(|v| (v.key().clone(), v.value().clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sms(to: &str, body: &str) -> NewMessage {
        NewMessage { channel: Channel::Sms, provider: "test", to: to.into(), from: None, subject: None, body: body.into(), html: None }
    }

    fn q(wait_ms: u64) -> WaitQuery {
        WaitQuery {
            channel: None,
            pattern: None,
            wait: Duration::from_millis(wait_ms),
            require_code: true,
            mark_read: true,
            include_read: false,
        }
    }

    #[test]
    fn run_identities_are_unique() {
        let store = Store::new(StoreConfig::default());
        let a = store.create_run(500, None).unwrap();
        let b = store.create_run(500, None).unwrap();
        let mut phones: Vec<_> = a.identities.iter().chain(&b.identities).map(|i| i.phone.clone()).collect();
        phones.sort();
        phones.dedup();
        assert_eq!(phones.len(), 1000);
        assert!(a.identities[0].email.ends_with("@rguard.test"));
    }

    #[test]
    fn pool_exhaustion_is_reported() {
        let cfg = StoreConfig {
            phone_scheme: PhoneScheme::Prefix { prefix: "+999".into(), width: 1 },
            ..Default::default()
        };
        let store = Store::new(cfg);
        store.create_run(10, None).unwrap();
        assert!(matches!(store.create_run(1, None), Err(StoreError::PoolExhausted)));
    }

    #[tokio::test]
    async fn wait_returns_newest_code_then_blocks() {
        let store = Store::new(StoreConfig::default());
        store.deliver(sms("+12015550100", "code 1111"));
        store.deliver(sms("+12015550100", "code 2222"));
        let (_, code) = store.wait("+1 201 555 0100", &q(10)).await.unwrap();
        assert_eq!(code.as_deref(), Some("2222"));
        // Both were marked read, nothing new arrives.
        assert!(store.wait("+12015550100", &q(50)).await.is_none());
    }

    #[tokio::test]
    async fn wait_wakes_on_delivery() {
        let store = Arc::new(Store::new(StoreConfig::default()));
        let s2 = store.clone();
        let waiter = tokio::spawn(async move { s2.wait("+12015550111", &q(5_000)).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        store.deliver(sms("12015550111", "Your OTP is 909090"));
        let (_, code) = waiter.await.unwrap().unwrap();
        assert_eq!(code.as_deref(), Some("909090"));
    }

    #[test]
    fn sweep_expires_messages_and_runs() {
        let cfg = StoreConfig { message_ttl: Duration::ZERO, run_ttl: Duration::ZERO, ..Default::default() };
        let store = Store::new(cfg);
        let run = store.create_run(3, None).unwrap();
        store.deliver(sms(&run.identities[0].phone, "code 1234"));
        store.deliver(sms("+15550000000", "code 1234"));
        store.sweep();
        assert_eq!(store.counts(), (0, 0));
        assert!(matches!(store.run(&run.id), Err(StoreError::RunExpired)));
    }

    #[test]
    fn report_counts_missing() {
        let store = Store::new(StoreConfig::default());
        let run = store.create_run(3, None).unwrap();
        store.deliver(sms(&run.identities[0].phone, "code 1234"));
        store.deliver(sms(&run.identities[0].phone, "code 5678"));
        store.deliver(sms(&run.identities[2].phone, "hello"));
        let r = store.report(&run.id).unwrap();
        assert_eq!(r.sms.identities_received, 2);
        assert_eq!(r.sms.missing_indexes, vec![2]);
        assert_eq!(r.sms.identities_with_otp, 1);
        assert_eq!(r.sms.identities_with_multiple, 1);
        assert_eq!(r.email.identities_missing, 3);
    }
}
