//! Connection watchdog. When the latency probe has failed for the configured time, it walks
//! through the recovery steps the user allowed, in order, and stops at the first one after
//! which the probe succeeds again:
//!
//! 1. re-register on the network (`AT+COPS=2`, then `AT+COPS=0`);
//! 2. switch the radio off and on (`AT+CFUN=0`, `AT+CFUN=1`), putting cell and frequency
//!    locks back if the module dropped them;
//! 3. switch to the other SIM slot, and back again when that does not help;
//! 4. restart the module (`AT+CFUN=1,1`), at most `max_reboots` times until the connection
//!    has been seen working again.
//!
//! Off by default. Needs the latency probe; without it the watchdog only reports that.
use crate::{at::At, events::Events, parser, persistence::Store, telemetry::Monitor};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    /// Seconds of failed probes before recovery starts.
    pub outage_seconds: u32,
    /// Minutes to wait after a recovery attempt before another one may start.
    pub cooldown_minutes: u32,
    pub reregister: bool,
    pub radio: bool,
    pub sim_switch: bool,
    pub reboot: bool,
    /// Restarts allowed until the connection is seen working again.
    pub max_reboots: u32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            outage_seconds: 120,
            cooldown_minutes: 15,
            reregister: true,
            radio: true,
            sim_switch: false,
            reboot: false,
            max_reboots: 3,
        }
    }
}
impl Settings {
    pub fn validate(&self) -> Result<()> {
        if !(30..=3600).contains(&self.outage_seconds) {
            bail!("outage time must be 30-3600 seconds")
        }
        if !(5..=240).contains(&self.cooldown_minutes) {
            bail!("cooldown must be 5-240 minutes")
        }
        if !(1..=10).contains(&self.max_reboots) {
            bail!("restart limit must be 1-10")
        }
        if self.enabled && self.steps().is_empty() {
            bail!("enable at least one recovery step")
        }
        Ok(())
    }
    /// Recovery steps in order, without the ones the user skipped.
    pub fn steps(&self) -> Vec<Step> {
        [
            (self.reregister, Step::Reregister),
            (self.radio, Step::Radio),
            (self.sim_switch, Step::SimSwitch),
            (self.reboot, Step::Reboot),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, step)| step)
        .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Reregister,
    Radio,
    SimSwitch,
    Reboot,
}
impl Step {
    pub fn tier(self) -> u32 {
        match self {
            Step::Reregister => 1,
            Step::Radio => 2,
            Step::SimSwitch => 3,
            Step::Reboot => 4,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Step::Reregister => "reregister",
            Step::Radio => "radio",
            Step::SimSwitch => "sim_switch",
            Step::Reboot => "reboot",
        }
    }
}

