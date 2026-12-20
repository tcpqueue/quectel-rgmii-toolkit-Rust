//! Runs the bundled adb client without console windows and streams its output line by line.

use anyhow::{Context, Result, bail};
use regex::Regex;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{LazyLock, mpsc},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Device {
    pub serial: String,
    pub state: String,
    pub model: String,
}
impl Device {
    pub fn ready(&self) -> bool {
        self.state == "device"
    }
}

static DEVICE_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\S+)\s+(device|unauthorized|offline)(?:\s|$)").unwrap());
static MODEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bmodel:(\S+)").unwrap());
/// Parses `adb devices -l`.
pub fn parse_devices(output: &str) -> Vec<Device> {
    output
        .lines()
        .filter_map(|line| {
            let caps = DEVICE_LINE.captures(line.trim())?;
            Some(Device {
                serial: caps[1].to_owned(),
                state: caps[2].to_owned(),
                model: MODEL
                    .captures(line)
                    .map(|m| m[1].replace('_', " "))
                    .unwrap_or_default(),
            })
        })
        .collect()
}

pub struct Output {
    pub code: i32,
    pub lines: Vec<String>,
}
impl Output {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
    pub fn text(&self) -> String {
        self.lines.join("\n")
    }
}

#[derive(Clone)]
pub struct Adb {
    pub path: PathBuf,
    pub serial: Option<String>,
}
impl Adb {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            serial: None,
        }
    }
    pub fn with_serial(&self, serial: &str) -> Self {
        Self {
            path: self.path.clone(),
            serial: Some(serial.to_owned()),
        }
    }
    /// Runs one adb command. Output lines are passed to `line` as they arrive (stdout and
    /// stderr interleaved), so long installs show progress before the process exits.
    pub fn run(
        &self,
        args: &[&str],
        stdin: Option<&[u8]>,
        timeout: Duration,
        line: &mut dyn FnMut(&str),
    ) -> Result<Output> {
        let mut command = Command::new(&self.path);
        if let Some(serial) = &self.serial {
            command.args(["-s", serial]);
        }
        command
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = self.path.parent() {
            command.current_dir(dir);
        }
        hide_window(&mut command);
        let mut child = command
            .spawn()
            .with_context(|| format!("无法运行 {}", self.path.display()))?;
        const LIMIT: usize = 1 << 20;
        let deadline = Instant::now() + timeout;
        let (sender, receiver) = mpsc::sync_channel::<(usize, String)>(32);
        for (index, stream) in [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ]
        .into_iter()
        .flatten()
        .enumerate()
        {
            let sender = sender.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut buffer = Vec::new();
                while matches!(reader.by_ref().take(16*1024).read_until(b'\n',&mut buffer), Ok(n) if n>0)
                {
                    let text = String::from_utf8_lossy(&buffer);
                    if sender
                        .send((index, text.trim_end_matches(['\r', '\n']).to_owned()))
                        .is_err()
                    {
                        break;
                    }
                    buffer.clear();
                }
            });
        }
        drop(sender);
        if let Some(data) = stdin {
            let mut input = child.stdin.take().context("adb stdin unavailable")?;
            if let Err(e) = input.write_all(data) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
        }
        let mut lines = Vec::new();
        let mut collected = [0usize; 2];
        let mut exited = None;
        // Drain both pipes with the same deadline, including after the child exits.
        // A disconnected channel returns immediately; sleep explicitly in that case.
        let code = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = child.kill();
                let _ = child.wait();
                bail!("ADB 操作超时，请检查 USB 连接后重试。")
            }
            let wait = remaining.min(Duration::from_millis(50));
            match receiver.recv_timeout(wait) {
                Ok((index, mut text)) => {
                    if collected[index] < LIMIT && lines.len() < 16384 {
                        let mut end = text.len().min(LIMIT - collected[index]);
                        while !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        text.truncate(end);
                        collected[index] += text.len() + 1;
                        line(&text);
                        if index == 0 {
                            lines.push(text);
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // A background adb server can keep an inherited pipe open.
                    if let Some(status) = child.try_wait()? {
                        let since = exited.get_or_insert_with(Instant::now);
                        if since.elapsed() >= Duration::from_millis(250) {
                            break status.code().unwrap_or(-1);
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if let Some(status) = child.try_wait()? {
                        break status.code().unwrap_or(-1);
                    }
                    std::thread::sleep(wait);
                }
            }
        };
        Ok(Output { code, lines })
    }
    pub fn quiet(&self, args: &[&str], timeout: Duration) -> Result<Output> {
        self.run(args, None, timeout, &mut |_| {})
    }
    pub fn devices(&self) -> Result<Vec<Device>> {
        let output = Self::new(&self.path).quiet(&["devices", "-l"], Duration::from_secs(10))?;
        if !output.ok() {
            bail!("设备检测失败或超时。请检查 USB 和 ADB 驱动，再点击刷新。")
        }
        Ok(parse_devices(&output.text()))
    }
}

#[cfg(windows)]
pub fn hide_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}
#[cfg(not(windows))]
pub fn hide_window(_: &mut Command) {}

/// adb.exe next to the extracted payload, or `adb` from PATH on development hosts.
pub fn locate(root: &Path) -> PathBuf {
    let bundled = root.join(if cfg!(windows) { "adb.exe" } else { "adb" });
    if bundled.is_file() {
        bundled
    } else {
        PathBuf::from("adb")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_devices_with_models_and_states() {
        let devices = parse_devices(
            "List of devices attached\nabc device usb:1-1 product:x model:RM520N_EU device:y\nbad unauthorized\noff offline\n\n* daemon started *\n",
        );
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].model, "RM520N EU");
        assert!(devices[0].ready());
        assert_eq!(devices[1].state, "unauthorized");
        assert!(!devices[2].ready());
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn child_output_cannot_bypass_deadlines_or_result_limits() {
    let sh = Adb::new("/bin/sh");
    let out = sh.quiet(
        &[
            "-c",
            "for i in $(seq 1 25); do echo progress; sleep 0.02; done",
        ],
        Duration::from_millis(150),
    );
    assert!(out.is_err());
    let out = sh
        .quiet(&["-c", "head -c 2097152 /dev/zero"], Duration::from_secs(4))
        .unwrap();
    assert!(out.lines.iter().map(String::len).sum::<usize>() <= 1 << 20);
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn closed_pipes_do_not_spin_while_waiting_for_exit() {
    let ticks = || {
        let data = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
        data.rsplit_once(") ")
            .unwrap()
            .1
            .split_whitespace()
            .skip(11)
            .take(2)
            .map(|s| s.parse::<u64>().unwrap())
            .sum::<u64>()
    };
    let hz = String::from_utf8(
        Command::new("getconf")
            .arg("CLK_TCK")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .parse::<u64>()
    .unwrap();
    let start = ticks();
    let output = Adb::new("/bin/sh")
        .quiet(&["-c", "exec 1>&- 2>&-; sleep 0.5"], Duration::from_secs(3))
        .unwrap();
    assert_eq!(output.code, 0);
    assert!(ticks() - start < hz / 5);
}
