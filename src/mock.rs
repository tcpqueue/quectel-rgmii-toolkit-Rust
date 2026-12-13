use crate::{
    actions::Params,
    at::{At, DASHBOARD},
    parser,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
pub fn kind(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "at" | "all" | "full" | "dashboard" | "at-test" | "at_test_payload" => Some("dashboard"),
        "qca" | "qcainfo" | "qca-test" | "qcainfo-test" | "qcainfo_test_payload" => Some("qcainfo"),
        "qeng" | "qeng-test" | "qeng_test_payload" => Some("qeng"),
        "sms" => Some("sms"),
        "scan_delay" | "scan-delay" => Some("scan_delay_ms"),
        _ => None,
    }
}
/// `freq_lock` is the NR frequency lock of this simulated module (empty when unlocked).
pub fn response(
    command: &str,
    fixtures: &HashMap<String, String>,
    overrides: &HashMap<String, String>,
    freq_lock: &mut String,
) -> String {
    // Real cell scans hold the AT port for up to two minutes; previews can reproduce that.
    if command.to_ascii_uppercase().contains("+QSCAN")
        && let Some(ms) = overrides
            .get("scan_delay_ms")
            .and_then(|v| v.parse::<u64>().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(ms.min(130000)));
    }
    if let Some(raw) = overrides.get(command) {
        return envelope(command, raw);
    }
    if command == r#"AT+QMAP="WWAN""# {
        return envelope(command, r#"+QMAP: "WWAN",1,0,"IPV4","0.0.0.0""#);
    }
    // The NR frequency lock keeps its value, so previews can lock, read back and unlock.
    if command == crate::freq_lock::QUERY {
        let value = if freq_lock.is_empty() {
            "0"
        } else {
            freq_lock.as_str()
        };
        return envelope(command, &format!("+QNWCFG: \"nr5g_earfcn_lock\",{value}"));
    }
    if let Some(value) = command.strip_prefix("AT+QNWCFG=\"nr5g_earfcn_lock\",") {
        if value == "0" && freq_lock.is_empty() {
            return envelope(command, "ERROR");
        }
        *freq_lock = if value == "0" {
            String::new()
        } else {
            value.into()
        };
        return envelope(command, "OK");
    }
    let source = if command == crate::at::SIGNAL {
        DASHBOARD
    } else {
        command
    };
    let mut value = fixtures.get(source).cloned().unwrap_or_else(|| {
        if command.contains("+CMGS=") {
            "\r\n+CMGS: 1\r\nOK\r\n".into()
        } else {
            "\r\nOK\r\n".into()
        }
    });
    if source == crate::at::SMS_LIST
        && let Some(sms) = overrides.get("sms")
    {
        // sms_list synthesizes a storage tag before the modem response.
        if sms.starts_with("+SASTORE:") {
            return sms.clone();
        }
        return envelope(command, sms);
    }
    if let Some(dashboard) = overrides.get("dashboard").filter(|s| !s.is_empty())
        && source == DASHBOARD
    {
        return envelope(command, dashboard);
    }
    for (kind, prefix) in [("qcainfo", "+QCAINFO:"), ("qeng", "+QENG:")] {
        if let Some(payload) = overrides.get(kind).filter(|s| !s.is_empty())
            && (source == DASHBOARD
                || command
                    .to_ascii_uppercase()
                    .contains(prefix.trim_end_matches(':')))
        {
            let mut inserted = false;
            let mut lines = Vec::new();
            for line in value.lines() {
                if line.trim().to_ascii_uppercase().starts_with(prefix) {
                    if !inserted {
                        lines.push(payload.as_str());
                        inserted = true;
                    }
                    continue;
                }
                if !inserted && line.trim() == "OK" {
                    lines.push(payload);
                    inserted = true;
                }
                lines.push(line)
            }
            if !inserted {
                lines.push(payload)
            }
            value = lines.join("\n");
        }
    }
    if source == DASHBOARD {
        static START: std::sync::LazyLock<std::time::Instant> =
            std::sync::LazyLock::new(std::time::Instant::now);
        let seconds = START.elapsed().as_secs_f64();
        let rx = 536870912.0 + 2097152.0 * seconds + 8388608.0 * (1.0 - (seconds / 12.0).cos());
        let tx = 67108864.0 + 262144.0 * seconds + 1048576.0 * (1.0 - (seconds / 10.0).cos());
        value = value
            .lines()
            .map(|line| {
                if line.trim().starts_with("+QGDNRCNT:") {
                    format!("+QGDNRCNT: {},{}", tx as u64, rx as u64)
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    envelope(command, &value)
}
fn envelope(command: &str, raw: &str) -> String {
    let mut raw = raw
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_owned();
    if !raw.to_ascii_uppercase().starts_with("AT") {
        raw = format!("{command}\n{raw}")
    }
    if !raw.lines().any(|l| l.trim() == "OK" || l.contains("ERROR")) {
        raw.push_str("\nOK")
    }
    raw.replace('\n', "\r\n") + "\r\n"
}
pub async fn handle(at: &At, p: &Params) -> Result<Value> {
    if !at.mock {
        bail!("mock mode only")
    }
    let action = p.get("action");
    match action {
        "set" | "save" => {
            let key = kind(p.get("kind"))
                .ok_or_else(|| anyhow::anyhow!("unknown mock AT payload kind"))?;
            at.overrides.lock().unwrap().insert(
                key.into(),
                p.get("payload")
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .trim()
                    .into(),
            );
        }
        "clear" | "reset" => {
            let mut map = at.overrides.lock().unwrap();
            if p.get("kind").is_empty() {
                map.clear()
            } else {
                let key = kind(p.get("kind"))
                    .ok_or_else(|| anyhow::anyhow!("unknown mock AT payload kind"))?;
                map.remove(key);
            }
        }
        "" | "show" | "status" | "parse" | "help" => {}
        _ => bail!("unsupported mock AT action"),
    }
    at.invalidate().await;
    let mut status = json!({});
    {
        let map = at.overrides.lock().unwrap();
        for key in ["dashboard", "qcainfo", "qeng", "sms"] {
            status[key] = json!(if map.get(key).is_some_and(|v| !v.is_empty()) {
                "manual"
            } else {
                "default"
            })
        }
    }
    let mut result = if action == "parse" {
        let raw = at.run(DASHBOARD).await?;
        let mut result = parser::dashboard(&raw);
        if p.flag("debug", false) {
            result["raw"] = json!(raw)
        }
        result
    } else {
        json!({})
    };
    result["ok"] = json!(true);
    result["status"] = status;
    if action == "set" || action == "save" {
        result["kind"] = json!(kind(p.get("kind")).unwrap())
    }
    if action == "help" {
        result["commands"] = json!([
            "SimpleAdmin.MockAT.at(`AT response`)",
            "SimpleAdmin.MockAT.qca(`QCAINFO response`)",
            "SimpleAdmin.MockAT.qeng(`QENG response`)",
            "SimpleAdmin.MockAT.parse()",
            "SimpleAdmin.MockAT.show()",
            "SimpleAdmin.MockAT.clear()"
        ])
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_traffic_preserves_download_and_upload_direction() {
        let fixtures =
            serde_json::from_str(include_str!("../tests/fixtures/mock-at.json")).unwrap();
        let raw = response(DASHBOARD, &fixtures, &HashMap::new(), &mut String::new());
        let data = parser::dashboard(&raw);
        let received = data["nr_rx_bytes"].as_u64().unwrap();
        let sent = data["nr_tx_bytes"].as_u64().unwrap();
        assert!(received >= 536_870_912);
        assert!(sent >= 67_108_864);
        assert!(received > sent);
    }
}
