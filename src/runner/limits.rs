//! Keeping a bulk run from overwhelming the machine it runs on: a request
//! rate limit, lower process priority, and a guard that holds back new flows
//! while CPU or memory is exhausted.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{sync::watch, time::Instant};

use super::report::MachineStats;

/// At most `per_sec` acquisitions per second across all callers, spaced
/// evenly (no bursts).
pub struct RateLimiter {
    interval: Duration,
    next: Mutex<Instant>,
}

impl RateLimiter {
    pub fn new(per_sec: f64) -> Self {
        RateLimiter { interval: Duration::from_secs_f64(1.0 / per_sec.max(0.001)), next: Mutex::new(Instant::now()) }
    }

    pub async fn acquire(&self) {
        let slot = {
            let mut next = self.next.lock().unwrap();
            let slot = (*next).max(Instant::now());
            *next = slot + self.interval;
            slot
        };
        tokio::time::sleep_until(slot).await;
    }
}

/// Runs this process below normal priority, so the desktop, the editor and
/// the app under test stay responsive while R-Guard generates load.
pub fn lower_priority() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass};
        SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    }
    #[cfg(target_os = "linux")]
    {
        // On Linux, niceness is per thread: apply it to every existing thread
        // (threads created later inherit it).
        if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
            for t in tasks.flatten() {
                if let Some(tid) = t.file_name().to_str().and_then(|s| s.parse::<libc::id_t>().ok()) {
                    unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, 10) };
                }
            }
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

/// When to hold back new flows.
#[derive(Debug, Clone)]
pub struct GuardConfig {
    pub enabled: bool,
    /// Hold back new flows while CPU (3-second average) is at or above this.
    pub max_cpu: f32,
    /// Hold back new flows while free memory is below this (MB). `None`:
    /// the larger of 512 MB and 5% of total memory.
    pub min_free_memory_mb: Option<u64>,
    /// Stop the run if new flows have been held back this long without a break.
    pub max_pause: Duration,
}

impl Default for GuardConfig {
    fn default() -> Self {
        GuardConfig { enabled: true, max_cpu: 90.0, min_free_memory_mb: None, max_pause: Duration::from_secs(60) }
    }
}