/// Waits of the real module; the mock server shortens them so tests finish quickly.
struct Timing {
    tick: Duration,
    startup: Duration,
    outage_unit: Duration,
    cooldown_unit: Duration,
    pause: Duration,
    reregister: Duration,
    radio: Duration,
    sim: Duration,
}
impl Timing {
    fn new(mock: bool) -> Self {
        if mock {
            Self {
                tick: Duration::from_millis(500),
                startup: Duration::from_secs(1),
                outage_unit: Duration::from_millis(50),
                cooldown_unit: Duration::from_secs(1),
                pause: Duration::ZERO,
                reregister: Duration::from_secs(2),
                radio: Duration::from_secs(2),
                sim: Duration::from_secs(2),
            }
        } else {
            Self {
                tick: Duration::from_secs(5),
                // Leave room for registration and dialing after boot.
                startup: Duration::from_secs(180),
                outage_unit: Duration::from_secs(1),
                cooldown_unit: Duration::from_secs(60),
                pause: Duration::from_secs(3),
                reregister: Duration::from_secs(45),
                radio: Duration::from_secs(60),
                sim: Duration::from_secs(90),
            }
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    reboots: u32,
    /// Start of the outage that led to a module restart, so the outage that continues after
    /// the restart keeps its start time (and its notification its full length).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outage_since: Option<u64>,
}

struct Runtime {
    state_error: bool,
    phase: &'static str,
    step: Option<Step>,
    outage_seconds: u64,
    cooldown_until: Option<Instant>,
    reboots: u32,
    outage_since: Option<u64>,
}

pub struct Watchdog {
    settings: tokio::sync::watch::Sender<Settings>,
    runtime: Mutex<Runtime>,
    path: PathBuf,
    state_path: PathBuf,
    store: Arc<Store>,
    timing: Timing,
    change: tokio::sync::Mutex<()>,
    pub(crate) radio_lock: Arc<tokio::sync::Mutex<()>>,
    started: Instant,
}

impl Watchdog {
    pub fn new(path: PathBuf, mock: bool, store: Arc<Store>) -> Arc<Self> {
        let settings = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            .filter(|s| s.validate().is_ok())
            .unwrap_or_default();
        let state_path = path.with_file_name("watchdog-state.json");
        let (saved, state_error) = match std::fs::read(&state_path) {
            Ok(data) => serde_json::from_slice::<Saved>(&data)
                .map(|s| (s, false))
                .unwrap_or_else(|_| (Saved::default(), true)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Saved::default(), false),
            Err(_) => (Saved::default(), true),
        };
        Arc::new(Self {
            settings: tokio::sync::watch::Sender::new(settings),
            runtime: Mutex::new(Runtime {
                phase: "off",
                step: None,
                outage_seconds: 0,
                cooldown_until: None,
                state_error,
                reboots: saved.reboots,
                outage_since: saved.outage_since,
            }),
            path,
            state_path,
            store,
            timing: Timing::new(mock),
            change: tokio::sync::Mutex::new(()),
            radio_lock: Arc::default(),
            started: Instant::now(),
        })
    }
    pub fn settings(&self) -> Settings {
        *self.settings.borrow()
    }
    pub fn snapshot(&self) -> Value {
        let r = self.runtime.lock().unwrap();
        json!({
            "settings": self.settings(),
            "phase": r.phase,
            "tier": r.step.map(Step::tier),
            "step": r.step.map(Step::name),
            "outage_seconds": r.outage_seconds,
            "cooldown_seconds": r.cooldown_until.map(|t| t.saturating_duration_since(Instant::now()).as_secs()),
            "reboots": r.reboots,"state_error":r.state_error,
        })
    }
    async fn write(&self, path: PathBuf, data: String) -> Result<()> {
        let store = self.store.clone();
        let result =
            tokio::task::spawn_blocking(move || store.write(&path, data.as_bytes(), 0o600)).await?;
        // A write that reached the disk but failed to sync still counts.
        match result {
            Err(e) if !e.committed => Err(e.into()),
            _ => Ok(()),
        }
    }
    pub async fn save(&self, settings: Settings) -> Result<()> {
        settings.validate()?;
        let _guard = self.change.lock().await;
        if self.settings() == settings {
            return Ok(());
        }
        self.write(
            self.path.clone(),
            format!("{}\n", serde_json::to_string(&settings)?),
        )
        .await?;
        self.settings.send_replace(settings);
        Ok(())
    }
    async fn set_reboots(&self, reboots: u32, outage_since: Option<u64>) -> Result<()> {
        {
            let r = self.runtime.lock().unwrap();
            if !r.state_error && r.reboots == reboots && r.outage_since == outage_since {
                return Ok(());
            }
        }
        let path = self.state_path.clone();
        let store = self.store.clone();
        let data = serde_json::to_vec(&Saved {
            reboots,
            outage_since,
        })?;
        let result = tokio::task::spawn_blocking(move || store.write(&path, &data, 0o600)).await?;
        let mut r = self.runtime.lock().unwrap();
        r.state_error = result.is_err();
        result?;
        r.reboots = reboots;
        r.outage_since = outage_since;
        Ok(())
    }
    fn set_phase(&self, phase: &'static str, step: Option<Step>, outage_ms: u64) {
        let mut r = self.runtime.lock().unwrap();
        r.phase = phase;
        r.step = step;
        r.outage_seconds = outage_ms / 1000;
    }
    pub fn start(self: &Arc<Self>, at: At, monitor: Arc<Monitor>, events: Arc<Events>) {
        // An outage that led to a restart goes on until the probe succeeds again. A record left
        // while the watchdog was switched off afterwards is stale.
        let resumed = self.runtime.lock().unwrap().outage_since;
        if let Some(since) = resumed
            && self.settings().enabled
        {
            events.resume_outage(since);
        }
        let this = self.clone();
        tokio::spawn(async move {
            let mut changes = this.settings.subscribe();
            let mut retry_after: Option<(Instant, Instant)> = None;
            loop {
                let settings = *changes.borrow_and_update();
                let tick = this.timing.tick;
                // A working connection ends the restart series, during the startup wait too.
                if settings.enabled && monitor.connected() == Some(true) {
                    let _ = this.set_reboots(0, None).await;
                }
                if !settings.enabled {
                    this.set_phase("off", None, 0);
                    // Switched off: no restart series continues.
                    if this.set_reboots(0, None).await.is_err() {
                        tokio::select! {
                            _=tokio::time::sleep(Duration::from_secs(60))=>{},
                            _=changes.changed()=>{},
                        }
                        continue;
                    }
                    if changes.changed().await.is_err() {
                        return;
                    }
                    continue;
                }
                let cooling = {
                    let mut r = this.runtime.lock().unwrap();
                    if r.cooldown_until.is_some_and(|t| t <= Instant::now()) {
                        r.cooldown_until = None;
                    }
                    r.cooldown_until.is_some()
                };
                let outage = monitor.failure();
                match monitor
                    .connected()
                    .map(|_| outage.map_or(0, |(since, _, _)| since.elapsed().as_millis() as u64))
                {
                    _ if this.started.elapsed() < this.timing.startup => {
                        this.set_phase("startup", None, 0)
                    }
                    None => this.set_phase("no_probe", None, 0),
                    Some(0) => {
                        this.set_phase(if cooling { "cooldown" } else { "monitoring" }, None, 0)
                    }
                    Some(ms) if cooling => this.set_phase("cooldown", None, ms),
                    Some(ms)
                        if ms
                            < this.timing.outage_unit.as_millis() as u64
                                * u64::from(settings.outage_seconds) =>
                    {
                        this.set_phase("outage", None, ms)
                    }
                    Some(_) => {
                        let Some((since, _, _)) = outage else {
                            continue;
                        };
                        if retry_after
                            .is_some_and(|(start, until)| start == since && Instant::now() < until)
                        {
                            this.set_phase("outage", None, since.elapsed().as_millis() as u64);
                        } else if this.recover(&at, &monitor, &events, &changes, since).await {
                            retry_after = None;
                            let mut r = this.runtime.lock().unwrap();
                            r.cooldown_until = Some(
                                Instant::now()
                                    + this.timing.cooldown_unit * settings.cooldown_minutes,
                            );
                            r.phase = "cooldown";
                            r.step = None;
                        } else {
                            // A skipped check is not a radio action. Back off only for this outage.
                            retry_after = Some((since, Instant::now() + this.timing.tick * 6));
                            this.set_phase("outage", None, since.elapsed().as_millis() as u64);
                        }
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(tick) => {}
                    changed = changes.changed() => if changed.is_err() { return },
                }
            }
        });
    }
    // Only upgrade after a new probe that started after the decision point.
    // A target change, disable, recovery or new outage invalidates the old plan.
    async fn confirm_failure(monitor: &Monitor, since: Instant) -> Option<bool> {
        let after = Instant::now();
        monitor.request_probe();
        let deadline = after + Duration::from_secs(5);
        loop {
            let completed = monitor.probe_completed.notified();
            let (first, latest, sent) = monitor.failure()?;
            if first != since || Instant::now() >= deadline {
                return None;
            }
            if latest >= after {
                return Some(sent);
            }
            tokio::time::timeout_at(deadline.into(), completed)
                .await
                .ok()?;
        }
    }
    async fn recover(
        &self,
        at: &At,
        monitor: &Monitor,
        events: &Events,
        changes: &tokio::sync::watch::Receiver<Settings>,
        since: Instant,
    ) -> bool {
        let mut attempted = false;
        let settings = *changes.borrow();
        let generation = monitor.probe_generation();
        let current = || {
            !changes.has_changed().unwrap_or(true)
                && monitor
                    .failure()
                    .is_some_and(|(start, _, _)| start == since)
        };
        let mut started = false;
        for step in settings.steps() {
            if !current() {
                return attempted;
            }
            // The lock snapshot and its restoration must not race a UI change.
            let radio_guard = if step == Step::Radio {
                Some(self.radio_lock.lock().await)
            } else {
                None
            };
            if !current() {
                return attempted;
            }
            // Check the actual session before acting. Unknown and local errors are
            // never evidence for changing a SIM or restarting a working session.
            let session = tokio::time::timeout(Duration::from_secs(5), at.run(r#"AT+QMAP="WWAN""#))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            if !current() {
                return attempted;
            }
            let Some(echo_timeout) = Self::confirm_failure(monitor, since).await else {
                return attempted;
            };
            if !current() {
                return attempted;
            }
            let down = crate::cell_lock::session_down(&session);
            let allow_soft = echo_timeout
                && crate::cell_lock::dialed(&session)
                && matches!(step, Step::Reregister | Step::Radio);
            if !down && !allow_soft {
                events.push("watchdog_unconfirmed", "warn", json!({"step":step.name()}));
                return attempted;
            }
            if !started {
                events.push(
                    "watchdog_start",
                    "warn",
                    json!({"seconds":since.elapsed().as_secs()}),
                );
                started = true;
            }
            self.set_phase("recovering", Some(step), since.elapsed().as_millis() as u64);
            let failed = |error: String| {
                events.push(
                    "watchdog_step_failed",
                    "bad",
                    json!({"tier":step.tier(),"step":step.name(),"error":error}),
                )
            };
            let mut original_slot = None;
            let (wait, result) = match step {
                Step::Reregister => {
                    attempted = true;
                    (self.timing.reregister, self.reregister(at).await)
                }
                Step::Radio => (
                    self.timing.radio,
                    self.radio_if(at, events, current, &mut attempted).await,
                ),
                Step::SimSwitch => {
                    let result = async {
                        let original = Self::slot(at).await?;
                        if !current() {
                            bail!("recovery cancelled")
                        }
                        original_slot = Some(original);
                        attempted = true;
                        Self::set_slot(at, 3 - original).await
                    }
                    .await;
                    (self.timing.sim, result)
                }
                Step::Reboot => {
                    let (reboots, old_since, blocked) = {
                        let r = self.runtime.lock().unwrap();
                        (r.reboots, r.outage_since, r.state_error)
                    };
                    if blocked {
                        failed("restart accounting unavailable".into());
                        return attempted;
                    }
                    if reboots >= settings.max_reboots {
                        events.push(
                            "watchdog_reboot_limit",
                            "bad",
                            json!({"limit":settings.max_reboots}),
                        );
                        continue;
                    }
                    if let Err(e) = self.set_reboots(reboots + 1, events.outage_since()).await {
                        failed(e.to_string());
                        return attempted;
                    }
                    if !current() {
                        let _ = self.set_reboots(reboots, old_since).await;
                        return attempted;
                    }
                    events.push(
                        "watchdog_step",
                        "bad",
                        json!({"tier":step.tier(),"step":step.name(),"count":reboots+1}),
                    );
                    attempted = true;
                    match at.run("AT+CFUN=1,1").await {
                        Ok(raw)
                            if raw
                                .lines()
                                .any(|l| l.trim() == "ERROR" || l.starts_with("+CME ERROR")) =>
                        {
                            failed("restart rejected".into());
                            if let Err(e) = self.set_reboots(reboots, old_since).await {
                                failed(e.to_string());
                            }
                        }
                        Err(e) => failed(format!("restart unconfirmed: {e}")),
                        Ok(raw) if parser::ok(&raw) => {}
                        Ok(_) => failed("restart unconfirmed".into()),
                    }
                    // A missing answer may mean the module already restarted.
                    // Keep the reserved count unless rejection was explicit.
                    return attempted;
                }
            };
            at.invalidate().await;
            drop(radio_guard);
            let success = result.is_ok();
            match result {
                Ok(()) => events.push(
                    "watchdog_step",
                    "warn",
                    json!({"tier":step.tier(),"step":step.name()}),
                ),
                Err(e) => failed(e.to_string()),
            }
            let deadline = Instant::now() + wait;
            if current() {
                monitor.request_probe();
            }
            while current() && Instant::now() < deadline && (success || step != Step::SimSwitch) {
                tokio::time::sleep(
                    self.timing
                        .tick
                        .min(deadline.saturating_duration_since(Instant::now())),
                )
                .await;
            }
            // A long polling interval can exceed a whole settle window. Give
            // the last step a chance to detect recovery before entering cooldown.
            if success
                && current()
                && monitor
                    .failure()
                    .is_some_and(|(_, last, _)| last.elapsed() >= self.timing.tick)
            {
                Self::confirm_failure(monitor, since).await;
            }
            if generation == monitor.probe_generation() && monitor.connected() == Some(true) {
                events.push(
                    "watchdog_recovered",
                    "info",
                    json!({"tier":step.tier(),"step":step.name()}),
                );
                return attempted;
            }
            if let Some(original) = original_slot {
                // A rejected or ambiguous switch must not toggle the current slot again.
                match Self::restore_slot(at, original).await {
                    Ok(true) => events.push("watchdog_sim_back", "warn", json!({"slot":original})),
                    Ok(false) => {}
                    Err(e) => {
                        failed(e.to_string());
                        return attempted;
                    }
                }
                at.invalidate().await;
                tokio::time::sleep(self.timing.pause).await;
            }
            if !current() {
                return attempted;
            }
        }
        if current() {
            events.push("watchdog_gave_up", "bad", json!({}));
        }
        attempted
    }
    async fn reregister(&self, at: &At) -> Result<()> {
        ok(at.run("AT+COPS=2").await?)?;
        tokio::time::sleep(self.timing.pause).await;
        ok(at.run("AT+COPS=0").await?)
    }
    /// Radio off and on. Cell locks are not saved in the module (save_ctrl 0) and may be
    /// dropped; any that disappeared are sent again with the values read before.
    #[cfg(test)]
    async fn radio(&self, at: &At, events: &Events) -> Result<()> {
        self.radio_if(at, events, || true, &mut false).await
    }
    async fn radio_if(
        &self,
        at: &At,
        events: &Events,
        current: impl Fn() -> bool,
        attempted: &mut bool,
    ) -> Result<()> {
        const QUERY: &str = "AT+QNWLOCK=\"common/4g\";+QNWLOCK=\"common/5g\"";
        let before_raw = at.run(QUERY).await.unwrap_or_default();
        let before = parser::cell_locks(&before_raw);
        let before_freq =
            parser::nr_freq_lock(&at.run(crate::freq_lock::QUERY).await.unwrap_or_default())
                .unwrap_or_default();
        if !current() {
            bail!("recovery cancelled")
        }
        *attempted = true;
        ok(at.run("AT+CFUN=0").await?)?;
        tokio::time::sleep(self.timing.pause + self.timing.pause).await;
        // The radio is off now; giving up after one failed answer would leave it off.
        let mut on = Err(anyhow::anyhow!("radio not switched on"));
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(self.timing.pause).await;
            }
            on = match at.run("AT+CFUN=1").await {
                Ok(raw) => ok(raw),
                Err(e) => Err(e),
            };
            if on.is_ok() {
                break;
            }
        }
        on?;
        tokio::time::sleep(self.timing.pause).await;
        if !before_freq.is_empty()
            && parser::nr_freq_lock(&at.run(crate::freq_lock::QUERY).await.unwrap_or_default())
                .is_some_and(|e| e.is_empty())
        {
            let restored = at
                .run(&crate::freq_lock::command(&before_freq))
                .await
                .is_ok_and(|raw| parser::ok(&raw));
            events.push(
                "watchdog_lock_restored",
                if restored { "info" } else { "bad" },
                json!({"radio":"nr_freq","ok":restored}),
            );
        }
        let after = parser::cell_locks(&at.run(QUERY).await.unwrap_or_default());
        for (radio, key) in [("lte", "common/4g"), ("nr", "common/5g")] {
            if let Some(values) = before[radio].as_array()
                && after[radio].is_null()
            {
                let list: Vec<String> = values.iter().map(|v| v.to_string()).collect();
                let restored = at
                    .run(&format!("AT+QNWLOCK=\"{key}\",{}", list.join(",")))
                    .await
                    .is_ok_and(|raw| parser::ok(&raw));
                events.push(
                    "watchdog_lock_restored",
                    if restored { "info" } else { "bad" },
                    json!({"radio":radio,"ok":restored}),
                );
            }
        }
        Ok(())
    }
    async fn slot(at: &At) -> Result<u32> {
        let raw = at.run("AT+QUIMSLOT?").await?;
        ok(raw.clone())?;
        parser::lines(&raw)
            .filter_map(|l| l.trim().strip_prefix("+QUIMSLOT:"))
            .find_map(|v| v.trim().parse::<u32>().ok())
            .filter(|s| matches!(s, 1 | 2))
            .ok_or_else(|| anyhow::anyhow!("cannot read the SIM slot"))
    }
    async fn set_slot(at: &At, slot: u32) -> Result<()> {
        ok(at.run(&format!("AT+QUIMSLOT={slot}")).await?)?;
        if Self::slot(at).await? != slot {
            bail!("SIM slot change unconfirmed")
        }
        Ok(())
    }
    async fn restore_slot(at: &At, original: u32) -> Result<bool> {
        if Self::slot(at).await? == original {
            return Ok(false);
        }
        Self::set_slot(at, original).await?;
        Ok(true)
    }
}
fn ok(raw: String) -> Result<()> {
    if parser::ok(&raw) {
        Ok(())
    } else {
        bail!("{}", raw.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn steps_follow_the_switches_in_order() {
        let mut s = Settings::default();
        assert!(!s.enabled, "off by default");
        assert_eq!(s.steps(), [Step::Reregister, Step::Radio]);
        s.reregister = false;
        s.sim_switch = true;
        s.reboot = true;
        assert_eq!(s.steps(), [Step::Radio, Step::SimSwitch, Step::Reboot]);
        assert_eq!(
            s.steps().iter().map(|s| s.tier()).collect::<Vec<_>>(),
            [2, 3, 4]
        );
    }
    #[tokio::test]
    async fn the_radio_is_switched_on_again_after_a_failed_answer() {
        let dir = tempfile::tempdir().unwrap();
        let watchdog = Watchdog::new(
            dir.path().join("watchdog.json"),
            true,
            Arc::new(Store::new(true)),
        );
        let at = At::start(true, vec![]).unwrap();
        at.overrides
            .lock()
            .unwrap()
            .insert("AT+CFUN=1".into(), "ERROR".into());
        assert!(watchdog.radio(&at, &Events::default()).await.is_err());
        let tries = at
            .trace
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == "AT+CFUN=1")
            .count();
        assert_eq!(tries, 3);
    }
    #[tokio::test]
    async fn a_restart_record_is_dropped_while_switched_off() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("watchdog-state.json");
        std::fs::write(&state, r#"{"reboots":2,"outage_since":5000}"#).unwrap();
        let store = Arc::new(Store::new(true));
        let watchdog = Watchdog::new(dir.path().join("watchdog.json"), true, store.clone());
        let events = Arc::new(Events::default());
        let monitor = Monitor::new(dir.path().join("monitor.json"), true, store, events.clone());
        let at = At::start(true, vec![]).unwrap();
        watchdog.start(at, monitor, events.clone());
        assert_eq!(events.outage_since(), None, "a stale outage is not resumed");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let saved: Saved = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
        assert_eq!((saved.reboots, saved.outage_since), (0, None));
    }
    #[test]
    fn settings_are_validated() {
        let mut s = Settings {
            enabled: true,
            ..Settings::default()
        };
        assert!(s.validate().is_ok());
        s.outage_seconds = 10;
        assert!(s.validate().is_err());
        s.outage_seconds = 120;
        s.max_reboots = 0;
        assert!(s.validate().is_err());
        s.max_reboots = 3;
        s.reregister = false;
        s.radio = false;
        assert!(s.validate().is_err(), "an enabled watchdog needs a step");
        s.enabled = false;
        assert!(s.validate().is_ok());
        assert!(
            serde_json::from_str::<Settings>(r#"{"enabled":true,"extra":1}"#).is_err(),
            "unknown fields are rejected"
        );
    }
}

#[cfg(test)]
mod recovery_regressions {
    use super::*;
    #[tokio::test]
    async fn cannot_reboot_without_durable_accounting() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(true));
        let w = Watchdog::new(dir.path().join("watchdog.json"), true, store.clone());
        std::fs::create_dir(&w.state_path).unwrap();
        let events = Arc::new(Events::default());
        let m = Monitor::new(dir.path().join("monitor.json"), true, store, events.clone());
        let at = At::start(true, vec![]).unwrap();
        w.save(Settings {
            enabled: true,
            outage_seconds: 30,
            reboot: true,
            reregister: false,
            radio: false,
            ..Default::default()
        })
        .await
        .unwrap();
        m.set_target("down.invalid").await.unwrap();
        m.start(at.clone());
        w.start(at.clone(), m, events);
        tokio::time::sleep(Duration::from_millis(4200)).await;
        assert_eq!(w.snapshot()["reboots"], 0);
        assert!(!at.trace.lock().unwrap().iter().any(|c| c == "AT+CFUN=1,1"));
    }

    async fn fixture(
        settings: Settings,
    ) -> (
        tempfile::TempDir,
        Arc<Watchdog>,
        Arc<Monitor>,
        Arc<Events>,
        At,
        Instant,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::new(true));
        let w = Watchdog::new(dir.path().join("watchdog.json"), true, store.clone());
        let events = Arc::new(Events::default());
        let m = Monitor::new(dir.path().join("monitor.json"), true, store, events.clone());
        let at = At::start(true, vec![]).unwrap();
        w.save(settings).await.unwrap();
        m.set_schedule(crate::telemetry::Schedule {
            sample_enabled: false,
            ping_interval: 300,
            ..Default::default()
        })
        .await
        .unwrap();
        m.set_target("down.invalid").await.unwrap();
        m.start(at.clone());
        tokio::task::yield_now().await;
        let since = m.failure().unwrap().0;
        (dir, w, m, events, at, since)
    }
    #[tokio::test]
    async fn unconfirmed_outage_skips_long_cooldown() {
        let (_dir, w, m, e, at, _) = fixture(Settings {
            enabled: true,
            outage_seconds: 30,
            ..Default::default()
        })
        .await;
        at.overrides
            .lock()
            .unwrap()
            .insert(r#"AT+QMAP="WWAN""#.into(), "ERROR".into());
        w.start(at.clone(), m, e.clone());
        tokio::time::timeout(Duration::from_secs(5), async {
            while e.snapshot()["events"][0]["kind"] != "watchdog_unconfirmed" {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert!(w.snapshot()["cooldown_seconds"].is_null());
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(at.trace.lock().unwrap().len(), 1);
    }
    #[tokio::test]
    async fn fresh_echo_timeout_with_active_session_allows_soft_recovery() {
        let (_dir, w, m, e, at, since) = fixture(Settings {
            enabled: true,
            reregister: true,
            radio: false,
            ..Default::default()
        })
        .await;
        let active = "+QMAP: \"WWAN\",1,1,\"IPV4\",\"10.0.0.1\"\r\nOK\r\n";
        assert!(crate::cell_lock::dialed(active));
        at.overrides
            .lock()
            .unwrap()
            .insert(r#"AT+QMAP="WWAN""#.into(), active.into());
        assert!(w.recover(&at, &m, &e, &w.settings.subscribe(), since).await);
        assert_eq!(
            at.trace.lock().unwrap().as_slice(),
            [r#"AT+QMAP="WWAN""#, "AT+COPS=2", "AT+COPS=0"]
        );
    }
    #[tokio::test]
    async fn stale_or_active_session_cannot_trigger_destructive_steps() {
        let (_dir, w, m, e, at, since) = fixture(Settings {
            enabled: true,
            reregister: false,
            radio: false,
            sim_switch: true,
            reboot: true,
            ..Default::default()
        })
        .await;
        for response in [
            "ERROR",
            "OK",
            "+QMAP: \"WWAN\",1,1,\"IPV4\",\"10.0.0.1\"\r\nOK\r\n",
        ] {
            at.overrides
                .lock()
                .unwrap()
                .insert(r#"AT+QMAP="WWAN""#.into(), response.into());
            let before = m.failure().unwrap().1;
            w.recover(&at, &m, &e, &w.settings.subscribe(), since).await;
            assert!(
                m.failure().unwrap().1 > before,
                "must confirm with a new sample even with a 300 s interval"
            );
        }
        assert!(
            at.trace
                .lock()
                .unwrap()
                .iter()
                .all(|c| c == r#"AT+QMAP="WWAN""#)
        );
        assert_eq!(e.snapshot()["events"][0]["kind"], "watchdog_unconfirmed");
    }
    #[tokio::test]
    async fn failed_switch_is_not_toggled_again() {
        let (_dir, w, m, e, at, since) = fixture(Settings {
            enabled: true,
            reregister: false,
            radio: false,
            sim_switch: true,
            ..Default::default()
        })
        .await;
        at.overrides.lock().unwrap().extend([
            ("AT+QUIMSLOT?".into(), "+QUIMSLOT: 1".into()),
            ("AT+QUIMSLOT=2".into(), "ERROR".into()),
        ]);
        w.recover(&at, &m, &e, &w.settings.subscribe(), since).await;
        assert_eq!(
            at.trace
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.starts_with("AT+QUIMSLOT="))
                .count(),
            1
        );
        assert!(!e.snapshot().to_string().contains("watchdog_sim_back"));
    }
    #[tokio::test]
    async fn explicit_restart_rejection_returns_the_reserved_count() {
        let (_dir, w, m, e, at, since) = fixture(Settings {
            enabled: true,
            reregister: false,
            radio: false,
            reboot: true,
            ..Default::default()
        })
        .await;
        at.overrides
            .lock()
            .unwrap()
            .insert("AT+CFUN=1,1".into(), "ERROR".into());
        w.recover(&at, &m, &e, &w.settings.subscribe(), since).await;
        assert!(at.trace.lock().unwrap().iter().any(|c| c == "AT+CFUN=1,1"));
        assert_eq!(w.snapshot()["reboots"], 0);
        let saved: Saved = serde_json::from_slice(&std::fs::read(&w.state_path).unwrap()).unwrap();
        assert_eq!(saved.reboots, 0);
    }
    #[tokio::test]
    async fn disable_and_target_change_cancel_pending_escalation() {
        for disable in [true, false] {
            let (_dir, w, m, e, at, since) = fixture(Settings {
                enabled: true,
                ..Default::default()
            })
            .await;
            let receiver = w.settings.subscribe();
            let recover = w.recover(&at, &m, &e, &receiver, since);
            let cancel = async {
                tokio::time::timeout(Duration::from_secs(2), async {
                    while !at.trace.lock().unwrap().iter().any(|c| c == "AT+COPS=0") {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap();
                if disable {
                    let mut config = m.schedule();
                    config.ping_enabled = false;
                    m.set_schedule(config).await.unwrap();
                    assert!(m.failure().is_none());
                    config.ping_enabled = true;
                    m.set_schedule(config).await.unwrap();
                    tokio::task::yield_now().await;
                    assert_ne!(m.failure().unwrap().0, since);
                } else {
                    m.set_target("up.test").await.unwrap();
                    tokio::task::yield_now().await;
                    assert_eq!(m.connected(), Some(true));
                }
            };
            tokio::join!(recover, cancel);
            assert!(!at.trace.lock().unwrap().iter().any(|c| c == "AT+CFUN=0"));
            assert!(!e.snapshot().to_string().contains("watchdog_recovered"));
        }
    }
}
