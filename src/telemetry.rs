use crate::{at::At, parser, persistence::Store};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    net::IpAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const NONE: u16 = u16::MAX;
/// Window shown by the monitor charts and summaries.
const WINDOW_MS: u64 = 300000;

/// Background measurement plan. Each probe can be switched off or slowed down to save
/// cellular data, AT-port time and CPU when nobody is watching the charts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Schedule {
    /// ICMP latency probe towards the monitor target.
    pub ping_enabled: bool,
    /// Seconds between latency probes.
    pub ping_interval: u32,
    /// Signal, temperature and traffic sampling through the dashboard AT query.
    pub sample_enabled: bool,
    /// Seconds between background signal and traffic samples.
    pub sample_interval: u32,
}
impl Default for Schedule {
    fn default() -> Self {
        Self {
            ping_enabled: true,
            ping_interval: 1,
            sample_enabled: true,
            sample_interval: 5,
        }
    }
}
impl Schedule {
    pub const PING_RANGE: std::ops::RangeInclusive<u32> = 1..=300;
    pub const SAMPLE_RANGE: std::ops::RangeInclusive<u32> = 2..=300;
    pub fn validate(&self) -> Result<()> {
        if !Self::PING_RANGE.contains(&self.ping_interval) {
            bail!("ping interval must be 1-300 seconds")
        }
        if !Self::SAMPLE_RANGE.contains(&self.sample_interval) {
            bail!("sampling interval must be 2-300 seconds")
        }
        Ok(())
    }
    fn ping_ms(&self) -> u64 {
        u64::from(self.ping_interval) * 1000
    }
    fn sample_ms(&self) -> u64 {
        u64::from(self.sample_interval) * 1000
    }
}
#[derive(Clone, Copy)]
struct Ping {
    time: u64,
    rtt: u16,
    jitter: u16,
    status: u8,
}
/// Jitter between consecutive probes; `max_gap` drops pairs separated by a missed probe.
fn adjacent_jitter(previous: Option<&Ping>, sample: &Ping, max_gap: u64) -> u16 {
    match previous {
        Some(prev)
            if prev.rtt != NONE
                && sample.rtt != NONE
                && sample.time > prev.time
                && sample.time - prev.time <= max_gap =>
        {
            sample.rtt.abs_diff(prev.rtt)
        }
        _ => NONE,
    }
}
#[derive(Clone, Copy)]
struct Signal {
    time: u64,
    values: [i16; 5],
}
#[derive(Clone, Copy, Default)]
struct Traffic {
    time: u64,
    received: u64,
    sent: u64,
    elapsed_ms: u32,
}
impl Traffic {
    fn rates(&self) -> (Option<f64>, Option<f64>) {
        if self.elapsed_ms == 0 {
            return (None, None);
        }
        let seconds = self.elapsed_ms as f64 / 1000.0;
        (
            Some(self.received as f64 / seconds),
            Some(self.sent as f64 / seconds),
        )
    }
}
#[derive(Default)]
struct TrafficSampler {
    last: Option<Instant>,
    previous: Option<(Instant, u64, u64)>,
}
impl TrafficSampler {
    fn sample(
        &mut self,
        stamp: Option<Instant>,
        time: u64,
        counters: Option<(u64, u64)>,
        max_gap_ms: u128,
    ) -> Option<Traffic> {
        let stamp = stamp?;
        if self.last.is_some_and(|last| stamp <= last) {
            return None;
        }
        self.last = Some(stamp);
        let mut point = Traffic {
            time,
            ..Traffic::default()
        };
        let previous = self.previous.take();
        if let Some((rx, tx)) = counters {
            if let Some((old, old_rx, old_tx)) = previous {
                let elapsed = stamp.duration_since(old).as_millis();
                // Gaps longer than the schedule allows (missed samples) and counter resets are skipped.
                if (1..=max_gap_ms).contains(&elapsed) && rx >= old_rx && tx >= old_tx {
                    point.received = rx - old_rx;
                    point.sent = tx - old_tx;
                    point.elapsed_ms = elapsed as u32;
                }
            }
            self.previous = Some((stamp, rx, tx));
        }
        Some(point)
    }
}
struct Ring<T: Copy, const N: usize> {
    values: [T; N],
    next: usize,
    count: usize,
}
impl<T: Copy, const N: usize> Ring<T, N> {
    fn new(empty: T) -> Self {
        Self {
            values: [empty; N],
            next: 0,
            count: 0,
        }
    }
    fn add(&mut self, value: T) {
        self.values[self.next] = value;
        self.next = (self.next + 1) % N;
        self.count = (self.count + 1).min(N)
    }
    fn iter(&self) -> impl Iterator<Item = &T> {
        (0..self.count).map(|i| &self.values[(self.next + N - self.count + i) % N])
    }
    fn last(&self) -> Option<&T> {
        if self.count == 0 {
            None
        } else {
            Some(&self.values[(self.next + N - 1) % N])
        }
    }
}
// Sized for the five-minute window at the fastest allowed intervals (1 s ping, 2 s samples).
struct History {
    target: String,
    generation: u64,
    ping: Ring<Ping, 300>,
    signal: Ring<Signal, 150>,
    traffic: Ring<Traffic, 150>,
    traffic_sampler: TrafficSampler,
    sampled: Option<Instant>,
    parsed: Option<Value>,
    ip: String,
    /// First failed probe of the outage in progress. Monotonic, so a clock set after boot
    /// neither starts the watchdog early nor stretches an outage.
    fail_since: Option<Instant>,
    last_probe: Option<Instant>,
}
pub struct Monitor {
    pub events: Arc<crate::events::Events>,
    probe_now: tokio::sync::Notify,
    pub(crate) probe_completed: tokio::sync::Notify,
    stream: String,
    history: Mutex<History>,
    schedule: tokio::sync::watch::Sender<Schedule>,
    mock: bool,
    path: PathBuf,
    store: Arc<Store>,
    change: tokio::sync::Mutex<()>,
}
#[derive(serde::Deserialize)]
pub struct Cursor {
    stream: String,
    generation: u64,
    ping: u64,
    signal: u64,
    traffic: u64,
}
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn metric(v: u16) -> Option<f64> {
    (v != NONE).then_some(v as f64 / 10.0)
}
fn round(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}
pub fn normalize(raw: &str) -> Result<String> {
    let target = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = target.parse::<IpAddr>() {
        if ip.is_unspecified() || ip.is_multicast() || target == "255.255.255.255" {
            bail!("target must be a unicast address")
        }
        return Ok(ip.to_string());
    }
    if target.is_empty() || target.len() > 253 {
        bail!("invalid hostname")
    }
    for label in target.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            bail!("enter a hostname or IP address without a URL, port or path")
        }
    }
    Ok(target)
}
impl Monitor {
    pub fn new(
        path: PathBuf,
        mock: bool,
        store: Arc<Store>,
        events: Arc<crate::events::Events>,
    ) -> Arc<Self> {
        let saved = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .unwrap_or(Value::Null);
        let target = normalize(saved["target"].as_str().unwrap_or(""))
            .unwrap_or_else(|_| "www.baidu.com".into());
        let mut fields = saved.as_object().cloned().unwrap_or_default();
        fields.remove("target");
        // Older files only carry the target; invalid schedules fall back to the defaults.
        let schedule = serde_json::from_value::<Schedule>(Value::Object(fields))
            .ok()
            .filter(|s| s.validate().is_ok())
            .unwrap_or_default();
        Arc::new(Self {
            events,
            probe_now: Default::default(),
            probe_completed: Default::default(),
            stream: format!("{:016x}", rand::random::<u64>()),
            history: Mutex::new(History {
                target,
                generation: 0,
                ping: Ring::new(Ping {
                    time: 0,
                    rtt: NONE,
                    jitter: NONE,
                    status: 3,
                }),
                signal: Ring::new(Signal {
                    time: 0,
                    values: [i16::MIN; 5],
                }),
                ip: String::new(),
                traffic: Ring::new(Traffic::default()),
                traffic_sampler: TrafficSampler::default(),
                sampled: None,
                parsed: None,
                fail_since: None,
                last_probe: None,
            }),
            schedule: tokio::sync::watch::Sender::new(schedule),
            mock,
            path,
            store,
            change: tokio::sync::Mutex::new(()),
        })
    }
    pub fn schedule(&self) -> Schedule {
        *self.schedule.borrow()
    }
    /// Records one dashboard answer. Each modem answer is counted once, whether it came from
    /// the background sampler or from a page refresh.
    pub fn observe(&self, raw: &str, stamp: Option<Instant>) -> Value {
        let Some(stamp) = stamp else {
            return parser::dashboard(raw);
        };
        {
            let h = self.history.lock().unwrap();
            if h.sampled == Some(stamp)
                && let Some(data) = &h.parsed
            {
                return data.clone();
            }
        }
        let data = parser::dashboard(raw);
        let mut counters = None;
        if !raw.contains("ERROR") && parser::text(&data, "nr_rx_human") != "-" {
            counters = data["nr_rx_bytes"]
                .as_u64()
                .zip(data["nr_tx_bytes"].as_u64());
        }
        let mut values = [i16::MIN; 5];
        for (i, (key, min, max)) in [
            ("rsrpLTE", -160.0, -20.0),
            ("rsrpNR", -160.0, -20.0),
            ("sinrLTE", -30.0, 60.0),
            ("sinrNR", -30.0, 60.0),
            ("temperature", -40.0, 150.0),
        ]
        .iter()
        .enumerate()
        {
            if let Ok(v) = parser::text(&data, key).parse::<f64>()
                && v.is_finite()
                && v >= *min
                && v <= *max
            {
                values[i] = (v * 10.0).round() as i16
            }
        }
        let time = now();
        let max_gap = u128::from((self.schedule().sample_ms() * 3).max(15000));
        {
            let mut history = self.history.lock().unwrap();
            if history.sampled.is_some_and(|last| stamp <= last) {
                return data;
            }
            history.parsed = Some(data.clone());
            history.sampled = Some(stamp);
            history.signal.add(Signal { time, values });
            if let Some(point) =
                history
                    .traffic_sampler
                    .sample(Some(stamp), time, counters, max_gap)
            {
                history.traffic.add(point);
            }
        }
        // A failed query says nothing about the radio; it must not read as a lost signal.
        if !raw.contains("ERROR")
            || (parser::text(&data, "network_mode") == "未插卡"
                && raw
                    .lines()
                    .any(|l| l.trim().starts_with("+QSIMSTAT:") || l.trim() == "+CME ERROR: 10"))
            || raw
                .lines()
                .any(|l| l.trim().starts_with("+QENG: \"servingcell\",\"SEARCH\""))
        {
            self.events.observe_dashboard(&data);
        }
        data
    }
    pub fn start(self: &Arc<Self>, at: At) {
        let this = self.clone();
        let mut schedule = self.schedule.subscribe();
        tokio::spawn(async move {
            loop {
                let current = *schedule.borrow_and_update();
                let wait = if current.sample_enabled {
                    Duration::from_secs(current.sample_interval.into())
                } else {
                    Duration::MAX
                };
                tokio::select! {
                    _ = tokio::time::sleep(wait.min(Duration::from_secs(86400))) => {}
                    changed = schedule.changed() => {
                        if changed.is_err() { return }
                        continue;
                    }
                }
                if !current.sample_enabled {
                    continue;
                }
                match at.fetch_stamped(crate::at::DASHBOARD, true).await {
                    Ok((raw, stamp)) => {
                        this.observe(&raw, stamp);
                    }
                    Err(_) => this.history.lock().unwrap().signal.add(Signal {
                        time: now(),
                        values: [i16::MIN; 5],
                    }),
                }
            }
        });
        let this = self.clone();
        let mut schedule = self.schedule.subscribe();
        tokio::spawn(async move {
            let mut resolver = crate::resolver::PingResolver::default();
            let mut client4 = None;
            let mut client6 = None;
            let mut seq = 0u16;
            let mut last_echo = None;
            loop {
                let current = *schedule.borrow_and_update();
                if !current.ping_enabled {
                    last_echo = None;
                    // Dropping the last client also stops its receiver and closes its socket.
                    client4 = None;
                    client6 = None;
                    if schedule.changed().await.is_err() {
                        return;
                    }
                    continue;
                }
                let started = tokio::time::Instant::now();
                let interval = Duration::from_secs(current.ping_interval.into());
                // A reply may use most of a long interval, but at most two seconds.
                let budget = (interval - Duration::from_millis(100))
                    .clamp(Duration::from_millis(900), Duration::from_secs(2));
                let time = now();
                let (target, generation) = {
                    let h = this.history.lock().unwrap();
                    (h.target.clone(), h.generation)
                };
                let mut sample = Ping {
                    time,
                    rtt: NONE,
                    jitter: NONE,
                    status: 3,
                };
                let mut ip = String::new();
                // Mock mode: a target under .invalid simulates an outage for the watchdog tests;
                // "down<N>.invalid" recovers N seconds after its first probe.
                let mock_down = this.mock && target.ends_with(".invalid") && {
                    static FIRST: Mutex<Option<(String, u64)>> = Mutex::new(None);
                    let mut first = FIRST.lock().unwrap();
                    let since = match &*first {
                        Some((seen, since)) if *seen == target => *since,
                        _ => {
                            *first = Some((target.clone(), time));
                            time
                        }
                    };
                    target
                        .strip_prefix("down")
                        .and_then(|rest| rest.strip_suffix(".invalid"))
                        .and_then(|n| n.parse::<u64>().ok())
                        .is_none_or(|n| time.saturating_sub(since) < n * 1000)
                };
                if mock_down {
                    sample.status = 1;
                } else if this.mock {
                    sample.rtt = ((24.0
                        + 9.0 * (time as f64 / 8000.0).sin()
                        + 4.0 * (time as f64 / 2000.0).sin())
                        * 10.0)
                        .round() as u16;
                    sample.status = 0;
                    ip = "192.0.2.1".into();
                } else {
                    let deadline = started + budget;
                    // DNS and the uplink often fail together. Only reuse a recent address that
                    // actually answered this target. A slow lookup must leave time for a real echo.
                    let fallback = recent_echo(last_echo, generation, Instant::now());
                    let lookup_until = if fallback.is_some() {
                        started + Duration::from_millis(100)
                    } else {
                        deadline
                    };
                    let resolved = tokio::select! {
                        address = resolver.resolve(&target, lookup_until) => address,
                        changed = schedule.changed() => {
                            if changed.is_err() { return; }
                            continue;
                        }
                    };
                    if resolved.is_some() && resolved != fallback {
                        last_echo = None;
                    }
                    if let Some(address) = resolved
                        .or(fallback)
                        .filter(|_| tokio::time::Instant::now() < deadline)
                    {
                        ip = address.to_string();
                        let slot = if address.is_ipv4() {
                            &mut client4
                        } else {
                            &mut client6
                        };
                        if slot.is_none() {
                            *slot = surge_ping::Client::new(
                                &surge_ping::Config::builder()
                                    .kind(if address.is_ipv4() {
                                        surge_ping::ICMP::V4
                                    } else {
                                        surge_ping::ICMP::V6
                                    })
                                    .build(),
                            )
                            .ok()
                        }
                        if let Some(client) = slot {
                            let mut pinger = client
                                .pinger(
                                    address,
                                    surge_ping::PingIdentifier(std::process::id() as u16),
                                )
                                .await;
                            pinger.timeout(
                                deadline.saturating_duration_since(tokio::time::Instant::now()),
                            );
                            sample.status = 1;
                            let result = tokio::select! {
                                result = tokio::time::timeout_at(
                                    deadline,
                                    pinger.ping(surge_ping::PingSequence(seq), &[0u8; 32]),
                                ) => result,
                                changed = schedule.changed() => {
                                    if changed.is_err() { return; }
                                    continue;
                                }
                            };
                            // A Pinger also owns the socket, so drop it before replacing the client.
                            drop(pinger);
                            match result {
                                Ok(Ok((_, rtt))) => {
                                    if resolved.is_some() {
                                        last_echo = Some((generation, address, Instant::now()));
                                    }
                                    sample.status = 0;
                                    sample.rtt =
                                        (rtt.as_secs_f64() * 10000.0).round().min(65534.0) as u16
                                }
                                Ok(Err(surge_ping::SurgeError::Timeout { .. })) | Err(_) => {}
                                Ok(Err(ref e)) => {
                                    sample.status = 2;
                                    // Keep the ICMP client across transient route/link outages so we
                                    // do not recreate raw sockets and receiver tasks every second.
                                    if !Self::keep_ping_client_on_error(e) {
                                        *slot = None;
                                    }
                                }
                            }
                        } else {
                            sample.status = 2
                        }
                    }
                }
                seq = seq.wrapping_add(1);
                let recorded = {
                    let mut h = this.history.lock().unwrap();
                    if generation == h.generation {
                        sample.jitter =
                            adjacent_jitter(h.ping.last(), &sample, current.ping_ms() * 3 / 2);
                        h.last_probe = Some(started.into_std());
                        h.ip = ip;
                        h.ping.add(sample);
                        if sample.status == 0 {
                            h.fail_since = None;
                        } else if h.fail_since.is_none() {
                            h.fail_since = Some(started.into_std());
                        }
                    }
                    generation == h.generation
                };
                if recorded {
                    this.probe_completed.notify_one();
                    this.events
                        .observe_probe(sample.status == 0, time, started.into_std());
                }
                // A slow schedule still needs one confirmation at the event threshold.
                // No extra wakeups during an established outage.
                let confirm = Duration::from_millis(crate::events::OUTAGE_REPORT_MS);
                let wait = if this.history.lock().unwrap().fail_since == Some(started.into_std()) {
                    interval.min(confirm)
                } else {
                    interval
                };
                tokio::select! {
                    _ = tokio::time::sleep_until(started + wait) => {}
                    _ = this.probe_now.notified() => {}
                    changed = schedule.changed() => if changed.is_err() { return },
                }
            }
        });
    }
    fn keep_ping_client_on_error(err: &surge_ping::SurgeError) -> bool {
        match err {
            // Receiver exited and dropped the outstanding reply. Recreate on the next tick.
            surge_ping::SurgeError::NetworkError => false,
            surge_ping::SurgeError::IOError(io_err) => {
                if matches!(
                    io_err.kind(),
                    std::io::ErrorKind::NetworkUnreachable
                        | std::io::ErrorKind::HostUnreachable
                        | std::io::ErrorKind::AddrNotAvailable
                ) {
                    return true;
                }
                #[cfg(unix)]
                if let Some(code) = io_err.raw_os_error()
                    && matches!(
                        code,
                        libc::ENETUNREACH
                            | libc::EHOSTUNREACH
                            | libc::ENETDOWN
                            | libc::EADDRNOTAVAIL
                    )
                {
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// Latest latency probe result, or `None` while the probe is switched off.
    pub fn connected(&self) -> Option<bool> {
        let schedule = self.schedule();
        if !schedule.ping_enabled {
            return None;
        }
        let h = self.history.lock().unwrap();
        Some(
            h.last_probe.is_some_and(|t| {
                t.elapsed().as_millis() < u128::from((schedule.ping_ms() * 5 / 2).max(5000))
            }) && h.ping.last().is_some_and(|p| p.status == 0),
        )
    }
    /// No sample, successful probe, and failing probe must remain distinguishable.
    /// The first failure's monotonic timestamp also identifies this particular outage.
    pub fn failure(&self) -> Option<(Instant, Instant, bool)> {
        if !self.schedule().ping_enabled {
            return None;
        }
        let h = self.history.lock().unwrap();
        Some((h.fail_since?, h.last_probe?, h.ping.last()?.status == 1))
    }
    pub fn probe_generation(&self) -> u64 {
        self.history.lock().unwrap().generation
    }
    pub fn request_probe(&self) {
        self.probe_now.notify_one();
    }
    pub fn traffic_rates(&self) -> Value {
        let history = self.history.lock().unwrap();
        let last = history.traffic.last().filter(|p| {
            now().saturating_sub(p.time) <= (self.schedule().sample_ms() * 3).max(15000)
        });
        let (download, upload) = last.map(Traffic::rates).unwrap_or((None, None));
        let format = |rate: Option<f64>| {
            rate.map(|n| format!("{}/s", parser::human_bytes(n)))
                .unwrap_or_else(|| "-".into())
        };
        json!({"traffic_rates":true,"trafficSampleTime":last.map(|p|p.time),"nr_dl_speed":format(download),"nr_ul_speed":format(upload)})
    }
    pub async fn set_target(&self, raw: &str) -> Result<()> {
        let target = normalize(raw)?;
        let _guard = self.change.lock().await;
        if self.history.lock().unwrap().target == target {
            return Ok(());
        }
        let result = self.persist(&target, self.schedule()).await?;
        if result.is_ok() || result.as_ref().is_err_and(|e| e.committed) {
            let mut h = self.history.lock().unwrap();
            h.target = target;
            h.generation += 1;
            h.ping.next = 0;
            h.ping.count = 0;
            h.ip.clear();
            h.fail_since = None;
            h.last_probe = None;
            drop(h);
            self.events.reset_probe();
            self.schedule.send_modify(|_| {});
        }
        result?;
        Ok(())
    }
    async fn persist(
        &self,
        target: &str,
        schedule: Schedule,
    ) -> Result<std::result::Result<(), crate::persistence::SavedError>> {
        let mut value = serde_json::to_value(schedule)?;
        value["target"] = json!(target);
        let data = format!("{value}\n");
        let store = self.store.clone();
        let path = self.path.clone();
        Ok(tokio::task::spawn_blocking(move || store.write(&path, data.as_bytes(), 0o600)).await?)
    }
    pub async fn set_schedule(&self, schedule: Schedule) -> Result<()> {
        schedule.validate()?;
        let _guard = self.change.lock().await;
        if self.schedule() == schedule {
            return Ok(());
        }
        let target = self.history.lock().unwrap().target.clone();
        let result = self.persist(&target, schedule).await?;
        if result.is_ok() || result.as_ref().is_err_and(|e| e.committed) {
            if self.schedule().ping_enabled != schedule.ping_enabled {
                let mut h = self.history.lock().unwrap();
                h.fail_since = None;
                h.last_probe = None;
                h.generation += 1;
                self.events.reset_probe();
            }
            self.schedule.send_replace(schedule);
        }
        result?;
        Ok(())
    }
    pub fn snapshot(&self) -> Value {
        self.snapshot_since(None)
    }
    pub fn snapshot_since(&self, cursor: Option<&Cursor>) -> Value {
        let time = now();
        let cutoff = time.saturating_sub(WINDOW_MS);
        let h = self.history.lock().unwrap();
        let ends = (
            h.ping.last().map_or(0, |p| p.time),
            h.signal.last().map_or(0, |p| p.time),
            h.traffic.last().map_or(0, |p| p.time),
        );
        let cursor = cursor.filter(|c| {
            c.stream == self.stream
                && c.generation == h.generation
                && c.ping <= ends.0
                && c.signal <= ends.1
                && c.traffic <= ends.2
        });
        let after = cursor.map_or((0, 0, 0), |c| (c.ping, c.signal, c.traffic));
        let mut ping = Vec::new();
        let mut first = true;
        let (mut sent, mut received, mut errors, mut sum, mut jitter, mut count) =
            (0, 0, 0, 0.0, 0.0, 0);
        let (mut min, mut max) = (f64::INFINITY, 0.0f64);
        for p in h.ping.iter().filter(|p| p.time > cutoff) {
            let sent_packet = p.status <= 1;
            if sent_packet {
                sent += 1
            } else {
                errors += 1
            }
            if let Some(rtt) = metric(p.rtt) {
                received += 1;
                sum += rtt;
                min = min.min(rtt);
                max = max.max(rtt)
            }
            // The first visible point has no adjacent packet inside this window.
            let point_jitter = if first { None } else { metric(p.jitter) };
            first = false;
            if let Some(v) = point_jitter {
                jitter += v;
                count += 1
            }
            let status = match p.status {
                0 => "ok",
                1 => "timeout",
                2 => "unavailable",
                _ => "dns_error",
            };
            if p.time > after.0 {
                let value = json!({"time":p.time,"rtt":metric(p.rtt),"jitter":point_jitter,"sent":sent_packet,"status":status});
                ping.push(value);
            }
        }
        if !h.ip.is_empty()
            && let Some(last) = ping.last_mut()
        {
            last["ip"] = json!(h.ip);
        }
        let signal:Vec<_>=h.signal.iter().filter(|p|p.time>cutoff && p.time>after.1).map(|p|{
            let mut value=json!({"time":p.time,"status":if p.values.iter().any(|v|*v!=i16::MIN){"ok"}else{"unavailable"}});
            for(i,key)in ["rsrpLTE","rsrpNR","sinrLTE","sinrNR","temperature"].iter().enumerate(){value[key]=json!((p.values[i]!=i16::MIN).then_some(p.values[i]as f64/10.0))}value
        }).collect();
        let traffic: Vec<_> = h
            .traffic
            .iter()
            .filter(|p| p.time > cutoff && p.time > after.2)
            .map(|p| {
                let (download, upload) = p.rates();
                json!({"time":p.time,"download":download,"upload":upload})
            })
            .collect();
        let (mut received_bytes, mut sent_bytes) = (0u64, 0u64);
        for p in h
            .traffic
            .iter()
            .filter(|p| p.elapsed_ms > 0 && p.time.saturating_sub(p.elapsed_ms as u64) > cutoff)
        {
            received_bytes = received_bytes.saturating_add(p.received);
            sent_bytes = sent_bytes.saturating_add(p.sent);
        }
        let total = received_bytes as f64 + sent_bytes as f64;
        let download_share = (total > 0.0).then(|| round(100.0 * received_bytes as f64 / total));
        let traffic_summary = json!({"downloadBytes":received_bytes,"uploadBytes":sent_bytes,"downloadShare":download_share,"uploadShare":download_share.map(|p|round(100.0-p))});
        json!({"delta":cursor.is_some(),"schedule":self.schedule(),"cursor":{"stream":self.stream,"generation":h.generation,"ping":ends.0,"signal":ends.1,"traffic":ends.2},"target":h.target,"generation":h.generation,"serverTime":time,"mock":self.mock,"ping":ping,"signal":signal,"traffic":traffic,"trafficSummary":traffic_summary,"summary":{
            "sent":sent,"received":received,"errors":errors,"loss":(sent>0).then(||round(100.0*(sent-received)as f64/sent as f64)),
            "average":(received>0).then(||round(sum/received as f64)),"minimum":(received>0).then_some(min),"maximum":(received>0).then_some(max),"jitter":(count>0).then(||round(jitter/count as f64))
        }})
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delta_cursor_preserves_late_samples_and_full_window_statistics() {
        let dir = tempfile::tempdir().unwrap();
        let monitor = Monitor::new(
            dir.path().join("monitor.json"),
            true,
            Arc::new(Store::new(true)),
            Default::default(),
        );
        let base = now() - 300000;
        {
            let mut h = monitor.history.lock().unwrap();
            for n in 1..=299 {
                h.ping.add(Ping {
                    time: base + n * 1000,
                    rtt: 100 + n as u16,
                    jitter: 1,
                    status: 0,
                });
            }
            h.signal.add(Signal {
                time: base,
                values: [1; 5],
            });
        }
        let full = monitor.snapshot();
        let cursor: Cursor = serde_json::from_value(full["cursor"].clone()).unwrap();
        let empty = monitor.snapshot_since(Some(&cursor));
        assert!(empty["ping"].as_array().unwrap().is_empty());
        assert_eq!(empty["summary"], full["summary"]);
        {
            let mut h = monitor.history.lock().unwrap();
            // Delayed signal completion predates the prior response's serverTime.
            h.signal.add(Signal {
                time: base + 5000,
                values: [2; 5],
            });
            h.ping.add(Ping {
                time: base + 300000,
                rtt: 115,
                jitter: 5,
                status: 0,
            });
        }
        let delta = monitor.snapshot_since(Some(&cursor));
        assert_eq!(delta["ping"].as_array().unwrap().len(), 1);
        assert_eq!(delta["signal"].as_array().unwrap().len(), 1);
        assert_eq!(delta["summary"], monitor.snapshot()["summary"]);
        assert_eq!(delta["delta"], true);
        let full_bytes = monitor.snapshot().to_string().len();
        let delta_bytes = delta.to_string().len();
        assert!(delta_bytes * 10 < full_bytes);
        println!("telemetry fixture: full={full_bytes} bytes, delta={delta_bytes} bytes");
        let foreign = Cursor {
            stream: "other-process".into(),
            ..cursor
        };
        assert_eq!(monitor.snapshot_since(Some(&foreign))["delta"], false);
        let cursor: Cursor = serde_json::from_value(delta["cursor"].clone()).unwrap();
        monitor.history.lock().unwrap().generation += 1;
        assert_eq!(monitor.snapshot_since(Some(&cursor))["delta"], false);
    }
    #[test]
    fn traffic_ignores_duplicate_samples_and_preserves_real_zero() {
        let start = Instant::now();
        let mut sampler = TrafficSampler::default();
        let sample = |seconds| Some(start + Duration::from_secs(seconds));
        assert_eq!(
            sampler
                .sample(sample(0), 0, Some((100, 200)), 15000)
                .unwrap()
                .rates(),
            (None, None)
        );
        assert_eq!(
            sampler
                .sample(sample(5), 5000, Some((600, 450)), 15000)
                .unwrap()
                .rates(),
            (Some(100.0), Some(50.0))
        );
        assert!(
            sampler
                .sample(sample(5), 7000, Some((600, 450)), 15000)
                .is_none()
        );
        assert!(
            sampler
                .sample(sample(3), 8000, Some((400, 300)), 15000)
                .is_none()
        );
        assert_eq!(
            sampler
                .sample(sample(10), 10000, Some((600, 450)), 15000)
                .unwrap()
                .rates(),
            (Some(0.0), Some(0.0))
        );
        assert_eq!(
            sampler
                .sample(sample(15), 15000, Some((5, 10)), 15000)
                .unwrap()
                .rates(),
            (None, None)
        );
        assert_eq!(
            sampler
                .sample(sample(20), 20000, None, 15000)
                .unwrap()
                .rates(),
            (None, None)
        );
        assert_eq!(
            sampler
                .sample(sample(25), 25000, Some((500, 600)), 15000)
                .unwrap()
                .rates(),
            (None, None)
        );
        assert_eq!(
            sampler
                .sample(sample(50), 50000, Some((9000, 9000)), 15000)
                .unwrap()
                .rates(),
            (None, None)
        );
    }
    #[test]
    fn traffic_direction_survives_parser_sampling_and_summary() {
        let dir = tempfile::tempdir().unwrap();
        let monitor = Monitor::new(
            dir.path().join("monitor.json"),
            true,
            Arc::new(Store::new(true)),
            Default::default(),
        );
        let start = Instant::now();
        let time = now();
        let mut history = monitor.history.lock().unwrap();
        for (seconds, raw) in [(0, "+QGDNRCNT: 100,200"), (5, "+QGDNRCNT: 200,1200")] {
            let data = parser::dashboard(raw);
            let counters = Some((
                data["nr_rx_bytes"].as_u64().unwrap(),
                data["nr_tx_bytes"].as_u64().unwrap(),
            ));
            let point = history
                .traffic_sampler
                .sample(
                    Some(start + Duration::from_secs(seconds)),
                    time - (5 - seconds) * 1000,
                    counters,
                    15000,
                )
                .unwrap();
            history.traffic.add(point);
        }
        drop(history);
        let snapshot = monitor.snapshot();
        assert_eq!(snapshot["traffic"][1]["download"], 200.0);
        assert_eq!(snapshot["traffic"][1]["upload"], 20.0);
        assert_eq!(snapshot["trafficSummary"]["downloadBytes"], 1000);
        assert_eq!(snapshot["trafficSummary"]["uploadBytes"], 100);
        assert_eq!(snapshot["trafficSummary"]["downloadShare"], 90.9);
        assert_eq!(snapshot["trafficSummary"]["uploadShare"], 9.1);
        assert_eq!(monitor.traffic_rates()["nr_dl_speed"], "200 B/s");
        assert_eq!(monitor.traffic_rates()["nr_ul_speed"], "20 B/s");
    }
    #[test]
    fn traffic_window_is_bounded_and_share_uses_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let monitor = Monitor::new(
            dir.path().join("monitor.json"),
            true,
            Arc::new(Store::new(true)),
            Default::default(),
        );
        let time = now();
        assert!(monitor.snapshot()["trafficSummary"]["downloadShare"].is_null());
        let mut h = monitor.history.lock().unwrap();
        for i in 0..75 {
            h.traffic.add(Traffic {
                time: time - (74 - i) * 5000,
                received: 3000,
                sent: 1000,
                elapsed_ms: 5000,
            });
        }
        drop(h);
        let snapshot = monitor.snapshot();
        assert_eq!(snapshot["traffic"].as_array().unwrap().len(), 60);
        assert_eq!(snapshot["trafficSummary"]["downloadShare"], 75.0);
        assert_eq!(snapshot["trafficSummary"]["uploadShare"], 25.0);
        assert_eq!(snapshot["traffic"][59]["download"], 600.0);
        assert_eq!(monitor.traffic_rates()["nr_dl_speed"], "600 B/s");
    }
    #[test]
    fn jitter_uses_adjacent_packets_inside_five_minute_window() {
        let dir = tempfile::tempdir().unwrap();
        let monitor = Monitor::new(
            dir.path().join("monitor.json"),
            true,
            Arc::new(Store::new(true)),
            Default::default(),
        );
        let time = now();
        let mut h = monitor.history.lock().unwrap();
        for (age, rtt) in [
            (301000, 100),
            (6000, 200),
            (5000, 500),
            (4000, NONE),
            (3000, 900),
            (1000, 400),
            (0, 600),
        ] {
            let mut p = Ping {
                time: time - age,
                rtt,
                jitter: NONE,
                status: if rtt == NONE { 1 } else { 0 },
            };
            p.jitter = adjacent_jitter(h.ping.last(), &p, 1500);
            h.ping.add(p);
        }
        drop(h);
        let result = monitor.snapshot();
        assert_eq!(result["ping"].as_array().unwrap().len(), 6);
        assert_eq!(result["summary"]["jitter"], 25.0);
        for i in [0, 2, 3, 4] {
            assert!(result["ping"][i]["jitter"].is_null());
        }
        assert_eq!(result["summary"]["sent"], 6);
        assert_eq!(result["summary"]["received"], 5);
    }
    #[test]
    fn fixed_history_bound() {
        assert!(
            std::mem::size_of::<[Ping; 300]>()
                + std::mem::size_of::<[Signal; 150]>()
                + std::mem::size_of::<[Traffic; 150]>()
                <= 13200
        );
        let mut h = Ring::<u16, 300>::new(0);
        for i in 0..700 {
            h.add(i)
        }
        assert_eq!(
            h.iter().copied().collect::<Vec<_>>(),
            (400..700).collect::<Vec<_>>()
        );
    }
    #[test]
    fn reject_shell_and_urls() {
        for value in [
            "",
            "https://baidu.com",
            "baidu.com:80",
            "a;id",
            "-a",
            "::",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(normalize(value).is_err(), "{value}")
        }
        assert_eq!(normalize(" WWW.BAIDU.COM. ").unwrap(), "www.baidu.com");
        assert_eq!(normalize("::1").unwrap(), "::1");
    }
}

type EchoAddress = (u64, std::net::IpAddr, Instant);
fn recent_echo(
    last: Option<EchoAddress>,
    generation: u64,
    now: Instant,
) -> Option<std::net::IpAddr> {
    let (old, ip, stamp) = last?;
    (old == generation && now.saturating_duration_since(stamp) < Duration::from_secs(600))
        .then_some(ip)
}

#[test]
fn dns_fallback_is_bounded_and_target_specific() {
    let now = Instant::now();
    let ip = "192.0.2.1".parse().unwrap();
    let last = Some((1, ip, now));
    assert_eq!(
        recent_echo(last, 1, now + Duration::from_secs(125)),
        Some(ip)
    );
    assert_eq!(recent_echo(last, 1, now + Duration::from_secs(600)), None);
    assert_eq!(recent_echo(last, 2, now), None);
    assert_eq!(recent_echo(None, 1, now), None);
}