/// Samples CPU and memory once a second. While the machine is overloaded,
/// [`ResourceGuard::wait_ok`] blocks new flows (in-flight ones continue);
/// if that lasts longer than `max_pause`, it asks the run to stop.
pub struct ResourceGuard {
    paused: AtomicBool,
    stats: Mutex<MachineStats>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl ResourceGuard {
    pub fn start(cfg: GuardConfig, stop: Arc<watch::Sender<Option<String>>>) -> Arc<Self> {
        let guard = Arc::new(ResourceGuard { paused: AtomicBool::new(false), stats: Mutex::new(MachineStats::default()), task: Mutex::new(None) });
        let g = guard.clone();
        let handle = tokio::spawn(async move { g.sample_loop(cfg, stop).await });
        *guard.task.lock().unwrap() = Some(handle);
        guard
    }

    /// Waits until the machine has room for another flow, or the run stops.
    pub async fn wait_ok(&self, stop: &mut watch::Receiver<Option<String>>) {
        while self.paused.load(Ordering::Relaxed) && stop.borrow().is_none() {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                _ = stop.changed() => {}
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Stops sampling and returns what was observed.
    pub fn finish(&self) -> MachineStats {
        if let Some(t) = self.task.lock().unwrap().take() {
            t.abort();
        }
        self.stats.lock().unwrap().clone()
    }

    async fn sample_loop(self: Arc<Self>, cfg: GuardConfig, stop: Arc<watch::Sender<Option<String>>>) {
        use sysinfo::{MemoryRefreshKind, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};

        // Without system information the guard cannot help; the run goes on unguarded.
        let Ok(mut sys) = System::new_with_specifics(RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram())) else {
            return;
        };
        let me = sysinfo::get_current_pid().ok();
        sys.refresh_cpu_usage();
        let total_mb = sys.total_memory() / 1024 / 1024;
        let floor_mb = cfg.min_free_memory_mb.unwrap_or_else(|| (total_mb / 20).max(512));
        {
            let mut s = self.stats.lock().unwrap();
            s.total_memory_mb = total_mb;
            s.free_memory_min_mb = u64::MAX;
        }

        let mut recent: Vec<f32> = Vec::new();
        let (mut samples, mut busy, mut cpu_sum) = (0u32, 0u32, 0f64);
        let mut paused_since: Option<Instant> = None;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.tick().await;
        loop {
            tick.tick().await;
            sys.refresh_cpu_usage();
            sys.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
            let cpu = sys.global_cpu_usage();
            let free_mb = sys.available_memory() / 1024 / 1024;
            let mine_mb = me
                .map(|pid| {
                    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, ProcessRefreshKind::nothing().with_memory());
                    sys.process(pid).map_or(0, |p| p.memory() / 1024 / 1024)
                })
                .unwrap_or(0);

            recent.push(cpu);
            if recent.len() > 3 {
                recent.remove(0);
            }
            let avg3 = recent.iter().sum::<f32>() / recent.len() as f32;
            samples += 1;
            cpu_sum += f64::from(cpu);
            if cpu >= 85.0 {
                busy += 1;
            }

            // Hysteresis: pause above the limit, resume 10 points below it.
            let was_paused = self.paused.load(Ordering::Relaxed);
            let overloaded = cfg.enabled && (avg3 >= cfg.max_cpu || free_mb < floor_mb);
            let recovered = avg3 < cfg.max_cpu - 10.0 && free_mb as f64 > floor_mb as f64 * 1.2;
            let now_paused = if was_paused { !recovered } else { overloaded };
            self.paused.store(now_paused, Ordering::Relaxed);

            {
                let mut s = self.stats.lock().unwrap();
                s.cpu_peak_pct = s.cpu_peak_pct.max(cpu);
                s.cpu_avg_pct = (cpu_sum / f64::from(samples)) as f32;
                s.cpu_busy_share = busy as f32 / samples as f32;
                s.free_memory_min_mb = s.free_memory_min_mb.min(free_mb);
                s.samples = samples;
                s.rguard_memory_peak_mb = s.rguard_memory_peak_mb.max(mine_mb);
                if now_paused && !was_paused {
                    s.pauses += 1;
                }
                if now_paused {
                    s.paused_ms += 1000;
                }
            }

            match (now_paused, paused_since) {
                (true, None) => paused_since = Some(Instant::now()),
                (false, Some(_)) => paused_since = None,
                (true, Some(since)) if since.elapsed() >= cfg.max_pause => {
                    let why = if free_mb < floor_mb {
                        format!("this machine stayed out of memory ({free_mb} MB free, below {floor_mb} MB) for {:?}", cfg.max_pause)
                    } else {
                        format!("this machine's CPU stayed above {:.0}% for {:?} even with no new flows starting", cfg.max_cpu, cfg.max_pause)
                    };
                    stop.send_if_modified(|r| {
                        if r.is_none() {
                            *r = Some(why);
                            true
                        } else {
                            false
                        }
                    });
                    return;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rate_limiter_spaces_requests() {
        let l = Arc::new(RateLimiter::new(100.0));
        let t0 = Instant::now();
        let mut tasks = Vec::new();
        for _ in 0..20 {
            let l = l.clone();
            tasks.push(tokio::spawn(async move {
                l.acquire().await;
                Instant::now()
            }));
        }
        let mut times = Vec::new();
        for t in tasks {
            times.push(t.await.unwrap() - t0);
        }
        times.sort();
        // 20 requests at 100/s: the last one goes out ~190 ms after the first.
        assert!(times[0] < Duration::from_millis(50), "{:?}", times[0]);
        assert!(times[19] >= Duration::from_millis(185) && times[19] < Duration::from_secs(1), "{:?}", times[19]);
    }
}
