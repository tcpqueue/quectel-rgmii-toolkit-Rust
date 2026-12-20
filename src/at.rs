use crate::at_policy as policy;
use anyhow::{Context, Result, bail};
#[cfg(unix)]
use std::io::{Read, Write};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

pub const DASHBOARD: &str = "AT+QSIMSTAT?;+CSQ;+QTEMP;+QUIMSLOT?;+QSPN;+QMAP=\"WWAN\";+QENG=\"servingcell\";+QCAINFO;+QGDNRCNT?;+CGCONTRDP=1;+QRSRP";
pub const AMBR_QNWCFG: &str = "AT+QNWCFG=\"nr5g_ambr\"";
pub const AMBR_C5GQOS: &str = "AT+C5GQOSRDP";
pub const SIGNAL: &str = "AT+QTEMP;+QENG=\"servingcell\"";
pub const SMS_LIST: &str = "AT+CMGF=0;+CNMI=2,1,0,0,0;+CMGL=4";
pub const DEVICE_IDENTITY: &str = "AT+CGMI;+CGSN;+QGMR";
pub const DEVICE_SIM: &str = "AT+CIMI;+ICCID;+CNUM";
pub fn commands(page: &str) -> Vec<&'static str> {
    match page {
        "dashboard" => vec![DASHBOARD],
        // Module identity first and alone: without a SIM the SIM queries fail or stall, and a
        // chained command that times out loses every answer in it, the IMEI included.
        "device" => vec![
            DEVICE_IDENTITY,
            "AT+QSIMSTAT?;+CPIN?;+QMAP=\"WWAN\"",
            DEVICE_SIM,
            "AT+QMAP=\"LANIP\"",
        ],
        "network" => vec![
            "AT+QUIMSLOT?;+QNWPREFCFG=\"mode_pref\";+QNWPREFCFG=\"nr5g_disable_mode\";+CGDCONT?;+CGCONTRDP=1;+QNWLOCK=\"common/4g\";+QNWLOCK=\"common/5g\"",
            "AT+QCAINFO",
        ],
        "bands" => vec![
            "AT+QNWPREFCFG=\"lte_band\";+QNWPREFCFG= \"nsa_nr5g_band\";+QNWPREFCFG= \"nr5g_band\"",
        ],
        "settings" => vec![
            "AT+QMAP=\"MPDN_RULE\";+QMAP=\"DHCPV6DNS\";+QCFG=\"usbnet\";+QMAP=\"DMZ\";+QMAP=\"DHCPV4DNS\"",
            "AT+CGSN",
            "AT+QMAP=\"LANIP\"",
        ],
        // PDP contexts, then the IMS setting alone: firmware without it must not hide the rest.
        "pdp" => vec![
            "AT+CGDCONT?;+CGACT?;+CGPADDR",
            "AT+QCFG=\"ims\"",
            "AT+QSIMDET?;+QNWPREFCFG=\"roam_pref\";+QUIMSLOT?",
        ],
        // MBN profiles, then the bands the active profile allows.
        "mbn" => vec![
            "AT+QMBNCFG=\"AutoSel\";+QMBNCFG=\"list\"",
            "AT+QNWPREFCFG=\"policy_band\"",
        ],
        "sms" => vec![SMS_LIST],
        "model" => vec!["AT+CGMM"],
        _ => vec![],
    }
}
struct Request {
    /// Entry in the queue log shown on the AT terminal page.
    id: u64,
    command: String,
    sms: Option<String>,
    storage: Option<crate::sms::Storage>,
    timeout: Option<Duration>,
    reply: oneshot::Sender<Result<String>>,
}
struct Entry {
    invalidated: bool,
    requested: Instant,
    updated: Option<Instant>,
    response: Arc<str>,
    running: Option<tokio::sync::watch::Receiver<bool>>,
    /// The last run failed (timeout, port error); its text must not be served for `max_age`.
    failed: bool,
}
const CACHE_BYTES: usize = 1024 * 1024;
/// How long a failed query's error stays cached before the next request retries it.
const FAILED_MAX_AGE: Duration = Duration::from_secs(3);

fn fresh(command: &str, entry: &Entry) -> bool {
    let max_age = if entry.failed {
        FAILED_MAX_AGE
    } else {
        policy::max_age(command)
    };
    entry.updated.is_some_and(|time| time.elapsed() < max_age)
}

fn trim_cache(cache: &mut HashMap<String, Entry>, keep: &str) {
    while cache.values().map(|e| e.response.len()).sum::<usize>() > CACHE_BYTES {
        let key = cache
            .iter()
            .filter(|(key, entry)| key.as_str() != keep && entry.running.is_none())
            .min_by_key(|(_, entry)| entry.updated)
            .map(|(key, _)| key.clone());
        let Some(key) = key else { break };
        cache.remove(&key);
    }
}

