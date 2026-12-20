use crate::{
    Config,
    actions::{self, Params},
    at::At,
    auth::{self, Auth},
    forwarding::{Forwarder, Settings as ForwardingSettings},
    parser,
    persistence::Store,
    sms,
    system::{self, Metrics},
    telemetry::Monitor,
};
use anyhow::{Result, bail};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{
        ConnectInfo, FromRequestParts, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::SinkExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tower_http::services::ServeDir;
#[cfg(test)]
#[path = "../tests/http/mod.rs"]
mod tests;

/// Requests one WebSocket may run at the same time; extra requests are answered with 429.
const WS_CONCURRENCY: usize = 8;

pub struct App {
    pub config: Config,
    pub at: At,
    pub auth: Auth,
    pub store: Arc<Store>,
    pub monitor: Arc<Monitor>,
    pub forwarding: Arc<Forwarder>,
    metrics: Metrics,
    pub sockets: Arc<tokio::sync::Semaphore>,
    pub consoles: Arc<tokio::sync::Semaphore>,
    ttl_lock: tokio::sync::Mutex<()>,
    pub webui: crate::webui::ListenerState,
    nr_lock: Arc<tokio::sync::Mutex<()>>,
    pub cell_lock: Arc<crate::cell_lock::CellLock>,
    pub ota: Arc<crate::ota::Ota>,
    pub events: Arc<crate::events::Events>,
    pub band_guard: Arc<crate::band_guard::BandGuard>,
    pub watchdog: Arc<crate::watchdog::Watchdog>,
    pub freq_lock: Arc<crate::freq_lock::FreqLock>,
    pub scans: Arc<crate::scan::Scans>,
}
pub fn json_response(status: u16, value: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(value)).into_response()
}
pub fn error(status: u16, message: impl ToString) -> Response {
    json_response(status, json!({"ok":false,"error":message.to_string()}))
}
/// 429 response for clients locked out by repeated password failures.
pub fn throttled(wait: Duration) -> Response {
    let seconds = wait.as_secs().max(1);
    let mut response = error(
        429,
        format!("too many failed attempts; retry in {seconds} seconds"),
    );
    response
        .headers_mut()
        .insert("retry-after", seconds.to_string().parse().unwrap());
    response
}
fn text_response(value: impl Into<String>) -> Response {
    value.into().into_response()
}
fn redirect(path: &str) -> Response {
    axum::response::Redirect::to(path).into_response()
}
pub fn cookie(headers: &HeaderMap) -> String {
    headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .find_map(|c| c.trim().strip_prefix(&format!("{}=", auth::COOKIE)))
        .unwrap_or("")
        .to_owned()
}
fn set_cookie(response: &mut Response, token: &str, secure: bool) {
    // Strict keeps the session out of every cross-site navigation, not only subresource requests.
    let value = format!(
        "{}={}; Path=/; Max-Age={}; HttpOnly; SameSite=Strict{}",
        auth::COOKIE,
        token,
        if token.is_empty() { 0 } else { 86400 },
        if secure { "; Secure" } else { "" }
    );
    response
        .headers_mut()
        .insert("set-cookie", value.parse().unwrap());
}
pub fn origin_allowed(headers: &HeaderMap, secure: bool) -> bool {
    let origin = headers
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let scheme = if secure { "https://" } else { "http://" };
    let Some(origin) = origin.strip_prefix(scheme) else {
        return false;
    };
    let normalize = |value: &str| {
        let lower = value.to_ascii_lowercase();
        lower
            .strip_suffix(if secure { ":443" } else { ":80" })
            .unwrap_or(&lower)
            .to_owned()
    };
    !host.is_empty() && normalize(origin) == normalize(host)
}
/// Browsers label every request with its initiator; API calls must come from this site's own pages.
fn fetch_site_allowed(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|site| matches!(site, "same-origin" | "none"))
}
/// Client address recorded by the connection loop, used for login backoff.
pub struct Peer(pub Option<IpAddr>);
impl<S: Send + Sync> FromRequestParts<S> for Peer {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(peer(&parts.extensions)))
    }
}
fn peer(extensions: &axum::http::Extensions) -> Option<IpAddr> {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip())
}
impl App {
    pub fn new(config: Config) -> Result<Arc<Self>> {
        if !config.static_dir.join("index.html").is_file() {
            bail!("index.html missing from static directory")
        }
        let store = Arc::new(Store::new(config.mock));
        let auth = Auth::new(config.auth_file.clone(), &store, config.mock)?;
        let at = At::start(config.mock, config.devices())?;
        let events = Arc::new(crate::events::Events::default());
        let monitor = Monitor::new(
            config.auth_file.with_file_name("monitor.json"),
            config.mock,
            store.clone(),
            events.clone(),
        );
        let watchdog = crate::watchdog::Watchdog::new(
            config.auth_file.with_file_name("watchdog.json"),
            config.mock,
            store.clone(),
        );
        let forwarding = Arc::new(Forwarder::new(
            config.auth_file.with_file_name("forwarding.json"),
            store.clone(),
        ));
        let cell_lock = Arc::new(crate::cell_lock::CellLock::new(
            config.auth_file.with_file_name("cell-lock.json"),
            store.clone(),
        ));
        let freq_lock = crate::freq_lock::FreqLock::new(
            config.auth_file.with_file_name("freq-lock.json"),
            store.clone(),
            config.mock,
            watchdog.radio_lock.clone(),
        );
        // Validate the private directory at OTA access time. A stale directory must not stop monitoring.
        let ota_work = if config.mock {
            config.auth_file.with_file_name("ota-work")
        } else {
            std::path::PathBuf::from(crate::ota::WORKSPACE)
        };
        let ota = crate::ota::Ota::new(
            config.auth_file.with_file_name("ota-settings.json"),
            ota_work,
            config.mock,
            store.clone(),
        );
        Ok(Arc::new(Self {
            config,
            at,
            auth,
            store,
            monitor,
            forwarding,
            metrics: Metrics::default(),
            sockets: Arc::new(tokio::sync::Semaphore::new(8)),
            consoles: Arc::new(tokio::sync::Semaphore::new(2)),
            ttl_lock: tokio::sync::Mutex::new(()),
            webui: crate::webui::ListenerState::default(),
            nr_lock: watchdog.radio_lock.clone(),
            cell_lock,
            ota,
            events,
            band_guard: Default::default(),
            watchdog,
            freq_lock,
            scans: Default::default(),
        }))
    }
    pub fn start(self: &Arc<Self>) {
        self.at.start_refresh();
        // Previews keep the copy beside their other state instead of the host's /tmp.
        self.at.log.start_writer(if self.config.mock {
            self.config.auth_file.with_file_name("at-queue.json")
        } else {
            crate::at_log::FILE.into()
        });
        self.monitor.start(self.at.clone());
        self.forwarding.start(self.at.clone(), &self.events);
        self.cell_lock.start(self.at.clone(), self.nr_lock.clone());
        self.freq_lock
            .start(self.at.clone(), self.events.clone(), self.cell_lock.clone());
        self.ota.start();
        self.watchdog
            .start(self.at.clone(), self.monitor.clone(), self.events.clone());
        let app = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            loop {
                tick.tick().await;
                app.auth.prune()
            }
        });
    }
    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/api/ws", get(websocket))
            .route("/api/console/ws", get(console_socket))
            .route(
                "/console",
                get(|| async { axum::response::Html(include_str!("console.html")) }),
            )
            .route(
                "/console/",
                get(|| async { axum::response::Html(include_str!("console.html")) }),
            )
            .fallback(dispatch)
            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024))
            .layer(middleware::from_fn_with_state(self.clone(), gate))
            .with_state(self.clone())
    }
}
async fn gate(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let api = path.starts_with("/api/") || path.starts_with("/cgi-bin/");
    let public = matches!(
        path,
        "/login.html"
            | "/logout.html"
            | "/js/locales.js"
            | "/css/app.css"
            | "/favicon.ico"
            | "/api/login"
            | "/api/logout"
            | "/api/module_model"
    );
    if api && !fetch_site_allowed(request.headers()) {
        return error(403, "cross-site request forbidden");
    }
    if !public && !app.auth.valid(&cookie(request.headers()), true) {
        return if api {
            error(401, "login required")
        } else {
            redirect("/login.html")
        };
    }
    if let Some(origin) = request.headers().get("origin")
        && !origin.is_empty()
        && !origin_allowed(request.headers(), !app.config.no_tls)
    {
        return error(403, "origin forbidden");
    }
    let vendor = matches!(path, "/js/monitor-vendor.js" | "/js/vue.global.prod.js")
        && request.uri().query().is_some_and(|q| q.starts_with("v="));
    let mut response = next.run(request).await;
    let cache = if vendor && response.status().is_success() {
        "private, max-age=3600"
    } else {
        "no-store"
    };
    response
        .headers_mut()
        .insert("cache-control", cache.parse().unwrap());
    response
        .headers_mut()
        .insert("x-content-type-options", "nosniff".parse().unwrap());
    response
        .headers_mut()
        .insert("x-frame-options", "SAMEORIGIN".parse().unwrap());
    response
}
async fn dispatch(State(app): State<Arc<App>>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or("").to_owned();
    let method = request.method().as_str().to_owned();
    let token = cookie(request.headers());
    let peer = peer(request.extensions());
    if path == "/logout.html" || (path == "/api/logout" && method == "GET") {
        // Navigation logout only clears this browser; it cannot revoke a session cross-site.
        let mut response = redirect("/login.html");
        if fetch_site_allowed(request.headers()) {
            app.auth.revoke(&token);
        }
        set_cookie(&mut response, "", !app.config.no_tls);
        return response;
    }
    if path == "/api/logout" {
        if method != "POST" {
            return error(405, "method not allowed");
        }
        app.auth.revoke(&token);
        let mut response = json_response(200, json!({"ok":true,"redirect":"/login.html"}));
        set_cookie(&mut response, "", !app.config.no_tls);
        return response;
    }
    if path == "/login.html" && app.auth.valid(&token, false) {
        return redirect("/");
    }
    if !path.starts_with("/api/") && !path.starts_with("/cgi-bin/") {
        if method != "GET" && method != "HEAD" {
            return error(405, "method not allowed");
        }
        use tower::ServiceExt;
        return match ServeDir::new(&app.config.static_dir).oneshot(request).await {
            Ok(response) => response.map(Body::new),
            Err(_) => error(500, "static file error"),
        };
    }
    if request
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|n| n > 64 * 1024)
    {
        return error(413, "request too large");
    }
    let body = match tokio::time::timeout(
        Duration::from_secs(5),
        to_bytes(request.into_body(), 64 * 1024),
    )
    .await
    {
        Ok(Ok(b)) => b,
        Ok(Err(_)) => return error(413, "request too large"),
        Err(_) => return error(408, "request body timeout"),
    };
    let body = match std::str::from_utf8(&body) {
        Ok(s) => s,
        Err(_) => return error(400, "invalid request encoding"),
    };
    let uri = if let Some(rest) = path.strip_prefix("/cgi-bin/") {
        format!("/api/{rest}")
    } else {
        path
    };
    api(&app, &method, &uri, &query, body, &token, peer).await
}
/// Methods each endpoint accepts. Only side-effect-free reads may use GET, so a link or a
/// cross-site navigation can never change the device even if a session cookie were sent.
fn method_allowed(path: &str, action: &str, method: &str) -> bool {
    let read = match path {
        // Snapshots that are only ever read.
        "/api/telemetry" | "/api/webui_settings" | "/api/ota" => return method == "GET",
        "/api/forwarding"
        | "/api/module_model"
        | "/api/dashboard_data"
        | "/api/get_ping"
        | "/api/get_uptime"
        | "/api/get_ttl_status"
        | "/api/get_language"
        | "/api/get_sms" => true,
        "/api/device_info_data" => matches!(action, "" | "get"),
        "/api/network_data" => {
            matches!(
                action,
                "" | "settings"
                    | "cell_lock_status"
                    | "model"
                    | "bands"
                    | "pdp"
                    | "neighbours"
                    | "events"
                    | "band_guard"
                    | "mbn"
                    | "watchdog"
                    | "scan_status"
                    | "freq_lock"
            )
        }
        "/api/settings_data" => matches!(action, "" | "status" | "at_queue"),
        "/api/sms_data" => matches!(action, "" | "list" | "list_meta" | "sim_status"),
        "/api/mock_at" => matches!(action, "" | "show" | "status" | "parse" | "help"),
        _ => false,
    };
    method == "POST" || (read && method == "GET")
}
/// Upper bound for request bodies that carry passwords or small JSON settings.
fn body_limit(path: &str) -> usize {
    match path {
        "/api/login" | "/api/set_password" | "/api/set_root_password" => 4096,
        "/api/sms/settings" | "/api/forwarding/test" => 128,
        "/api/telemetry/target" | "/api/telemetry/schedule" => 1024,
        "/api/ota/settings" => 4096,
        "/api/ota/check" | "/api/ota/install" => 64,
        "/api/forwarding/save" => 16384,
        _ => 64 * 1024,
    }
}
pub async fn api(
    app: &Arc<App>,
    method: &str,
    path: &str,
    query: &str,
    body: &str,
    token: &str,
    peer: Option<IpAddr>,
) -> Response {
    let p = match Params::parse(query, if body.starts_with('{') { "" } else { body }) {
        Ok(p) => p,
        Err(e) => return error(400, e),
    };
    if !method_allowed(path, p.get("action"), method) {
        return error(405, "method not allowed");
    }
    if body.len() > body_limit(path) {
        return error(413, "request too large");
    }
    if path == "/api/login" {
        return login(app, &p, peer).await;
    }
    if path != "/api/module_model" && !app.auth.valid(token, true) {
        return error(401, "login required");
    }
    let result = match path {
        "/api/set_password" => return change_password(app, &p, false, peer).await,
        "/api/set_root_password" => return change_password(app, &p, true, peer).await,
        "/api/webui_settings" => return crate::webui::snapshot(app),
        "/api/set_webui_port" => return crate::webui::change_port(app, &p, peer).await,
        "/api/sms/settings" => sms_settings(app, body).await,
        "/api/forwarding" => Ok(app.forwarding.snapshot()),
        "/api/forwarding/save" => forwarding_save(app, body).await,
        "/api/forwarding/test" => forwarding_test(app, body).await,
        "/api/telemetry" => telemetry(app, &p),
        "/api/telemetry/target" => telemetry_target(app, body).await,
        "/api/telemetry/schedule" => telemetry_schedule(app, body).await,
        "/api/ota" => Ok(app.ota.snapshot()),
        "/api/ota/settings" => app.ota.save(body).await,
        "/api/ota/check" => app.ota.check_now().await,
        "/api/ota/install" => app.ota.install(),
        "/api/module_model" => module_model(app, &p).await,
        "/api/dashboard_data" => dashboard(app, &p).await,
        "/api/device_info_data" => device_info(app, &p).await,
        "/api/network_data" => network(app, &p).await,
        "/api/settings_data" => settings(app, &p).await,
        "/api/sms_data" => sms_data(app, &p).await,
        "/api/get_atcache" | "/api/get_atcommand" | "/api/user_atcommand" => {
            return text_result(at_command(app, &p).await);
        }
        "/api/get_ping" => return text_result(ping(app).await),
        "/api/get_sms" => return text_result(raw_sms(app, &p).await),
        "/api/send_sms" => return text_result(legacy_send_sms(app, &p).await),
        "/api/get_uptime" => return text_response(system::uptime(app.config.mock).1),
        "/api/get_ttl_status" => {
            let ttl = system::ttl(&app.config.ttl_file);
            Ok(json!({"isEnabled":ttl>0,"ttl":ttl}))
        }
        "/api/set_ttl" => set_ttl(app, &p).await,
        "/api/get_language" => Ok(language(app)),
        "/api/set_language" => set_language(app, &p, body).await,
        "/api/mock_at" => {
            if !app.config.mock {
                return error(403, "mock mode only");
            }
            crate::mock::handle(&app.at, &p).await
        }
        _ => return error(404, "unsupported API endpoint"),
    };
    match result {
        Ok(value) => json_response(200, value),
        Err(e) => error(400, e),
    }
}
fn text_result(result: Result<String>) -> Response {
    match result {
        Ok(text) => text_response(text),
        Err(e) => error(400, e),
    }
}
async fn login(app: &Arc<App>, p: &Params, peer: Option<IpAddr>) -> Response {
    let _guard = match app.auth.password_attempt(peer).await {
        Ok(guard) => guard,
        Err(wait) => return throttled(wait),
    };
    let (user, stored) = match auth::read(&app.auth.path) {
        Ok(c) => c,
        Err(_) => return error(500, "auth config error"),
    };
    let username = p.get("username").to_owned();
    let password = p.get("password").to_owned();
    // Check both fields every time so a wrong username takes as long as a wrong password.
    let valid = tokio::task::spawn_blocking(move || {
        auth::equal(&username, &user) & auth::password_matches(&password, &stored)
    })
    .await
    .unwrap_or(false);
    if !valid {
        app.auth.throttle.failed(peer);
        return error(401, "invalid credentials");
    }
    app.auth.throttle.succeeded(peer);
    let token = app.auth.create();
    let mut response = json_response(200, json!({"ok":true,"redirect":"/"}));
    set_cookie(&mut response, &token, !app.config.no_tls);
    response
}
async fn sms_settings(app: &Arc<App>, body: &str) -> Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SmsSettings {
        enabled: bool,
        delete_after_day: bool,
    }
    let settings: SmsSettings = serde_json::from_str(body)?;
    app.forwarding
        .sms_settings(settings.enabled, settings.delete_after_day)
        .await
}
async fn forwarding_save(app: &Arc<App>, body: &str) -> Result<Value> {
    app.forwarding
        .save(serde_json::from_str::<ForwardingSettings>(body)?)
        .await
}
async fn forwarding_test(app: &Arc<App>, body: &str) -> Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Test {
        platform: String,
    }
    let test: Test = serde_json::from_str(body)?;
    app.forwarding.test(&test.platform).await
}
fn telemetry(app: &Arc<App>, p: &Params) -> Result<Value> {
    let cursor = p.get("cursor");
    if cursor.len() > 512 {
        bail!("invalid telemetry cursor");
    }
    let cursor = serde_json::from_str::<crate::telemetry::Cursor>(cursor).ok();
    Ok(app.monitor.snapshot_since(cursor.as_ref()))
}
async fn telemetry_target(app: &Arc<App>, body: &str) -> Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Target {
        target: String,
    }
    let config: Target = serde_json::from_str(body)?;
    app.monitor.set_target(&config.target).await?;
    Ok(app.monitor.snapshot())
}
async fn telemetry_schedule(app: &Arc<App>, body: &str) -> Result<Value> {
    let schedule: crate::telemetry::Schedule = serde_json::from_str(body)?;
    app.monitor.set_schedule(schedule).await?;
    Ok(app.monitor.snapshot())
}
async fn module_model(app: &Arc<App>, _p: &Params) -> Result<Value> {
    let raw = app.at.page("model", false).await?;
    Ok(json!({"model":parser::model(&raw),"pending":raw.contains(crate::at_policy::PENDING)}))
}
async fn dashboard(app: &Arc<App>, p: &Params) -> Result<Value> {
    let (raw, stamp) = app
        .at
        .fetch_stamped(crate::at::DASHBOARD, p.flag("force", false))
        .await?;
    // Page refreshes feed the history too, so rates stay live with background sampling off.
    let mut data = app.monitor.observe(&raw, stamp);
    if stamp.is_some() && parser::ok(&raw) && parser::text(&data, "network_mode") != "未插卡" {
        let force = p.flag("force", false);
        let qnw_raw = app
            .at
            .fetch(crate::at::AMBR_QNWCFG, force)
            .await
            .unwrap_or_default();
        let qos_raw = app
            .at
            .fetch(crate::at::AMBR_C5GQOS, force)
            .await
            .unwrap_or_default();
        let combined = format!("{raw}\n{qnw_raw}\n{qos_raw}");
        if let Some(Value::Object(ambr_map)) =
            parser::ambr(&combined, parser::text(&data, "apn"), 1)
            && let Some(obj) = data.as_object_mut()
        {
            obj.extend(ambr_map);
        }
    }
    if p.flag("debug", false) {
        data["raw"] = json!(raw)
    }
    let connected = app
        .monitor
        .connected()
        .unwrap_or_else(|| crate::cell_lock::dialed(&raw));
    data["internetConnection"] = json!(if connected { "已连接" } else { "未连接" });
    data["uptimeParts"] = system::uptime(app.config.mock).0;
    let object = data.as_object_mut().unwrap();
    for extra in [
        app.metrics.read(app.config.mock),
        app.monitor.traffic_rates(),
    ] {
        if let Value::Object(map) = extra {
            object.extend(map)
        }
    }
    data["lastUpdate"] = json!(chrono::Local::now().format("%Y/%m/%d %H:%M:%S").to_string());
    Ok(data)
}
async fn device_info(app: &Arc<App>, p: &Params) -> Result<Value> {
    let force = p.flag("force", false);
    match p.get("action") {
        "" | "get" => {
            let raw = app.at.page("device", force).await?;
            let mut data = parser::device(&raw);
            data["appVersion"] = json!(concat!("SimpleAdmin Rust v", env!("CARGO_PKG_VERSION")));
            let model = app.at.page("model", force).await?;
            let name = parser::model(&model);
            if name != "-" {
                data["modelName"] = json!(name)
            }
            data["pending"] = json!(
                raw.contains(crate::at_policy::PENDING)
                    || model.contains(crate::at_policy::PENDING)
            );
            Ok(data)
        }
        "set_imei" => run_action(app, &actions::imei(p)?).await,
        _ => bail!("unsupported action"),
    }
}
async fn network(app: &Arc<App>, p: &Params) -> Result<Value> {
    let force = p.flag("force", false);
    let action = p.get("action");
    match action {
        "" | "settings" => {
            let raw = app.at.page("network", force).await?;
            let mut data = parser::network(&raw);
            data["cell_lock"] = app.cell_lock.snapshot();
            data["cell_lock"]["module"] = parser::cell_locks(&raw);
            Ok(data)
        }
        "cell_lock_status" => {
            // The saved rules alone cannot tell a temporary lock apart from no lock.
            let mut data = app.cell_lock.snapshot();
            let raw = app
                .at
                .fetch(crate::at::commands("network")[0], force)
                .await?;
            data["module"] = parser::cell_locks(&raw);
            Ok(data)
        }
        "neighbours" => neighbours(app).await,
        "scan_status" => Ok(app.scans.snapshot(crate::telemetry::now())),
        "scan_start" => scan_start(app, p),
        "freq_lock" => freq_status(app).await,
        "freq_lock_set" => {
            // Finish the lock and its guard even if the client disconnects mid-request.
            let app = app.clone();
            let params = Params(p.0.clone());
            tokio::spawn(async move { freq_lock_set(&app, &params).await }).await?
        }
        "freq_unlock" => {
            let app = app.clone();
            tokio::spawn(async move {
                let _guard = app.nr_lock.lock().await;
                app.freq_lock.unlock(&app.at).await
            })
            .await?
        }
        "events" => Ok(app.events.snapshot()),
        "events_clear" => {
            app.events.clear();
            Ok(json!({"ok":true}))
        }
        "band_guard" => Ok(app.band_guard.snapshot()),
        "lock_bands" => lock_bands(app, p).await,
        "reset_bands" => {
            app.band_guard.cancel();
            run_action(app, &actions::network(p)?).await
        }
        "mbn" => Ok(parser::mbn(&app.at.page("mbn", force).await?)),
        "mbn_autosel" => {
            run_action(
                app,
                &format!(
                    "AT+QMBNCFG=\"AutoSel\",{}",
                    u8::from(p.flag("enabled", true))
                ),
            )
            .await
        }
        "mbn_select" => mbn_select(app, p.get("name")).await,
        "watchdog" => {
            let mut data = app.watchdog.snapshot();
            data["probe_enabled"] = json!(app.monitor.schedule().ping_enabled);
            Ok(data)
        }
        "watchdog_save" => {
            let settings = crate::watchdog::Settings {
                enabled: p.flag("enabled", false),
                outage_seconds: p.integer("outage_seconds", 30, 3600)?,
                cooldown_minutes: p.integer("cooldown_minutes", 5, 240)?,
                reregister: p.flag("reregister", false),
                radio: p.flag("radio", false),
                sim_switch: p.flag("sim_switch", false),
                reboot: p.flag("reboot", false),
                max_reboots: p.integer("max_reboots", 1, 10)?,
            };
            app.watchdog.save(settings).await?;
            let mut data = app.watchdog.snapshot();
            data["ok"] = json!(true);
            data["probe_enabled"] = json!(app.monitor.schedule().ping_enabled);
            Ok(data)
        }
        "pdp" => Ok(parser::pdp(&app.at.page("pdp", force).await?)),
        "sim_detect" => {
            // Keep the insert level the module already uses; only the switch changes.
            let state = parser::pdp(
                &app.at
                    .fetch("AT+QSIMDET?;+QNWPREFCFG=\"roam_pref\";+QUIMSLOT?", true)
                    .await?,
            );
            let level = state["sim_detect_level"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("cannot read the SIM detection level"))?;
            run_action(
                app,
                &actions::sim_detect(p.flag("enabled", false), level as u32)?,
            )
            .await
        }
        "model" => module_model(app, p).await,
        "bands" => {
            let command = if p.get("mode").is_empty() {
                crate::at::commands("bands")[0].to_owned()
            } else {
                format!("AT+QNWPREFCFG=\"{}\"", actions::band_mode(p.get("mode"))?)
            };
            let raw = app
                .at
                .fetch_wait(&command, force, p.flag("wait", true))
                .await?;
            let mut value = parser::bands(&raw);
            if raw.contains(crate::at_policy::PENDING) {
                value["pending"] = json!(true)
            } else if raw.to_ascii_lowercase().contains("error") {
                value["error"] = json!(raw)
            }
            Ok(value)
        }
        "scan" => Ok(parser::scan(
            &app.at.run(actions::scan_mode(p.get("mode"))?).await?,
        )),
        action if crate::cell_lock::CellLock::handles(action) => {
            let nr_lock = action == "lock_nr_manual"
                || (action == "lock_scanned_cells" && p.get("mode") == "NR5G Only");
            // Bad parameters fail before anything is sent to the module.
            actions::network(p)?;
            // Cross-check and persist under the same guard, even if the request is cancelled.
            let app = app.clone();
            let params = Params(p.0.clone());
            tokio::spawn(async move {
                let _guard=app.nr_lock.lock().await;
                if nr_lock && freq_lock_active(&app).await? {
                    bail!("remove the NR5G frequency lock first; it cannot be combined with an NR cell lock")
                }
                app.cell_lock.apply(&app.at,&params).await
            }).await?
        }
        _ => run_action(app, &actions::network(p)?).await,
    }
}
async fn settings(app: &Arc<App>, p: &Params) -> Result<Value> {
    let action = p.get("action");
    if action.is_empty() || action == "status" {
        return Ok(parser::settings(
            &app.at.page("settings", p.flag("force", false)).await?,
        ));
    }
    if action == "at_queue" {
        return Ok(app.at.log.snapshot(crate::at_log::Stamp::now()));
    }
    let commands = actions::settings(p)?;
    if commands.len() == 1 {
        return run_action(app, &commands[0]).await;
    }
    // Multi-step changes end in a reboot; answer first so the page can start its countdown.
    let app = app.clone();
    tokio::spawn(async move {
        for command in commands {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if run_action(&app, &command)
                .await
                .ok()
                .is_none_or(|v| v["ok"] != true)
            {
                break;
            }
        }
    });
    Ok(json!({
        "ok": true,
        "response": "设备即将重启",
        "reboot": true,
        "rebooting": true,
        "rebootAfterSeconds": 1,
        "rebootCountdownSeconds": 40,
        "message": "设备即将重启，请等待前端倒计时。"
    }))
}
async fn sms_data(app: &Arc<App>, p: &Params) -> Result<Value> {
    let action = p.get("action");
    if !app.forwarding.sms_enabled() {
        if matches!(action, "" | "list" | "list_meta") {
            return Ok(json!({"messages":[],"serviceCenters":[],"disabled":true}));
        }
        bail!("SMS service disabled")
    }
    match action {
        "" | "list" | "list_meta" => {
            let mut data = sms::list(&app.at.page("sms", p.flag("force", false)).await?);
            for value in data["messages"].as_array_mut().unwrap() {
                value["fingerprint"] = json!(hex::encode(crate::forwarding::identity(value)));
                if action == "list_meta" {
                    let message = value.as_object_mut().unwrap();
                    message.remove("text");
                    message.remove("textLines");
                }
            }
            Ok(data)
        }
        "delete_all" => {
            let _guard = app.forwarding.sms_mutation.lock().await;
            let raw = app.at.run(crate::at::SMS_LIST).await?;
            if !parser::ok(&raw) {
                bail!("SMS read failed")
            }
            let data = sms::list(&raw);
            let entries = data["messages"].as_array().unwrap();
            for storage in [sms::Storage::ME, sms::Storage::SM] {
                if entries.iter().any(|v| sms::Storage::of(v) == storage) {
                    app.at.delete_sms(storage, &[], true).await?;
                }
            }
            Ok(json!({"ok":true}))
        }
        "delete_indices" => {
            let _guard = app.forwarding.sms_mutation.lock().await;
            let values = p.list("indices", ',');
            if values.is_empty() || values.len() > 1024 {
                bail!("missing indices or too many messages")
            }
            let indices = values
                .iter()
                .map(|v| v.parse::<u16>())
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let storage = sms::Storage::parse(p.get("storage"))?;
            let fingerprints = p.list("fingerprints", ',');
            if fingerprints.is_empty() || fingerprints.len() > indices.len() {
                bail!("refresh the SMS selection")
            }
            // Bypass even a stale-on-timeout cache hit. The SIM may reuse an index.
            let raw = app.at.run(crate::at::SMS_LIST).await?;
            if !parser::ok(&raw) {
                bail!("SMS read failed")
            }
            let list = sms::list(&raw);
            let mut pending: std::collections::HashSet<_> =
                fingerprints.iter().map(|s| s.to_string()).collect();
            let mut verified = Vec::new();
            for entry in list["messages"].as_array().unwrap() {
                if sms::Storage::of(entry) == storage
                    && pending.remove(&hex::encode(crate::forwarding::identity(entry)))
                {
                    for index in entry["indices"].as_array().unwrap() {
                        verified.push(u16::try_from(
                            index
                                .as_u64()
                                .ok_or_else(|| anyhow::anyhow!("invalid index"))?,
                        )?);
                    }
                }
            }
            let mut indices = indices;
            indices.sort_unstable();
            verified.sort_unstable();
            if !pending.is_empty()
                || verified != indices
                || indices.windows(2).any(|w| w[0] == w[1])
            {
                bail!("SMS selection changed; refresh the inbox")
            }
            let raw = app.at.delete_sms(storage, &indices, false).await?;
            Ok(json!({"ok":parser::ok(&raw),"response":raw}))
        }
        "sim_status" => {
            let raw = app.at.run("AT+CPIN?").await?.to_ascii_uppercase();
            let absent = raw.contains("SIM NOT INSERTED")
                || raw.lines().any(|line| parser::cme_error(line, 10));
            Ok(json!({ "inserted": !absent }))
        }
        "send" => send_sms(app, p.get("number"), p.get("message")).await,
        _ => bail!("unsupported action"),
    }
}
async fn at_command(app: &Arc<App>, p: &Params) -> Result<String> {
    let _guard = app.forwarding.sms_mutation.lock().await;
    if p.get("atcmd").is_empty() {
        return Ok(String::new());
    }
    app.at
        .fetch_wait(p.get("atcmd"), p.flag("force", false), p.flag("wait", true))
        .await
}
async fn ping(app: &Arc<App>) -> Result<String> {
    let connected = match app.monitor.connected() {
        Some(connected) => connected,
        None => crate::cell_lock::dialed(&app.at.fetch(crate::at::DASHBOARD, false).await?),
    };
    Ok(if connected { "OK" } else { "ERROR" }.into())
}
async fn raw_sms(app: &Arc<App>, p: &Params) -> Result<String> {
    if !app.forwarding.sms_enabled() {
        bail!("SMS service disabled")
    }
    app.at.page("sms", p.flag("force", false)).await
}
async fn legacy_send_sms(app: &Arc<App>, p: &Params) -> Result<String> {
    let v = send_sms(app, p.get("number"), p.get("msg")).await?;
    Ok(format!(
        "OK segments={} number={}",
        v["segments"],
        parser::text(&v, "number")
    ))
}
async fn set_ttl(app: &Arc<App>, p: &Params) -> Result<Value> {
    let _guard = app.ttl_lock.lock().await;
    let ttl = p.integer("ttlvalue", 0, 255)? as u8;
    let logs = system::set_ttl(
        ttl,
        app.config.mock,
        &app.config.ttl_file,
        app.store.clone(),
    )
    .await?;
    Ok(json!({ "debug_logs": logs }))
}
/// The Web UI ships Chinese and English only; older files may still name another language.
fn language_code(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" | "cn" | "chinese" => Some("zh-CN"),
        "en" | "en-us" | "english" => Some("en"),
        _ => None,
    }
}
fn language(app: &Arc<App>) -> Value {
    let saved = std::fs::read(app.config.static_dir.join("config/get_language.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or(Value::Null);
    json!({"language": language_code(parser::text(&saved, "language")).unwrap_or("zh-CN")})
}
async fn set_language(app: &Arc<App>, p: &Params, body: &str) -> Result<Value> {
    let data: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let language = if p.get("language").is_empty() {
        parser::text(&data, "language")
    } else {
        p.get("language")
    };
    let Some(language) = language_code(language) else {
        bail!("unsupported language")
    };
    let value = json!({ "language": language });
    let bytes = format!("{value}\n");
    let path = app.config.static_dir.join("config/get_language.json");
    let store = app.store.clone();
    tokio::task::spawn_blocking(move || store.write(&path, bytes.as_bytes(), 0o644)).await??;
    Ok(value)
}
async fn neighbours(app: &Arc<App>) -> Result<Value> {
    let mut raw = app
        .at
        .run("AT+QENG=\"servingcell\";+QENG=\"neighbourcell\"")
        .await?;
    raw.push('\n');
    raw.push_str(&nr_measurements(app).await);
    Ok(parser::neighbours(&raw))
}
/// Starts a neighbour or full scan in the background; the page polls `scan_status`.
fn scan_start(app: &Arc<App>, p: &Params) -> Result<Value> {
    let kind = p.get("kind").to_owned();
    let mode = match kind.as_str() {
        "full" => {
            actions::scan_mode(p.get("mode"))?;
            p.get("mode").to_owned()
        }
        "neighbour" => String::new(),
        _ => bail!("invalid scan kind"),
    };
    if !app.scans.begin(&kind, &mode, crate::telemetry::now()) {
        bail!("a scan is already running")
    }
    let job = app.clone();
    tokio::spawn(async move {
        let result = if kind == "full" {
            match job.at.run(actions::scan_mode(&mode).unwrap()).await {
                Ok(raw) => {
                    let cells = parser::scan(&raw);
                    let empty = ["lte_cells_parsed", "nr5g_cells_parsed"]
                        .iter()
                        .all(|k| cells[k].as_array().is_none_or(|a| a.is_empty()));
                    if empty && !parser::ok(&raw) {
                        Err(raw
                            .trim()
                            .lines()
                            .last()
                            .unwrap_or("scan failed")
                            .to_owned())
                    } else {
                        Ok(cells)
                    }
                }
                Err(e) => Err(e.to_string()),
            }
        } else {
            neighbours(&job).await.map_err(|e| e.to_string())
        };
        job.scans.finish(result, crate::telemetry::now());
    });
    Ok(app.scans.snapshot(crate::telemetry::now()))
}
/// True when the module holds an NR frequency lock or one is saved for restarts.
async fn freq_lock_active(app: &Arc<App>) -> Result<bool> {
    let raw = app.at.run(crate::freq_lock::QUERY).await?;
    Ok(app.freq_lock.persistent() || parser::nr_freq_lock(&raw).is_some_and(|e| !e.is_empty()))
}
/// True when the module holds an NR cell lock or one is saved for restarts.
async fn nr_cell_lock_active(app: &Arc<App>) -> Result<bool> {
    let raw = app.at.run("AT+QNWLOCK=\"common/5g\"").await?;
    Ok(app.cell_lock.snapshot()["radios"][1]["persistent"] == true
        || !parser::cell_locks(&raw)["nr"].is_null())
}
/// NR bands a frequency lock may use: the carrier configuration's within the current NSA/SA
/// band selection.
async fn freq_allowed_bands(app: &Arc<App>) -> Result<Vec<u32>> {
    crate::freq_lock::current_bands(&app.at).await
}
async fn freq_status(app: &Arc<App>) -> Result<Value> {
    let module = parser::nr_freq_lock(&app.at.run(crate::freq_lock::QUERY).await?);
    let mut data = app.freq_lock.snapshot(module);
    data["cell_lock_nr"] = json!(nr_cell_lock_active(app).await?);
    data["allowed_bands"] = json!(freq_allowed_bands(app).await.ok());
    Ok(data)
}
async fn freq_lock_set(app: &Arc<App>, p: &Params) -> Result<Value> {
    let entries = crate::freq_lock::parse(p.get("entries"))?;
    let _guard = app.nr_lock.lock().await;
    let persistent = match p.get("persistence") {
        "" | "temporary" => false,
        "persistent" => true,
        _ => bail!("invalid lock persistence"),
    };
    if nr_cell_lock_active(app).await? {
        bail!("remove the NR5G-SA cell lock first; it cannot be combined with a frequency lock")
    }
    let previous = parser::nr_freq_lock(&app.at.run(crate::freq_lock::QUERY).await?)
        .ok_or_else(|| anyhow::anyhow!("cannot read the current frequency lock"))?;
    crate::freq_lock::check(&entries, &freq_allowed_bands(app).await?)?;
    // The serving cell and recent scans tell which SCS a frequency really uses.
    let serving = app.at.run("AT+QENG=\"servingcell\"").await?;
    let mut observed = crate::freq_lock::observed_cells(&parser::neighbours(&serving));
    let scans = app.scans.snapshot(crate::telemetry::now());
    for kind in crate::scan::KINDS {
        observed.extend(crate::freq_lock::observed_cells(
            &scans["results"][kind]["cells"],
        ));
    }
    crate::freq_lock::check_observed(&entries, &observed)?;
    app.freq_lock
        .lock(
            &app.at,
            &app.events,
            entries,
            previous,
            persistent,
            p.flag("guard", true),
        )
        .await
}
/// NR neighbour measurements. When the module has measurement reporting switched off, it is
/// switched on for one reading and off again, so the module's setting stays as it was.
async fn nr_measurements(app: &Arc<App>) -> String {
    const QUERY: &str = "AT+QNWCFG=\"nr5g_meas_info\"";
    let raw = app.at.run(QUERY).await.unwrap_or_default();
    let off = parser::lines(&raw)
        .filter_map(|l| l.trim().strip_prefix("+QNWCFG:"))
        .map(parser::fields)
        .any(|f| f.len() == 2 && f[0] == "nr5g_meas_info" && f[1] == "0");
    if !off {
        return raw;
    }
    if !app
        .at
        .run("AT+QNWCFG=\"nr5g_meas_info\",1")
        .await
        .is_ok_and(|r| parser::ok(&r))
    {
        return String::new();
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let raw = app.at.run(QUERY).await.unwrap_or_default();
    let _ = app.at.run("AT+QNWCFG=\"nr5g_meas_info\",0").await;
    raw
}
/// Band lock with the optional 30-second guard that restores the previous list when the
/// module finds no cell.
async fn lock_bands(app: &Arc<App>, p: &Params) -> Result<Value> {
    let command = actions::network(p)?;
    let mode = actions::band_mode(p.get("mode"))?;
    app.band_guard.cancel();
    if !p.flag("guard", false) {
        return run_action(app, &command).await;
    }
    let previous = crate::band_guard::BandGuard::previous(&app.at, mode).await?;
    let mut result = run_action(app, &command).await?;
    if result["ok"] == true {
        app.band_guard.watch(
            app.at.clone(),
            app.events.clone(),
            mode,
            p.get("values").to_owned(),
            previous,
        );
        result["guard"] = json!(true);
    }
    Ok(result)
}
/// Selects an MBN profile by name. The name must be one the module lists; selecting it means
/// switching auto-selection off and deactivating the current profile first. Takes effect after
/// a restart.
async fn mbn_select(app: &Arc<App>, name: &str) -> Result<Value> {
    let listed = parser::mbn(&app.at.page("mbn", true).await?);
    let known = listed["profiles"]
        .as_array()
        .is_some_and(|list| list.iter().any(|p| p["name"] == name));
    if name.is_empty() || !known || name.contains('"') {
        bail!("unknown MBN profile")
    }
    for command in [
        "AT+QMBNCFG=\"AutoSel\",0".to_owned(),
        "AT+QMBNCFG=\"deactivate\"".to_owned(),
        format!("AT+QMBNCFG=\"select\",\"{name}\""),
    ] {
        let result = run_action(app, &command).await?;
        if result["ok"] != true {
            return Ok(result);
        }
    }
    Ok(json!({"ok":true,"reboot_required":true}))
}
async fn run_action(app: &Arc<App>, command: &str) -> Result<Value> {
    let _sms_guard = if command.to_ascii_uppercase().contains("+CMGD") {
        Some(app.forwarding.sms_mutation.lock().await)
    } else {
        None
    };
    if _sms_guard.is_some() && !app.forwarding.sms_enabled() {
        bail!("SMS service disabled")
    }
    let response = app.at.run(command).await?;
    app.at.invalidate().await;
    Ok(json!({"ok":parser::ok(&response),"response":response}))
}
async fn send_sms(app: &Arc<App>, number: &str, message: &str) -> Result<Value> {
    let _guard = app.forwarding.sms_mutation.lock().await;
    if !app.forwarding.sms_enabled() {
        bail!("SMS service disabled")
    }
    if message.is_empty() || message.len() > 65536 {
        bail!("missing or oversized message")
    }
    let number = sms::normalize_number(number, &app.at.fetch("AT+CIMI", false).await?)?;
    let parts = sms::submit(&number, message, rand::random::<u8>())?;
    for (i, (pdu, len)) in parts.iter().enumerate() {
        let raw = app
            .at
            .transaction(&format!("AT+CMGF=0;+CMGS={len}"), Some(pdu.clone()))
            .await?;
        if !sms::sent(&raw) {
            bail!("SMS segment {} failed: {}", i + 1, raw)
        }
        if i + 1 < parts.len() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    app.at.invalidate().await;
    Ok(json!({"ok":true,"segments":parts.len(),"number":number}))
}
async fn change_password(app: &Arc<App>, p: &Params, root: bool, peer: Option<IpAddr>) -> Response {
    let _guard = match app.auth.password_attempt(peer).await {
        Ok(guard) => guard,
        Err(wait) => return throttled(wait),
    };
    let get = |a, b| {
        let v = p.get(a);
        if v.is_empty() { p.get(b) } else { v }
    };
    let current = get("current_password", "currentPassword");
    let next = get("new_password", "newPassword");
    let confirm = get("confirm_password", "confirmPassword");
    let username = p.get("new_username");
    if !root && !username.is_empty() {
        let options = crate::install_credentials::Credentials {
            web_username: Some(username.into()),
            web_password: Some(if next.is_empty() { current } else { next }.into()),
            root_password: None,
        };
        if let Err(e) = options.validate() {
            return error(400, e);
        }
    }
    let next = if !root && !username.is_empty() && next.is_empty() {
        current
    } else {
        next
    };
    if let Err(e) = auth::validate(next) {
        return error(400, e);
    }
    if (root || !confirm.is_empty()) && next != confirm {
        return error(400, "password confirmation mismatch");
    }
    let app2 = app.clone();
    let current = current.to_owned();
    let next = next.to_owned();
    let username = username.to_owned();
    let result = tokio::task::spawn_blocking(move || -> Result<()> {
        if root {
            if !app2.auth.root_matches(&current, app2.config.mock) {
                bail!("current root password incorrect");
            }
            if app2.config.mock {
                app2.auth.mock_change_root(&next);
                return Ok(());
            }
            return auth::change_root(&app2.store, &current, &next, false).map_err(Into::into);
        }
        let (user, stored) = auth::read(&app2.auth.path)?;
        if !auth::password_matches(&current, &stored) {
            bail!("current password incorrect");
        }
        let user = if username.is_empty() { user } else { username };
        let line = auth::record(&user, &next)?;
        app2.store
            .write(&app2.auth.path, line.as_bytes(), 0o600)
            .map_err(Into::into)
    })
    .await
    .unwrap_or_else(|e| Err(e.into()));
    let committed = result
        .as_ref()
        .err()
        .and_then(|e| e.downcast_ref::<crate::persistence::SavedError>())
        .is_some_and(|e| e.committed);
    if result.is_ok() || committed {
        app.auth.revoke_all()
    }
    let mut response = match result {
        Ok(()) => {
            app.auth.throttle.succeeded(peer);
            json_response(200, json!({"ok":true,"redirect":"/login.html"}))
        }
        Err(e) if e.to_string().contains("incorrect") => {
            app.auth.throttle.failed(peer);
            error(403, e)
        }
        Err(e) => error(500, e),
    };
    if committed || response.status().is_success() {
        set_cookie(&mut response, "", !app.config.no_tls)
    }
    response
}
async fn websocket(
    State(app): State<Arc<App>>,
    Peer(peer): Peer,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !origin_allowed(&headers, !app.config.no_tls) {
        return error(403, "websocket origin forbidden");
    }
    let token = cookie(&headers);
    let permit = match app.sockets.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => return error(503, "too many connections"),
    };
    upgrade
        .max_message_size(64 * 1024)
        .max_frame_size(64 * 1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            ws_loop(app, socket, token, peer).await
        })
        .into_response()
}
async fn console_socket(
    State(app): State<Arc<App>>,
    Peer(peer): Peer,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !origin_allowed(&headers, !app.config.no_tls) {
        return error(403, "websocket origin forbidden");
    }
    let token = cookie(&headers);
    let permit = match app.consoles.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) => return error(503, "too many connections"),
    };
    upgrade
        .max_message_size(16 * 1024)
        .max_frame_size(16 * 1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            crate::console::run(app, socket, token, peer).await
        })
        .into_response()
}
#[derive(Deserialize)]
struct WsRequest {
    #[serde(default)]
    id: String,
    #[serde(default)]
    method: String,
    path: String,
    #[serde(default)]
    body: String,
}
fn ws_message(id: &str, status: u16, error: &str) -> String {
    json!({"id":id,"status":status,"body":"","error":error}).to_string()
}
/// Runs one WebSocket API request and serializes the reply envelope.
async fn ws_reply(app: &Arc<App>, request: WsRequest, token: &str, peer: Option<IpAddr>) -> String {
    let method = if request.method.is_empty() {
        "GET".into()
    } else {
        request.method.to_ascii_uppercase()
    };
    let mut response = match request.path.parse::<axum::http::Uri>() {
        Ok(uri)
            if uri.scheme().is_none()
                && uri.authority().is_none()
                && uri.path().starts_with("/api/")
                && !matches!(
                    uri.path(),
                    "/api/ws" | "/api/console/ws" | "/api/login" | "/api/logout"
                ) =>
        {
            api(
                app,
                &method,
                uri.path(),
                uri.query().unwrap_or(""),
                &request.body,
                token,
                peer,
            )
            .await
        }
        _ => error(404, "unsupported websocket API endpoint"),
    };
    let status = response.status().as_u16();
    let mut headers = serde_json::Map::new();
    for (name, value) in response.headers() {
        headers.insert(name.to_string(), json!([value.to_str().unwrap_or("")]));
    }
    let body = to_bytes(
        std::mem::replace(response.body_mut(), Body::empty()),
        2 * 1024 * 1024,
    )
    .await
    .unwrap_or_default();
    json!({"id":request.id,"status":status,"headers":headers,"body":String::from_utf8_lossy(&body)})
        .to_string()
}
async fn ws_loop(app: Arc<App>, mut socket: WebSocket, token: String, peer: Option<IpAddr>) {
    let Some(mut revoked) = app.auth.watch(&token) else {
        return;
    };
    // Requests run concurrently so a cell scan or SMS send never stalls the rest of the page.
    let permits = Arc::new(tokio::sync::Semaphore::new(WS_CONCURRENCY));
    let (replies, mut finished) = tokio::sync::mpsc::channel::<String>(WS_CONCURRENCY);
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    loop {
        let outgoing = tokio::select! {
            _ = revoked.changed() => break,
            _ = heartbeat.tick() => {
                if !app.auth.valid(&token, false) {
                    break;
                }
                Message::Ping(Vec::new().into())
            }
            Some(reply) = finished.recv() => Message::Text(reply.into()),
            message = socket.recv() => {
                let payload = match message {
                    Some(Ok(Message::Text(s))) => s.as_bytes().to_vec(),
                    Some(Ok(Message::Binary(s))) => s.to_vec(),
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => continue,
                };
                match serde_json::from_slice::<WsRequest>(&payload) {
                    Err(_) => Message::Text(ws_message("", 400, "invalid JSON request").into()),
                    Ok(request) => match permits.clone().try_acquire_owned() {
                        Err(_) => Message::Text(
                            ws_message(&request.id, 429, "too many concurrent requests").into(),
                        ),
                        Ok(permit) => {
                            let (app, token, replies) = (app.clone(), token.clone(), replies.clone());
                            tokio::spawn(async move {
                                let _permit = permit;
                                // Cancel pure polling when the socket closes. Mutations must finish.
                                let path = request.path.split('?').next().unwrap_or("");
                                let read_only = (request.method.eq_ignore_ascii_case("get")
                                    && matches!(path, "/api/telemetry" | "/api/forwarding" | "/api/ota"))
                                    || matches!(path, "/api/dashboard_data" | "/api/module_model");
                                let reply = tokio::select! {
                                    _ = replies.closed(), if read_only => return,
                                    reply = ws_reply(&app, request, &token, peer) => reply,
                                };
                                let _ = replies.send(reply).await;
                            });
                            continue;
                        }
                    },
                }
            }
        };
        if !matches!(
            tokio::time::timeout(Duration::from_secs(10), socket.send(outgoing)).await,
            Ok(Ok(()))
        ) || !app.auth.valid(&token, false)
        {
            break;
        }
    }
    let _ = socket.close().await;
}
