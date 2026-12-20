use crate::server::App;
use anyhow::{Context, Result};
use axum::extract::ws::{Message, WebSocket};
use futures_util::SinkExt;
use std::{sync::Arc, time::Duration};

pub async fn run(
    app: Arc<App>,
    mut socket: WebSocket,
    token: String,
    peer: Option<std::net::IpAddr>,
) {
    let Some(mut revoked) = app.auth.watch(&token) else {
        return;
    };
    tokio::select! {
        _=revoked.changed()=>{},
        _=session(app,&mut socket,&token,peer)=>{}
    }
    let _ = socket.close().await;
}
async fn send(socket: &mut WebSocket, data: &[u8]) -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(10),
        socket.send(Message::Binary(data.to_vec().into())),
    )
    .await??;
    Ok(())
}
async fn line(socket: &mut WebSocket, prompt: &str, hidden: bool) -> Result<String> {
    send(socket, prompt.as_bytes()).await?;
    let mut data = Vec::new();
    loop {
        let message = tokio::time::timeout(Duration::from_secs(120), socket.recv())
            .await?
            .context("closed")??;
        let bytes = match message {
            Message::Text(v) => v.as_bytes().to_vec(),
            Message::Binary(v) => v.to_vec(),
            Message::Close(_) => anyhow::bail!("closed"),
            _ => continue,
        };
        for b in bytes {
            match b {
                b'\r' | b'\n' => {
                    send(socket, b"\r\n").await?;
                    return Ok(String::from_utf8_lossy(&data).into_owned());
                }
                8 | 127 => {
                    if !data.is_empty() {
                        data.pop();
                        if !hidden {
                            send(socket, b"\x08 \x08").await?
                        }
                    }
                }
                0..=31 => {}
                _ => {
                    if data.len() >= 128 {
                        anyhow::bail!("input too long")
                    }
                    data.push(b);
                    if !hidden {
                        send(socket, &[b]).await?
                    }
                }
            }
        }
    }
}
async fn session(
    app: Arc<App>,
    socket: &mut WebSocket,
    token: &str,
    peer: Option<std::net::IpAddr>,
) -> Result<()> {
    send(socket, b"Terminal login required\r\n").await?;
    let mut valid = false;
    let locked = |wait: Duration| {
        format!(
            "Too many failed login attempts; retry in {} seconds\r\n",
            wait.as_secs().max(1)
        )
    };
    for _ in 0..3 {
        // Reconnecting does not reset the shared per-client password backoff.
        if let Some(wait) = app.auth.throttle.check(peer) {
            send(socket, locked(wait).as_bytes()).await?;
            return Ok(());
        }
        let user = line(socket, "login: ", false).await?;
        let password = line(socket, "Password: ", true).await?;
        let guard = match app.auth.password_attempt(peer).await {
            Ok(guard) => guard,
            Err(wait) => {
                send(socket, locked(wait).as_bytes()).await?;
                return Ok(());
            }
        };
        let copy = app.clone();
        valid = tokio::task::spawn_blocking(move || {
            crate::auth::equal(user.trim(), "root")
                && copy.auth.root_matches(&password, copy.config.mock)
        })
        .await?;
        if valid {
            app.auth.throttle.succeeded(peer);
            break;
        }
        app.auth.throttle.failed(peer);
        drop(guard);
        send(socket, b"\r\nLogin incorrect\r\n").await?;
    }
    if !valid {
        send(socket, b"Too many failed login attempts\r\n").await?;
        return Ok(());
    }
    if !app.auth.valid(token, true) {
        return Ok(());
    }
    send(socket, b"\r\n").await?;
    native_session(app, socket, token).await
}
#[cfg(unix)]
async fn native_session(app: Arc<App>, socket: &mut WebSocket, token: &str) -> Result<()> {
    use std::{
        io::{Read, Write},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::OpenOptionsExt,
        },
    };
    let master = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/ptmx")?;
    let fd = master.as_raw_fd();
    if unsafe { libc::grantpt(fd) } != 0 || unsafe { libc::unlockpt(fd) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut name = [0 as libc::c_char; 128];
    if unsafe { libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let slave_fd = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if slave_fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let slave = unsafe { std::fs::File::from_raw_fd(slave_fd) };
    let size = libc::winsize {
        ws_row: 32,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        libc::ioctl(fd, libc::TIOCSWINSZ, &size);
    }
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("HISTFILE", "/dev/null")
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave)
        .kill_on_drop(true);
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGHUP);
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    struct ProcessGroup(u32);
    impl Drop for ProcessGroup {
        fn drop(&mut self) {
            unsafe {
                libc::kill(-(self.0 as i32), libc::SIGKILL);
            }
        }
    }
    let _group = ProcessGroup(child.id().context("missing shell PID")?);
    let master = tokio::io::unix::AsyncFd::new(master)?;
    let mut buf = [0u8; 4096];
    let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_message = tokio::time::Instant::now();
    let mut input = Vec::new();
    let mut offset = 0;
    let mut last_write = last_message;
    loop {
        tokio::select! {
            _ = child.wait() => break,
            _ = heartbeat.tick() => {
                if !app.auth.valid(token,false) || last_message.elapsed() > Duration::from_secs(90){ break; }
                tokio::time::timeout(Duration::from_secs(10),socket.send(Message::Ping(Vec::new().into()))).await??;
            },
            ready = master.readable() => {
                let mut ready=ready?;
                match ready.try_io(|inner|inner.get_ref().read(&mut buf)){
                    Ok(Ok(0)) | Ok(Err(_)) => break,
                    Ok(Ok(n)) => send(socket,&buf[..n]).await?,
                    Err(_) => {}
                }
            },
            // Drain PTY output concurrently with a large paste. Only one frame is buffered.
            ready = master.writable(), if offset<input.len() => {
                let mut ready=ready?;
                match ready.try_io(|inner|inner.get_ref().write(&input[offset..])){
                    Ok(Ok(0)) => break,
                    Ok(Ok(n)) => {offset+=n;last_write=tokio::time::Instant::now();}
                    Ok(Err(e)) => return Err(e.into()),
                    Err(_) => {}
                }
            },
            _ = tokio::time::sleep_until(last_write+Duration::from_secs(15)), if offset<input.len() => break,
            message = socket.recv(), if offset==input.len() => {
                last_message=tokio::time::Instant::now();
                input=match message {
                    Some(Ok(Message::Text(v))) => v.as_bytes().to_vec(),
                    Some(Ok(Message::Binary(v))) => v.to_vec(),
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => continue,
                };
                if !app.auth.valid(token,true){ break; }
                offset=0;
                last_write=last_message;
            }
        }
    }
    Ok(())
}
#[cfg(not(unix))]
async fn native_session(_: Arc<App>, socket: &mut WebSocket, _: &str) -> Result<()> {
    send(socket, b"Native terminal requires Linux.\r\n").await
}