fn cacheable(command: &str) -> bool {
    if matches!(command, SMS_LIST | AMBR_QNWCFG | AMBR_C5GQOS) {
        return true;
    }
    static ALLOWED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let allowed = ALLOWED.get_or_init(|| {
        [
            "dashboard",
            "device",
            "network",
            "bands",
            "settings",
            "model",
            "pdp",
            "mbn",
        ]
        .iter()
        .flat_map(|page| commands(page))
        .flat_map(split)
        .map(|s| s.replace(' ', "").to_ascii_uppercase())
        .collect()
    });
    split(command)
        .iter()
        .all(|part| allowed.contains(&part.replace(' ', "").to_ascii_uppercase()))
}
#[derive(Clone)]
pub struct At {
    #[cfg(test)]
    pub trace: Arc<Mutex<Vec<String>>>,
    tx: mpsc::Sender<Request>,
    cache: Arc<Mutex<HashMap<String, Entry>>>,
    pub overrides: Arc<Mutex<HashMap<String, String>>>,
    pub mock: bool,
    pub sms_changed: Arc<tokio::sync::Notify>,
    /// Running, waiting and recently finished requests, for the AT queue view.
    pub log: Arc<crate::at_log::AtLog>,
    ready: Instant,
}
impl At {
    pub fn start(mock: bool, devices: Vec<String>) -> Result<Self> {
        let (tx, mut rx) = mpsc::channel::<Request>(16);
        let overrides = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let mocks = overrides.clone();
        let sms_changed = Arc::new(tokio::sync::Notify::new());
        let sms_notify = sms_changed.clone();
        let log = Arc::new(crate::at_log::AtLog::default());
        let worker_log = log.clone();
        std::thread::Builder::new()
            .name("at-worker".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let fixtures: HashMap<String, String> =
                    serde_json::from_str(include_str!("../tests/fixtures/mock-at.json")).unwrap();
                let mut port: Option<Port> = None;
                // Per instance, so parallel tests each get their own simulated module.
                let mut mock_freq_lock = String::new();
                let now = crate::at_log::Stamp::now;
                while let Some(request) = rx.blocking_recv() {
                    if request.reply.is_closed() {
                        worker_log.cancelled(request.id, now());
                        continue;
                    }
                    worker_log.started(request.id, now());
                    let result = if mock {
                        Ok(crate::mock::response(
                            &request.command,
                            &fixtures,
                            &mocks.lock().unwrap(),
                            &mut mock_freq_lock,
                        ))
                    } else {
                        (|| -> Result<String> {
                            if port.is_none() {
                                let mut last = anyhow::anyhow!("no AT device available");
                                for path in &devices {
                                    match Port::open(path, Some(sms_notify.clone())) {
                                        Ok(p) => {
                                            port = Some(p);
                                            break;
                                        }
                                        Err(e) => last = e,
                                    }
                                }
                                if port.is_none() {
                                    return Err(last);
                                }
                            }
                            let _lock = global_lock()?;
                            let p = port.as_mut().unwrap();
                            let result = if request.command == SMS_LIST {
                                p.sms_list()
                            } else if let Some(storage) = request.storage {
                                p.sms_in_storage(storage, &request.command)
                            } else {
                                p.execute(&request.command, request.sms.as_deref(), request.timeout)
                            };
                            if result.is_err() {
                                if !p.disconnected {
                                    p.capture.store(true, std::sync::atomic::Ordering::Release);
                                    p.drain(Duration::from_millis(1000));
                                    p.capture.store(false, std::sync::atomic::Ordering::Release);
                                }
                                if p.disconnected {
                                    port = None;
                                }
                            }
                            result
                        })()
                    };
                    worker_log.finished(request.id, &result, now());
                    let _ = request.reply.send(result);
                }
            })?;
        let uptime = std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or(35.0);
        let delay = if mock { 0.0 } else { (35.0 - uptime).max(0.0) };
        Ok(Self {
            #[cfg(test)]
            trace: Arc::new(Mutex::new(Vec::new())),
            tx,
            cache: Arc::new(Mutex::new(HashMap::new())),
            overrides,
            mock,
            sms_changed,
            log,
            ready: Instant::now() + Duration::from_secs_f64(delay),
        })
    }
    pub async fn run(&self, command: &str) -> Result<String> {
        self.transaction(command, None).await
    }
    pub async fn transaction(&self, command: &str, sms: Option<String>) -> Result<String> {
        self.transaction_timeout(command, sms, None).await
    }
    pub async fn wait_ready(&self) {
        tokio::time::sleep_until(self.ready.into()).await;
    }
    pub async fn transaction_timeout(
        &self,
        command: &str,
        sms: Option<String>,
        timeout: Option<Duration>,
    ) -> Result<String> {
        self.request(command, sms, timeout, None).await
    }
    pub async fn delete_sms(
        &self,
        storage: crate::sms::Storage,
        indices: &[u16],
        all: bool,
    ) -> Result<String> {
        let command = if all {
            "AT+CMGD=1,4".to_owned()
        } else {
            if indices.is_empty() || indices.len() > 1024 {
                bail!("invalid SMS indices")
            }
            format!(
                "AT{}",
                indices
                    .iter()
                    .map(|i| format!("+CMGD={i}"))
                    .collect::<Vec<_>>()
                    .join(";")
            )
        };
        let response = self.request(&command, None, None, Some(storage)).await?;
        if !crate::parser::ok(&response) {
            bail!("SMS deletion rejected: {response}")
        }
        self.invalidate().await;
        Ok(response)
    }
    async fn request(
        &self,
        command: &str,
        sms: Option<String>,
        timeout: Option<Duration>,
        storage: Option<crate::sms::Storage>,
    ) -> Result<String> {
        if command.len() > 4096 || command.chars().any(|c| c.is_control()) {
            bail!("invalid AT command")
        }
        #[cfg(test)]
        {
            let mut trace = self.trace.lock().unwrap();
            if let Some(storage) = storage {
                trace.push(format!("AT+CPMS=\"{}\"", storage.name()));
            }
            trace.push(command.into());
        }
        let (reply, rx) = oneshot::channel();
        let id = self.log.queued(command, crate::at_log::Stamp::now());
        let sent = self.tx.try_send(Request {
            id,
            command: command.into(),
            sms,
            storage,
            timeout,
            reply,
        });
        if sent.is_err() {
            let error = anyhow::anyhow!("AT queue busy");
            self.log.finished(
                id,
                &Err(anyhow::anyhow!("{error}")),
                crate::at_log::Stamp::now(),
            );
            return Err(error);
        }
        rx.await.context("AT worker stopped")?
    }
    pub async fn fetch(&self, command: &str, force: bool) -> Result<String> {
        self.fetch_wait(command, force, true).await
    }
    pub async fn fetch_wait(&self, command: &str, force: bool, wait: bool) -> Result<String> {
        if policy::action(command) || !cacheable(command) {
            let result = self.run(command).await;
            self.invalidate().await;
            return result;
        }
        let delayed = self.ready > Instant::now() && !policy::immediate(command);
        let (mut completion, old) = {
            let mut cache = self.cache.lock().unwrap();
            if wait && let Some(entry) = cache.get_mut(command) {
                entry.requested = Instant::now();
            }
            if let Some(entry) = cache.get(command)
                && !force
                && fresh(command, entry)
            {
                return Ok(entry.response.to_string());
            }
            if !cache.contains_key(command) {
                if cache.len() >= 64 {
                    let key = cache
                        .iter()
                        .filter(|(_, e)| e.running.is_none())
                        .min_by_key(|(_, e)| e.updated)
                        .map(|(k, _)| k.clone())
                        .context("AT cache busy")?;
                    cache.remove(&key);
                }
                cache.insert(
                    command.into(),
                    Entry {
                        requested: Instant::now(),
                        updated: None,
                        response: Arc::from(policy::PENDING),
                        running: None,
                        invalidated: false,
                        failed: false,
                    },
                );
            }
            let entry = cache.get_mut(command).unwrap();
            let old = entry.response.clone();
            let receiver = if let Some(receiver) = &entry.running {
                receiver.clone()
            } else {
                let (sender, receiver) = tokio::sync::watch::channel(false);
                entry.invalidated = false;
                entry.running = Some(receiver.clone());
                let this = self.clone();
                let command = command.to_owned();
                tokio::spawn(async move {
                    if !policy::immediate(&command)
                        && let Some(delay) = this.ready.checked_duration_since(Instant::now())
                    {
                        tokio::time::sleep(delay).await
                    }
                    let result = this.run(&command).await;
                    let failed = result.is_err();
                    let response = result.unwrap_or_else(|e| format!("ERROR: {e}"));
                    let mut cache = this.cache.lock().unwrap();
                    if let Some(entry) = cache.get_mut(&command) {
                        entry.response = Arc::from(response);
                        entry.updated = (!entry.invalidated).then(Instant::now);
                        entry.running = None;
                        entry.failed = failed;
                    }
                    trim_cache(&mut cache, &command);
                    let _ = sender.send(true);
                });
                receiver
            };
            (receiver, old)
        };
        if !wait || delayed {
            return Ok(old.to_string());
        }
        if !*completion.borrow()
            && tokio::time::timeout(
                policy::timeout(command) + Duration::from_secs(2),
                completion.changed(),
            )
            .await
            .is_err()
        {
            return Ok(policy::PENDING.into());
        }
        Ok(self
            .cache
            .lock()
            .unwrap()
            .get(command)
            .map(|e| e.response.to_string())
            .unwrap_or_else(|| policy::PENDING.into()))
    }
    pub async fn page(&self, page: &str, force: bool) -> Result<String> {
        let mut responses = Vec::new();
        for command in commands(page) {
            responses.push(self.fetch(command, force).await?)
        }
        Ok(responses.join("\n"))
    }
    /// Cached query result together with the instant the modem answered it.
    pub async fn fetch_stamped(
        &self,
        command: &str,
        force: bool,
    ) -> Result<(String, Option<Instant>)> {
        let response = self.fetch(command, force).await?;
        if response == policy::PENDING {
            return Ok((response, None));
        }
        let updated = self
            .cache
            .lock()
            .unwrap()
            .get(command)
            .and_then(|entry| entry.updated);
        Ok((response, updated))
    }
    pub async fn invalidate(&self) {
        for entry in self.cache.lock().unwrap().values_mut() {
            entry.updated = None;
            entry.invalidated = true;
        }
    }
    pub fn start_refresh(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = this.fetch_wait(DASHBOARD, false, false).await;
            let mut tick = tokio::time::interval(Duration::from_secs(15));
            loop {
                tick.tick().await;
                let commands: Vec<_> = this
                    .cache
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(c, e)| {
                        c.as_str() != DASHBOARD
                            && e.requested.elapsed() < Duration::from_secs(120)
                            && !policy::immediate(c)
                            && !policy::sms(c)
                            && e.running.is_none()
                            && !fresh(c, e)
                    })
                    .map(|(c, _)| c.clone())
                    .collect();
                for command in commands {
                    let _ = this.fetch_wait(&command, false, false).await;
                }
            }
        });
    }
}
pub fn split(command: &str) -> Vec<String> {
    let mut quoted = false;
    let mut start = 0;
    let mut parts = Vec::new();
    for (i, ch) in command.char_indices() {
        if ch == '"' {
            quoted = !quoted
        }
        if ch == ';' && !quoted {
            parts.push(command[start..i].trim());
            start = i + 1
        }
    }
    parts.push(command[start..].trim());
    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(|p| {
            if p.to_ascii_uppercase().starts_with("AT") {
                p.into()
            } else {
                format!("AT{p}")
            }
        })
        .collect()
}
fn terminal(raw: &str) -> bool {
    raw.lines().any(|l| {
        let l = l.trim();
        l == "OK" || l == "ERROR" || l.starts_with("+CME ERROR:") || l.starts_with("+CMS ERROR:")
    })
}

struct Capture(Arc<std::sync::atomic::AtomicBool>);
impl Drop for Capture {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}
struct Port {
    capture: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(unix)]
    _stop: std::os::unix::net::UnixStream,
    #[cfg(unix)]
    path: String,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    #[cfg(unix)]
    tty: Option<std::fs::File>,
    #[cfg(unix)]
    _owner: Option<std::fs::File>,
    disconnected: bool,
}
impl Port {
    #[cfg(unix)]
    fn open(path: &str, sms_notify: Option<Arc<tokio::sync::Notify>>) -> Result<Self> {
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let smd = std::path::Path::new(path)
            .file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with("smd"));
        // A transaction lock alone cannot prevent two persistent readers stealing replies.
        let owner = if smd { Some(reader_lock()?) } else { None };
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .write(!smd)
            .custom_flags(libc::O_NOCTTY | libc::O_CLOEXEC);
        let mut reader = options
            .open(path)
            .with_context(|| format!("open AT device {path}"))?;
        if !smd {
            unsafe {
                let mut term = std::mem::zeroed();
                if libc::tcgetattr(reader.as_raw_fd(), &mut term) == 0 {
                    libc::cfmakeraw(&mut term);
                    libc::cfsetispeed(&mut term, libc::B115200);
                    libc::cfsetospeed(&mut term, libc::B115200);
                    libc::tcsetattr(reader.as_raw_fd(), libc::TCSANOW, &term);
                }
            }
        }
        let tty = if smd { None } else { Some(reader.try_clone()?) };
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let capture = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let active = capture.clone();
        let (stop, stopped) = std::os::unix::net::UnixStream::pair()?;
        std::thread::Builder::new()
            .name("at-reader".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let mut buf = [0u8; 4096];
                let mut line = Vec::with_capacity(128);
                loop {
                    // Wake on port replacement too, even if the reader is idle after a write error.
                    let mut fds = [
                        libc::pollfd {
                            fd: reader.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: stopped.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    // SAFETY: both live file handles and the two-element buffer outlive poll.
                    if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        break;
                    }
                    if fds[1].revents != 0 {
                        break;
                    }
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Some(notify) = &sms_notify {
                                for byte in &buf[..n] {
                                    if *byte == b'\n' {
                                        if line.starts_with(b"+CMTI:") {
                                            notify.notify_one();
                                        }
                                        line.clear();
                                    } else if *byte != b'\r' && line.len() < 512 {
                                        line.push(*byte);
                                    }
                                }
                            }
                            if active.load(std::sync::atomic::Ordering::Acquire)
                                && tx.send(buf[..n].to_vec()).is_err()
                            {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            path: path.into(),
            capture,
            _stop: stop,
            rx,
            tty,
            _owner: owner,
            disconnected: false,
        })
    }
    #[cfg(not(unix))]
    fn open(_: &str, _: Option<Arc<tokio::sync::Notify>>) -> Result<Self> {
        bail!("native AT requires Linux; use --mock on Windows")
    }
    fn checked(&mut self, command: &str) -> Result<String> {
        let raw = self.execute(command, None, Some(Duration::from_secs(10)))?;
        if !crate::parser::ok(&raw) {
            bail!("SMS command rejected ({command}): {raw}")
        }
        Ok(raw)
    }
    fn sms_current_storage(&mut self) -> Result<String> {
        let raw = self.checked("AT+CPMS?")?;
        let value = raw
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("+CPMS:")
                    .and_then(|v| crate::parser::fields(v).first().cloned())
            })
            .context("SMS storage query returned no storage")?;
        if !["ME", "SM", "MT", "SR", "BM"].contains(&value.as_str()) {
            bail!("unsupported SMS storage")
        }
        Ok(value)
    }
    fn sms_in_storage(&mut self, storage: crate::sms::Storage, command: &str) -> Result<String> {
        let previous = self.sms_current_storage()?;
        let result = (|| {
            self.checked(&format!("AT+CPMS=\"{}\"", storage.name()))?;
            let mut raw = String::new();
            for part in split(command) {
                raw.push_str(&self.checked(&part)?);
            }
            Ok(raw)
        })();
        let restored = self.checked(&format!("AT+CPMS=\"{previous}\""));
        match (result, restored) {
            (Ok(raw), Ok(_)) => Ok(raw),
            (Err(error), Ok(_)) => Err(error),
            (_, Err(error)) => Err(error.context("SMS storage restoration failed")),
        }
    }
    fn sms_list(&mut self) -> Result<String> {
        self.checked("AT+CMGF=0")?;
        self.checked("AT+CNMI=2,1,0,0,0")?;
        let supported = self.checked("AT+CPMS=?")?;
        let banks = supported
            .lines()
            .find_map(|line| {
                let part = line.trim().strip_prefix("+CPMS:")?;
                Some(crate::parser::fields(
                    part.split_once('(')?.1.split_once(')')?.0,
                ))
            })
            .context("SMS storage capabilities missing")?;
        let mut raw = String::new();
        for storage in [crate::sms::Storage::ME, crate::sms::Storage::SM] {
            if banks.iter().any(|s| s == storage.name()) {
                let response = self.sms_in_storage(storage, "AT+CMGL=4")?;
                raw.push_str(&format!("+SASTORE: {}\n{response}\n", storage.name()));
            }
        }
        if raw.is_empty() {
            bail!("no supported SMS storage")
        }
        Ok(raw)
    }
    fn drain(&mut self, max: Duration) {
        let deadline = Instant::now() + max;
        while Instant::now() < deadline {
            match self.rx.recv_timeout(Duration::from_millis(30)) {
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.disconnected = true;
                    break;
                }
                Err(_) => break,
            }
        }
    }
    fn write(&mut self, data: &[u8]) -> Result<()> {
        let result = self.write_inner(data);
        if result.is_err() {
            self.disconnected = true;
        }
        result
    }
    fn write_inner(&mut self, data: &[u8]) -> Result<()> {
        #[cfg(unix)]
        {
            if let Some(file) = &mut self.tty {
                file.write_all(data)?;
                return Ok(());
            }
            // Match the O_WRONLY|O_TRUNC open used by shell redirection on SMD.
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&self.path)?;
            file.write_all(data)?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = data;
            bail!("native AT requires Linux")
        }
    }
    fn receive(&mut self, timeout: Duration, prompt: bool) -> Result<String> {
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        let mut error = false;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(remaining) {
                Ok(chunk) => {
                    if out.len() + chunk.len() > 512 * 1024 {
                        bail!("AT response too large")
                    }
                    // Completed lines were already checked; rescan only from the last line start.
                    let start = out.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
                    out.extend(chunk);
                    let tail = String::from_utf8_lossy(&out[start..]);
                    error |= tail.contains("ERROR");
                    if (tail
                        .rsplit_once('\n')
                        .is_some_and(|(complete, _)| terminal(complete))
                        && (!prompt || error))
                        || (prompt && tail.trim_end().ends_with('>'))
                    {
                        return Ok(String::from_utf8_lossy(&out).into_owned());
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.disconnected = true;
                    break;
                }
                Err(_) => break,
            }
        }
        bail!("AT response timed out")
    }
    fn execute(
        &mut self,
        command: &str,
        sms: Option<&str>,
        timeout: Option<Duration>,
    ) -> Result<String> {
        if sms.is_some() {
            let parts = split(command);
            if let Some((send, setup)) = parts.split_last()
                && !setup.is_empty()
            {
                // Keep setup and interactive submission in the same worker transaction.
                for part in setup {
                    let response = self.execute(part, None, timeout)?;
                    if !crate::parser::ok(&response) {
                        bail!("SMS setup rejected ({part}): {response}")
                    }
                }
                return self.execute(send, sms, timeout);
            }
        }
        // Only active transactions use the bounded response queue. URCs are
        // parsed separately even when no command is waiting.
        while self.rx.try_recv().is_ok() {}
        self.capture
            .store(true, std::sync::atomic::Ordering::Release);
        let _capture = Capture(self.capture.clone());
        self.write(format!("{command}\r\n").as_bytes())?;
        let received = self.receive(
            timeout.unwrap_or_else(|| {
                if sms.is_some() {
                    Duration::from_secs(20)
                } else {
                    policy::timeout(command)
                }
            }),
            sms.is_some(),
        );
        let mut response = match received {
            Ok(raw) => raw,
            Err(error) => {
                if sms.is_some() {
                    let _ = self.write(b"\x1b");
                    self.drain(Duration::from_millis(150));
                }
                return Err(error);
            }
        };
        if let Some(pdu) = sms {
            if !response.trim_end().ends_with('>') {
                bail!("SMS request rejected before PDU submission ({command}): {response}")
            }
            self.write(format!("{pdu}\x1a").as_bytes())?;
            response.push_str(&self.receive(Duration::from_secs(60), false)?);
        }
        Ok(response)
    }
}
#[cfg(unix)]
fn reader_lock() -> Result<std::fs::File> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/tmp/simpleadmin-rust-at-reader.lock")?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        bail!(
            "AT reader already active; use the WebUI AT terminal or stop the service before using the standalone AT command"
        )
    }
    Ok(file)
}
#[cfg(unix)]
fn global_lock() -> Result<std::fs::File> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    // Shared legacy lock name prevents concurrent AT writes during upgrades.
    let path = std::env::var("SIMPLEADMIN_AT_LOCK_FILE")
        .unwrap_or_else(|_| "/tmp/simpleadmin-go-at.lock".into());
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let deadline = Instant::now() + Duration::from_secs(125);
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        if Instant::now() >= deadline {
            bail!("AT port busy")
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
#[cfg(not(unix))]
fn global_lock() -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn background_refresh_does_not_extend_page_interest() {
        let at = At::start(true, vec![]).unwrap();
        let command = "AT+CGMM";
        at.fetch(command, false).await.unwrap();
        let old = Instant::now() - Duration::from_secs(121);
        at.cache.lock().unwrap().get_mut(command).unwrap().requested = old;
        at.fetch_wait(command, false, false).await.unwrap();
        assert_eq!(at.cache.lock().unwrap()[command].requested, old);
        at.fetch(command, false).await.unwrap();
        assert!(at.cache.lock().unwrap()[command].requested.elapsed() < Duration::from_secs(1));
    }
    #[test]
    fn only_known_queries_are_refreshed_and_cache_bytes_are_bounded() {
        assert!(cacheable(DASHBOARD));
        assert!(cacheable(AMBR_QNWCFG) && cacheable(AMBR_C5GQOS));
        assert!(!cacheable(r#"AT+QNWCFG="nr5g_ambr",1"#));
        assert!(cacheable(SIGNAL));
        assert!(cacheable(SMS_LIST));
        assert!(cacheable("AT+QNWPREFCFG=\"nr5g_band\""));
        assert!(!cacheable("AT+QUIMSLOT=2"));
        assert!(!cacheable("AT+CSQ;+QCFG=\"unknown\",1"));
        let mut cache = HashMap::new();
        for i in 0..4 {
            cache.insert(
                i.to_string(),
                Entry {
                    requested: Instant::now(),
                    updated: Some(Instant::now()),
                    response: Arc::from("x".repeat(512 * 1024)),
                    running: None,
                    invalidated: false,
                    failed: false,
                },
            );
            trim_cache(&mut cache, &i.to_string());
        }
        assert!(cache.values().map(|e| e.response.len()).sum::<usize>() <= CACHE_BYTES);
        assert!(cache.contains_key("3"));
    }
    #[test]
    fn failed_queries_are_retried_instead_of_cached_for_their_max_age() {
        let entry = |failed, age| Entry {
            requested: Instant::now(),
            updated: Some(Instant::now() - age),
            response: Arc::from("ERROR: AT response timed out"),
            running: None,
            invalidated: false,
            failed,
        };
        // The identity query is cached for 10 minutes once it answered.
        let age = Duration::from_secs(5);
        assert!(fresh(DEVICE_IDENTITY, &entry(false, age)));
        assert!(!fresh(DEVICE_IDENTITY, &entry(true, age)));
        assert!(fresh(DEVICE_IDENTITY, &entry(true, Duration::ZERO)));
    }
    #[test]
    fn device_identity_does_not_depend_on_the_sim() {
        let device = commands("device");
        assert_eq!(device[0], DEVICE_IDENTITY);
        for part in split(DEVICE_IDENTITY) {
            assert!(
                ["AT+CGMI", "AT+CGSN", "AT+QGMR"].contains(&part.as_str()),
                "{part}"
            );
        }
        assert!(
            device
                .iter()
                .all(|c| !c.contains("+CGSN") || *c == DEVICE_IDENTITY)
        );
    }
    #[test]
    #[cfg(unix)]
    fn pty_sms_storage_restore_on_read_and_delete_failure() {
        use std::os::fd::FromRawFd;
        let (mut master, mut slave) = (0, 0);
        let mut name = [0 as libc::c_char; 128];
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    name.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0
        );
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_str()
            .unwrap();
        let mut master = unsafe { std::fs::File::from_raw_fd(master) };
        let _slave = unsafe { std::fs::File::from_raw_fd(slave) };
        let notify = Arc::new(tokio::sync::Notify::new());
        let mut port = Port::open(path, Some(notify.clone())).unwrap();
        let modem = std::thread::spawn(move || {
            let ok = "\r\nOK\r\n";
            let current = "\r\n+CPMS: \"MT\",0,100,\"ME\",0,100,\"SM\",0,100\r\nOK\r\n";
            for fail in [false, true] {
                for (command, response) in [
                    ("AT+CMGF=0", ok),
                    ("AT+CNMI=2,1,0,0,0", ok),
                    (
                        "AT+CPMS=?",
                        "\r\n+CPMS: (\"ME\",\"SM\",\"MT\"),(\"ME\",\"SM\"),(\"SM\")\r\nOK\r\n",
                    ),
                    ("AT+CPMS?", current),
                    ("AT+CPMS=\"ME\"", ok),
                    (
                        "AT+CMGL=4",
                        "\r\n+CMGL: 1,\"REC READ\",\"10086\",,\"26/09/08,12:00:00+32\"\r\nME message\r\nOK\r\n",
                    ),
                    ("AT+CPMS=\"MT\"", ok),
                    ("AT+CPMS?", current),
                    ("AT+CPMS=\"SM\"", ok),
                    (
                        "AT+CMGL=4",
                        if fail {
                            "\r\n+CMS ERROR: 500\r\n"
                        } else {
                            "\r\n+CMGL: 1,\"REC READ\",\"10086\",,\"26/09/08,12:00:00+32\"\r\nSM message\r\nOK\r\n"
                        },
                    ),
                    ("AT+CPMS=\"MT\"", ok),
                ] {
                    let expected = format!("{command}\r\n");
                    let mut actual = vec![0; expected.len()];
                    master.read_exact(&mut actual).unwrap();
                    assert_eq!(actual, expected.as_bytes());
                    master.write_all(response.as_bytes()).unwrap();
                }
            }
            for (command, response) in [
                ("AT+CPMS?", current),
                ("AT+CPMS=\"SM\"", ok),
                ("AT+CMGD=7", "\r\n+CMS ERROR: 500\r\n"),
                ("AT+CPMS=\"MT\"", ok),
            ] {
                let expected = format!("{command}\r\n");
                let mut actual = vec![0; expected.len()];
                master.read_exact(&mut actual).unwrap();
                assert_eq!(actual, expected.as_bytes());
                master.write_all(response.as_bytes()).unwrap();
            }
            master.write_all(b"\r\n+CM").unwrap();
            std::thread::sleep(Duration::from_millis(10));
            master.write_all(b"TI: \"SM\",8\r\n").unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        let snapshot = port.sms_list().unwrap();
        let entries = crate::sms::received(&snapshot);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["text"], "ME message");
        assert_eq!(entries[1]["storage"], "SM");
        assert!(port.sms_list().is_err());
        assert!(
            port.sms_in_storage(crate::sms::Storage::SM, "AT+CMGD=7")
                .is_err()
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), notify.notified())
                .await
                .unwrap();
        });
        modem.join().unwrap();
    }
    #[test]
    #[cfg(unix)]
    fn pty_preserves_grouped_commands_and_sms_prompt() {
        use std::os::fd::FromRawFd;
        let (mut master, mut slave) = (0, 0);
        let mut name = [0 as libc::c_char; 128];
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    name.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0
        );
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_str()
            .unwrap()
            .to_owned();
        let mut master = unsafe { std::fs::File::from_raw_fd(master) };
        let _slave = unsafe { std::fs::File::from_raw_fd(slave) };
        let mut port = Port::open(&path, None).unwrap();
        let modem = std::thread::spawn(move || {
            fn read_until(file: &mut std::fs::File, end: u8) -> Vec<u8> {
                let mut data = Vec::new();
                loop {
                    let mut byte = [0];
                    file.read_exact(&mut byte).unwrap();
                    data.push(byte[0]);
                    if byte[0] == end {
                        return data;
                    }
                }
            }
            assert_eq!(read_until(&mut master, b'\n'), b"AT+CGMM;+CSQ\r\n");
            master.write_all(b"\r\n+QSPN: \"TOKYO\"\r\n").unwrap();
            std::thread::sleep(Duration::from_millis(20));
            master
                .write_all(b"RM520N-EU\r\n+CSQ: 20,99\r\nOK\r\n")
                .unwrap();
            assert_eq!(read_until(&mut master, b'\n'), b"AT+CMGF=0\r\n");
            master.write_all(b"\r\n+CMS ERROR: 302\r\n").unwrap();
            // Rejected setup must not submit CMGS or a PDU.
            assert_eq!(read_until(&mut master, b'\n'), b"AT+CMGF=0\r\n");
            master.write_all(b"\r\nOK\r\n").unwrap();
            assert_eq!(read_until(&mut master, b'\n'), b"AT+CMGS=3\r\n");
            master.write_all(b"\r\n+CMS ERROR: 302\r\n").unwrap();
            // Rejected CMGS must not submit a PDU or retry the request.
            assert_eq!(read_until(&mut master, b'\n'), b"AT+CMGF=0\r\n");
            master.write_all(b"\r\nOK\r\n").unwrap();
            assert_eq!(read_until(&mut master, b'\n'), b"AT+CMGS=3\r\n");
            std::thread::sleep(Duration::from_millis(20));
            master.write_all(b"> ").unwrap();
            assert_eq!(read_until(&mut master, 26), b"001122\x1a");
            master.write_all(b"\r\n+CMGS: 1\r\nOK\r\n").unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        let response = port.execute("AT+CGMM;+CSQ", None, None).unwrap();
        assert!(response.contains("+CSQ: 20,99"));
        let error = port
            .execute("AT+CMGF=0;+CMGS=3", Some("001122"), None)
            .unwrap_err();
        assert!(error.to_string().contains("SMS setup rejected (AT+CMGF=0)"));
        let error = port
            .execute("AT+CMGF=0;+CMGS=3", Some("001122"), None)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("before PDU submission (AT+CMGS=3)")
        );
        let response = port
            .execute("AT+CMGF=0;+CMGS=3", Some("001122"), None)
            .unwrap();
        assert!(response.contains("+CMGS: 1"));
        modem.join().unwrap();
    }
    #[tokio::test]
    async fn concurrent_readers_share_cache() {
        let at = At::start(true, vec![]).unwrap();
        let (a, b) = tokio::join!(at.fetch(DASHBOARD, true), at.fetch(DASHBOARD, true));
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(at.cache.lock().unwrap().len(), 1);
    }
    #[test]
    fn split_quoted_commands() {
        assert_eq!(
            split("AT+CGDCONT=1,\"IP\",\"a;b\";+CFUN=1"),
            ["AT+CGDCONT=1,\"IP\",\"a;b\"", "AT+CFUN=1"]
        );
    }
    #[test]
    fn final_line_only() {
        assert!(!terminal("+QSPN: \"TOKYO\""));
        assert!(terminal("\r\nOK\r\n"));
    }
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
async fn idle_urcs_do_not_block_notifications_and_write_failure_reopens_port() {
    use std::os::fd::FromRawFd;
    let (mut master, mut slave) = (0, 0);
    let mut name = [0 as libc::c_char; 128];
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                name.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
        .to_str()
        .unwrap();
    let mut master = unsafe { std::fs::File::from_raw_fd(master) };
    let _slave = unsafe { std::fs::File::from_raw_fd(slave) };
    let notify = Arc::new(tokio::sync::Notify::new());
    let mut port = Port::open(path, Some(notify.clone())).unwrap();
    for _ in 0..24 {
        master.write_all(b"+CREG: 1\r\n").unwrap();
        std::thread::sleep(Duration::from_millis(9));
    }
    master.write_all(b"+CMTI: \"ME\",1\r\n").unwrap();
    tokio::time::timeout(Duration::from_millis(500), notify.notified())
        .await
        .unwrap();
    drop(master);
    assert!(port.write(b"AT\r\n").is_err());
    assert!(port.disconnected);
}
