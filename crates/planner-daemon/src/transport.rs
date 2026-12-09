//! Bounded Control and Web HTTP/SSE server. Business lifetime lives in the actor.
use crate::{Endpoint, Options, Result, runtime::Runtime};
#[cfg(windows)]
use crate::{
    actor::{self, Handle, Message},
    protocol::{self, ApiError, Code, Request, RpcRoute, WebRoute},
    runtime::NativeRuntime,
    security,
};
#[cfg(windows)]
use serde_json::json;
#[cfg(any(windows, test))]
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::{fs, path::Path, sync::Arc};
#[cfg(windows)]
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    time::{Duration, Instant},
};

#[cfg(windows)]
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(any(windows, test))]
const MAX_REQUEST_CONNECTIONS: usize = 16;
#[cfg(any(windows, test))]
const MAX_SSE_CONNECTIONS: usize = 32;

#[cfg(any(windows, test))]
struct ConnectionLimits {
    requests: AtomicUsize,
    sse: AtomicUsize,
    finished: Arc<tokio::sync::Notify>,
}

#[cfg(any(windows, test))]
impl ConnectionLimits {
    fn new(finished: Arc<tokio::sync::Notify>) -> Self {
        Self {
            requests: AtomicUsize::new(0),
            sse: AtomicUsize::new(0),
            finished,
        }
    }

    fn try_request(self: &Arc<Self>) -> Option<ConnectionSlot> {
        Self::acquire(&self.requests, MAX_REQUEST_CONNECTIONS).then(|| ConnectionSlot {
            limits: self.clone(),
            is_sse: false,
        })
    }

    fn acquire(count: &AtomicUsize, limit: usize) -> bool {
        let mut active = count.load(Ordering::Acquire);
        while active < limit {
            match count.compare_exchange_weak(
                active,
                active + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(current) => active = current,
            }
        }
        false
    }

    fn is_idle(&self) -> bool {
        self.requests.load(Ordering::Acquire) == 0 && self.sse.load(Ordering::Acquire) == 0
    }
}

#[cfg(any(windows, test))]
struct ConnectionSlot {
    limits: Arc<ConnectionLimits>,
    is_sse: bool,
}

#[cfg(any(windows, test))]
impl ConnectionSlot {
    fn promote_to_sse(&mut self) -> bool {
        debug_assert!(!self.is_sse);
        if !ConnectionLimits::acquire(&self.limits.sse, MAX_SSE_CONNECTIONS) {
            return false;
        }
        // Acquire the SSE slot first so shutdown cannot see both counts as zero.
        self.is_sse = true;
        self.limits.requests.fetch_sub(1, Ordering::AcqRel);
        true
    }
}

#[cfg(any(windows, test))]
impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        let count = if self.is_sse {
            &self.limits.sse
        } else {
            &self.limits.requests
        };
        count.fetch_sub(1, Ordering::AcqRel);
        self.limits.finished.notify_one();
    }
}

#[cfg(any(windows, test))]
fn has_json_content_type(headers: &BTreeMap<String, String>) -> bool {
    headers
        .get("content-type")
        .and_then(|value| value.split(';').next())
        .is_some_and(|media_type| media_type.trim().eq_ignore_ascii_case("application/json"))
}

#[cfg(any(windows, test))]
const SINGLE_VALUE_WEB_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "authorization",
    "origin",
    "sec-fetch-site",
    "last-event-id",
    "transfer-encoding",
    "connection",
    "upgrade",
];

#[cfg(any(windows, test))]
struct ParsedHead {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    content_length: usize,
}

#[cfg(any(windows, test))]
fn parse_http_head(text: &str, browser: bool) -> std::io::Result<ParsedHead> {
    let mut lines = text.split("\r\n");
    let parts: Vec<_> = lines.next().unwrap_or("").split(' ').collect();
    if parts.len() != 3 || parts[2] != "HTTP/1.1" {
        return Err(std::io::Error::other("invalid request line"));
    }
    let method = parts[0].to_owned();
    let path = parts[1].to_owned();
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for line in lines.filter(|line| !line.is_empty()) {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| std::io::Error::other("invalid header"))?;
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_owned();
        if name.is_empty() {
            return Err(std::io::Error::other("invalid header"));
        }
        if let Some(existing) = headers.get_mut(&name) {
            if !browser || SINGLE_VALUE_WEB_HEADERS.contains(&name.as_str()) {
                return Err(std::io::Error::other("duplicate header"));
            }
            let separator = if name == "cookie" { "; " } else { ", " };
            existing.push_str(separator);
            existing.push_str(&value);
        } else {
            headers.insert(name, value);
        }
    }
    if headers.contains_key("transfer-encoding") || (!browser && headers.contains_key("origin")) {
        return Err(std::io::Error::other("unsupported transfer or origin"));
    }
    let content_length = headers
        .get("content-length")
        .map_or(Ok(0), |value| value.parse::<usize>())
        .map_err(std::io::Error::other)?;
    if content_length > MAX_BODY
        || (method == "GET" && content_length != 0)
        || (method == "POST" && !headers.contains_key("content-length"))
    {
        return Err(std::io::Error::other("invalid body budget"));
    }
    Ok(ParsedHead {
        method,
        path,
        headers,
        content_length,
    })
}

#[cfg(any(windows, test))]
const MAX_BODY: usize = 1024 * 1024;

#[cfg(windows)]
fn remaining_read_budget(deadline: Instant) -> std::io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "request read deadline exceeded",
        ));
    }
    Ok(remaining)
}
#[cfg(windows)]
fn write_json(
    stream: &mut TcpStream,
    status: u16,
    value: &serde_json::Value,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > 4 * 1024 * 1024 {
        return write_json(
            stream,
            500,
            &json!({"ok":false,"error":{"code":"unavailable","message":"response exceeds budget"}}),
        );
    }
    write!(
        stream,
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        if status == 200 { "OK" } else { "Error" },
        bytes.len()
    )?;
    stream.write_all(&bytes)
}
#[cfg(windows)]
fn write_connection_limit(stream: &mut TcpStream) -> std::io::Result<()> {
    write_json(
        stream,
        503,
        &json!({"ok":false,"error":{"code":"busy","message":"connection limit"}}),
    )
}
#[cfg(windows)]
struct Http {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}
#[cfg(windows)]
fn read_http(stream: &mut TcpStream, browser: bool) -> std::io::Result<Http> {
    let deadline = Instant::now() + REQUEST_READ_TIMEOUT;
    let mut bytes = Vec::new();
    let end = loop {
        if let Some(index) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
            break index + 4;
        }
        if bytes.len() >= 16 * 1024 {
            return Err(std::io::Error::other("header budget"));
        }
        stream.set_read_timeout(Some(remaining_read_budget(deadline)?))?;
        let mut block = [0; 1024];
        let n = stream.read(&mut block)?;
        if n == 0 {
            return Err(std::io::Error::other("request truncated"));
        }
        bytes.extend_from_slice(&block[..n]);
    };
    let text = std::str::from_utf8(&bytes[..end]).map_err(std::io::Error::other)?;
    let head = parse_http_head(text, browser)?;
    let mut body = bytes[end..].to_vec();
    if body.len() > head.content_length {
        return Err(std::io::Error::other("pipelined request rejected"));
    }
    while body.len() < head.content_length {
        stream.set_read_timeout(Some(remaining_read_budget(deadline)?))?;
        let mut block = [0; 8192];
        let remaining = (head.content_length - body.len()).min(block.len());
        let n = stream.read(&mut block[..remaining])?;
        if n == 0 {
            return Err(std::io::Error::other("body truncated"));
        }
        body.extend_from_slice(&block[..n]);
    }
    Ok(Http {
        method: head.method,
        path: head.path,
        headers: head.headers,
        body,
    })
}
#[cfg(windows)]
fn authorized(request: &Http, token: &str) -> bool {
    let Some(value) = request
        .headers
        .get("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    let mut difference = value.len() ^ token.len();
    for (a, b) in value.bytes().zip(token.bytes()) {
        difference |= (a ^ b) as usize;
    }
    difference == 0
}
#[cfg(windows)]
const WEB_PATH: &str = "/maa-fullauto/webui/";
#[cfg(windows)]
const WEB_INDEX: &str = include_str!("../web/index.html");
#[cfg(windows)]
static PREVIEW_INDEX: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let policy = crate::config_view::web_policy_defaults()
        .to_string()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('\'', "&#39;");
    WEB_INDEX.replacen(
        "<html ",
        &format!("<html data-preview data-policy='{policy}' "),
        1,
    )
});

#[cfg(windows)]
fn serve_web(
    stream: &mut TcpStream,
    request: Http,
    options: &Options,
    actor: &Handle,
    trusted_proxy: bool,
    slot: &mut ConnectionSlot,
) -> std::io::Result<()> {
    let host = stream.local_addr()?.to_string();
    let origin = format!("http://{host}");
    if !trusted_proxy && request.headers.get("host") != Some(&host) {
        return write_json(
            stream,
            403,
            &json!({"ok":false,"error":{"message":"本机访问地址不匹配。"}}),
        );
    }
    let path = request.path.split('?').next().unwrap_or_default();
    let page = path
        .strip_prefix(WEB_PATH)
        .or_else(|| path.strip_prefix('/'));
    let api = path
        .strip_prefix("/maa-fullauto/daemon/")
        .or_else(|| page?.strip_prefix("api/"));
    if request.method == "GET" && api == Some("log-events") {
        if !trusted_proxy
            && (request
                .headers
                .get("origin")
                .is_some_and(|value| value != &origin)
                || request
                    .headers
                    .get("sec-fetch-site")
                    .is_some_and(|value| value != "same-origin"))
        {
            return write_json(
                stream,
                403,
                &json!({"ok":false,"error":{"message":"本机浏览器来源不匹配。"}}),
            );
        }
        if !slot.promote_to_sse() {
            return write_connection_limit(stream);
        }
        let id = crate::random_id();
        let receiver = match actor.subscribe_logs(id.clone()) {
            Ok(receiver) => receiver,
            Err(error) => return write_json(stream, 503, &protocol::envelope("", Err(error))),
        };
        let result = (|| {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n")?;
            stream.flush()?;
            loop {
                let data = match receiver.recv_timeout(Duration::from_secs(10)) {
                    Ok(()) => b"event: logs\ndata: changed\n\n".as_slice(),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => b": heartbeat\n\n",
                    Err(_) => return Ok(()),
                };
                stream.write_all(data)?;
                stream.flush()?;
            }
        })();
        let _ = actor.sender.send(Message::UnsubscribeLogs(id));
        return result;
    }
    if request.method == "GET" {
        let redirect = match path {
            "/maa-fullauto/webui" => Some("webui/"),
            "/preview" | "/maa-fullauto/webui/preview" => Some("preview/"),
            _ => None,
        };
        if let Some(destination) = redirect {
            return write!(
                stream,
                "HTTP/1.1 308 Permanent Redirect\r\nLocation: {destination}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        let asset = page.map(|path| path.strip_prefix("preview/").unwrap_or(path));
        let (kind, body) = match asset {
            Some("" | "index.html") => (
                "text/html; charset=utf-8",
                if matches!(page, Some("preview/" | "preview/index.html")) {
                    PREVIEW_INDEX.as_str()
                } else {
                    WEB_INDEX
                },
            ),
            Some("schema.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/schema.js"),
            ),
            Some("rpc.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/rpc.js"),
            ),
            Some("ui.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/ui.js"),
            ),
            Some("views-dispatch.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/views-dispatch.js"),
            ),
            Some("views-dashboard.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/views-dashboard.js"),
            ),
            Some("views-planning.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/views-planning.js"),
            ),
            Some("views-accounts.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/views-accounts.js"),
            ),
            Some("views-system.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/views-system.js"),
            ),
            Some("app.js") => (
                "text/javascript; charset=utf-8",
                include_str!("../web/app.js"),
            ),
            Some("app.css") => ("text/css; charset=utf-8", include_str!("../web/app.css")),
            Some("favicon.svg") => (
                "image/svg+xml; charset=utf-8",
                include_str!("../web/favicon.svg"),
            ),
            _ => {
                return write_json(
                    stream,
                    404,
                    &json!({"ok":false,"error":{"message":"地址不存在。"}}),
                );
            }
        };
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'\r\n\r\n",
            body.len()
        )?;
        return stream.write_all(body.as_bytes());
    }
    if request.method != "POST" || api != Some("rpc") {
        return write_json(
            stream,
            404,
            &json!({"ok":false,"error":{"message":"地址不存在。"}}),
        );
    }
    if (!trusted_proxy && request.headers.get("origin") != Some(&origin))
        || !has_json_content_type(&request.headers)
    {
        return write_json(
            stream,
            403,
            &json!({"ok":false,"error":{"message":"本机浏览器来源不匹配。"}}),
        );
    }
    let Ok(call) = serde_json::from_slice::<Request>(&request.body) else {
        return write_json(
            stream,
            400,
            &protocol::envelope("", Err(ApiError::new(Code::InvalidRequest, "无效的请求。"))),
        );
    };
    let id = call.request_id.clone();
    let result = match protocol::web_route(&call.method) {
        WebRoute::LoopbackActor if !stream.peer_addr()?.ip().is_loopback() => Err(ApiError::new(
            Code::Unauthorized,
            "请通过本机或本机反向代理配置通知客户端。",
        )),
        WebRoute::Actor | WebRoute::LoopbackActor => actor.call(call),
        WebRoute::Local => crate::local_rpc::online(call, options, actor),
        WebRoute::ControlOnly => Err(ApiError::new(Code::NotFound, "网页接口不支持该命令。")),
    };
    write_json(stream, 200, &protocol::envelope(&id, result))
}

#[cfg(windows)]
fn bind_web(address: SocketAddrV4) -> Result<TcpListener> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        SO_EXCLUSIVEADDRUSE, SOCKET_ERROR, SOL_SOCKET, WSAGetLastError, setsockopt,
    };
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )?;
    let enabled = 1i32;
    // Socket ownership is retained by socket2 across this pre-bind call.
    if unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const enabled).cast(),
            std::mem::size_of_val(&enabled) as i32,
        )
    } == SOCKET_ERROR
    {
        return Err(std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() }).into());
    }
    socket.bind(&std::net::SocketAddr::V4(address).into())?;
    socket.listen(32)?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

#[cfg(windows)]
fn connection(
    mut stream: TcpStream,
    endpoint: &Endpoint,
    actor: &Handle,
    options: &Options,
    browser: bool,
    trusted_proxy: bool,
    slot: &mut ConnectionSlot,
) -> std::io::Result<()> {
    // Windows accepted sockets inherit the listener's nonblocking mode.
    // Reads must wait for fragmented HTTP data within the bounded socket timeout.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let request = match read_http(&mut stream, browser) {
        Ok(request) => request,
        Err(_) => {
            return write_json(
                &mut stream,
                400,
                &protocol::envelope(
                    "",
                    Err(ApiError::new(Code::InvalidRequest, "invalid HTTP request")),
                ),
            );
        }
    };
    if browser {
        return serve_web(&mut stream, request, options, actor, trusted_proxy, slot);
    }
    if !authorized(&request, &endpoint.token) {
        return write_json(
            &mut stream,
            401,
            &protocol::envelope(
                "",
                Err(ApiError::new(Code::Unauthorized, "authentication required")),
            ),
        );
    }
    if request.method == "POST" && request.path == "/rpc" {
        if !has_json_content_type(&request.headers) {
            return write_json(
                &mut stream,
                400,
                &protocol::envelope(
                    "",
                    Err(ApiError::new(
                        Code::InvalidRequest,
                        "application/json required",
                    )),
                ),
            );
        }
        let request = match serde_json::from_slice::<Request>(&request.body) {
            Ok(request) => request,
            Err(_) => {
                return write_json(
                    &mut stream,
                    400,
                    &protocol::envelope(
                        "",
                        Err(ApiError::new(Code::InvalidRequest, "invalid RPC envelope")),
                    ),
                );
            }
        };
        let id = request.request_id.clone();
        let result = match protocol::control_route(&request.method) {
            RpcRoute::Actor => actor.call(request),
            RpcRoute::Local => crate::local_rpc::online(request, options, actor),
        };
        return write_json(&mut stream, 200, &protocol::envelope(&id, result));
    }
    if request.method == "GET" && request.path == "/events" {
        let after = match request
            .headers
            .get("last-event-id")
            .map_or(Ok(0), |s| s.parse::<u64>())
        {
            Ok(after) => after,
            Err(_) => {
                return write_json(
                    &mut stream,
                    400,
                    &protocol::envelope(
                        "",
                        Err(ApiError::new(Code::InvalidRequest, "invalid event cursor")),
                    ),
                );
            }
        };
        if !slot.promote_to_sse() {
            return write_connection_limit(&mut stream);
        }
        let subscription = match actor.subscribe(after) {
            Ok(value) => value,
            Err(error) => return write_json(&mut stream, 503, &protocol::envelope("", Err(error))),
        };
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n")?;
        fn event(
            stream: &mut TcpStream,
            event: &planner_core::state::Event,
        ) -> std::io::Result<()> {
            if event.kind != "alert" {
                writeln!(stream, "id: {}", event.sequence)?;
            }
            write!(
                stream,
                "event: {}\ndata: {}\n\n",
                event.kind,
                serde_json::to_string(event)?
            )?;
            stream.flush()
        }
        for item in &subscription.backlog {
            event(&mut stream, item)?;
        }
        loop {
            match subscription.receiver.recv_timeout(Duration::from_secs(10)) {
                Ok(item) => event(&mut stream, &item)?,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    stream.write_all(b": heartbeat\n\n")?;
                    stream.flush()?;
                }
                Err(_) => break,
            }
        }
        return Ok(());
    }
    write_json(
        &mut stream,
        404,
        &protocol::envelope("", Err(ApiError::new(Code::NotFound, "route not found"))),
    )
}
#[cfg(windows)]
struct EndpointGuard(std::path::PathBuf);
#[cfg(windows)]
impl Drop for EndpointGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
#[cfg(windows)]
pub fn run(options: Options, runtime: Option<Arc<dyn Runtime>>) -> Result<i32> {
    planner_runtime::require_windows()?;
    security::checked_directory(&options.state_dir)?;
    if !options.config.is_absolute() {
        return Err("absolute config path required".into());
    }
    if let Some(parent) = options.config.parent() {
        fs::create_dir_all(parent)?;
        planner_runtime::cache::reject_reparse(parent)?;
    }
    let _owner = security::OwnerLock::acquire()?;
    let directory = options.state_dir.clone();
    maintain_daemon_log(&directory);
    let result = run_owned(options, runtime);
    if let Err(error) = &result {
        let _ = crate::daemon_log::append(
            &directory,
            chrono::Utc::now(),
            &format!("planner-daemon: {error}"),
        );
    }
    result
}

#[cfg(windows)]
fn maintain_daemon_log(directory: &Path) {
    if let Err(error) = crate::daemon_log::maintain(directory, chrono::Utc::now()) {
        let _ = writeln!(std::io::stderr().lock(), "daemon diagnostic log: {error}");
    }
}

#[cfg(windows)]
fn run_owned(mut options: Options, runtime: Option<Arc<dyn Runtime>>) -> Result<i32> {
    security::console_handler()?;
    for name in [
        "state",
        crate::retention::WORK_DIR,
        crate::retention::DIAGNOSTICS_DIR,
    ] {
        let path = options.state_dir.join(name);
        fs::create_dir_all(&path)?;
        security::protect(&path)?;
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let endpoint = Endpoint {
        version: 1,
        address: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
        token: crate::random_id(),
        pid: std::process::id(),
        started_at: security::current_started_at()?,
        generation: crate::random_id(),
    };
    let requested_web = if runtime.is_none() || options.web_port.is_some() {
        Some(
            planner_core::config::read_source(&options.config)
                .ok()
                .and_then(|source| planner_core::config::workspace::Documents::decode(&source).ok())
                .and_then(|documents| {
                    toml::from_str::<planner_core::config::workspace::Daemon>(
                        documents.daemon.trim_start_matches('\u{feff}'),
                    )
                    .ok()
                })
                .unwrap_or_default(),
        )
    } else {
        None
    };
    let trust_loopback_proxy = requested_web
        .as_ref()
        .is_some_and(|daemon| daemon.web_trust_loopback_proxy);
    let web_listener = match requested_web
        .map(|daemon| {
            bind_web(SocketAddrV4::new(
                daemon.web_host,
                options.web_port.unwrap_or(daemon.web_port),
            ))
        })
        .transpose()
    {
        Ok(listener) => listener,
        Err(error) => {
            crate::daemon_log::report(
                &options.state_dir,
                format_args!("Web UI disabled: could not bind requested address: {error}"),
            );
            None
        }
    };
    options.web_address = match web_listener
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()?
    {
        Some(std::net::SocketAddr::V4(address)) => Some(address),
        _ => None,
    };
    if security::CONSOLE_STOP.is_cancelled() {
        return Ok(0);
    }
    let io = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (listener, web_listener) = {
        let _entered = io.enter();
        (
            tokio::net::TcpListener::from_std(listener)?,
            web_listener
                .map(tokio::net::TcpListener::from_std)
                .transpose()?,
        )
    };
    let native_runtime = runtime.is_none();
    let runtime = runtime.unwrap_or(Arc::new(NativeRuntime {
        public: Default::default(),
        executable: std::env::current_exe()?,
    }));
    let running = actor::start(options.clone(), endpoint.clone(), runtime)?;
    let _boss_key =
        native_runtime.then(|| crate::boss_key::Listener::start(running.handle.clone()));
    let path = options.state_dir.join("control.json");
    let mut temp = tempfile::NamedTempFile::new_in(&options.state_dir)?;
    temp.write_all(&serde_json::to_vec(&endpoint)?)?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|e| e.error)?;
    security::protect(&path)?;
    let _endpoint = EndpointGuard(path);
    let finished = Arc::new(tokio::sync::Notify::new());
    let control_limits = Arc::new(ConnectionLimits::new(finished.clone()));
    let web_limits = Arc::new(ConnectionLimits::new(finished.clone()));
    let stop_watcher = running.handle.clone();
    let state_dir = options.state_dir.clone();
    let watcher = std::thread::spawn(move || {
        let result = (|| -> Result<()> {
            let events = [
                stop_watcher.stopped.event()?.handle(),
                security::CONSOLE_STOP.event()?.handle(),
            ];
            if planner_runtime::process::wait_handles(&events, None)? != Some(0) {
                let _ = stop_watcher.sender.send(Message::Drain(false, false));
            }
            Ok(())
        })();
        if let Err(error) = result {
            crate::daemon_log::report(&state_dir, format_args!("daemon shutdown wait: {error}"));
            let _ = stop_watcher.sender.send(Message::Drain(false, false));
        }
    });
    let accepted = io.block_on(async {
        let mut log_maintenance = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(60),
            Duration::from_secs(60),
        );
        log_maintenance.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if running.handle.stopped.is_cancelled() {
                break;
            }
            let (browser, accepted) = tokio::select! {
                _ = running.handle.stopped.cancelled() => break,
                _ = log_maintenance.tick() => {
                    maintain_daemon_log(&options.state_dir);
                    continue;
                }
                socket = listener.accept() => (false, socket),
                socket = async {
                    match &web_listener {
                        Some(listener) => listener.accept().await,
                        None => std::future::pending().await,
                    }
                } => (true, socket),
            };
            let (socket, address) = accepted?;
            if !browser && !address.ip().is_loopback() {
                continue;
            }
            let mut stream = socket.into_std()?;
            stream.set_nonblocking(false)?;
            let limits = if browser {
                &web_limits
            } else {
                &control_limits
            };
            let Some(mut slot) = limits.try_request() else {
                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                let _ = write_connection_limit(&mut stream);
                continue;
            };
            let endpoint = endpoint.clone();
            let handle = running.handle.clone();
            let options = options.clone();
            let trusted_proxy = browser && trust_loopback_proxy && address.ip().is_loopback();
            std::thread::spawn(move || {
                let _ = connection(
                    stream,
                    &endpoint,
                    &handle,
                    &options,
                    browser,
                    trusted_proxy,
                    &mut slot,
                );
            });
        }
        Ok::<_, std::io::Error>(())
    });
    if accepted.is_err() {
        let _ = running.handle.sender.send(Message::Drain(true, false));
    }
    // Flush already accepted replies, especially the stop/restart ACK.
    io.block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(6), async {
            while !control_limits.is_idle() || !web_limits.is_idle() {
                finished.notified().await;
            }
        })
        .await;
    });
    let _ = watcher.join();
    accepted?;

    running
        .join
        .join()
        .map_err(|_| "control actor panicked".into())
}
#[cfg(not(windows))]
pub fn run(_options: Options, _runtime: Option<Arc<dyn Runtime>>) -> Result<i32> {
    Err("native Windows x64 daemon required".into())
}
pub fn endpoint(path: &Path) -> Result<Endpoint> {
    planner_runtime::cache::reject_reparse(path)?;
    if fs::metadata(path)?.len() > 16 * 1024 {
        return Err("control endpoint exceeds budget".into());
    }
    let value: Endpoint = serde_json::from_slice(&fs::read(path)?)?;
    value.validate()?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_content_type_accepts_parameters_and_ignores_case() {
        let mut headers = BTreeMap::new();
        assert!(!has_json_content_type(&headers));
        for (value, expected) in [
            ("application/json", true),
            ("application/json; charset=utf-8", true),
            (" Application/JSON \t; charset=utf-8", true),
            ("application/jsonp; charset=utf-8", false),
            ("text/plain; type=application/json", false),
        ] {
            headers.insert("content-type".into(), value.into());
            assert_eq!(has_json_content_type(&headers), expected, "{value}");
        }
    }

    #[test]
    fn http_head_allows_repeated_proxy_headers_on_web_but_rejects_security_duplicates() {
        let repeated_proxy = concat!(
            "GET /maa-fullauto/webui/ HTTP/1.1\r\n",
            "Host: fullauto.example.test\r\n",
            "X-Forwarded-For: 203.0.113.1\r\n",
            "X-Forwarded-For: 198.51.100.2\r\n",
            "Cookie: a=1\r\n",
            "Cookie: b=2\r\n\r\n"
        );
        let parsed = parse_http_head(repeated_proxy, true).unwrap();
        assert_eq!(parsed.method, "GET");
        assert_eq!(parsed.path, "/maa-fullauto/webui/");
        assert_eq!(parsed.content_length, 0);
        assert_eq!(
            parsed.headers.get("x-forwarded-for").map(String::as_str),
            Some("203.0.113.1, 198.51.100.2")
        );
        assert_eq!(
            parsed.headers.get("cookie").map(String::as_str),
            Some("a=1; b=2")
        );
        assert!(parse_http_head(repeated_proxy, false).is_err());

        for security_header in [
            "Host: a\r\nHost: b",
            "Origin: http://a\r\nOrigin: http://b",
            "Content-Length: 0\r\nContent-Length: 0",
        ] {
            let raw = format!("GET /maa-fullauto/webui/ HTTP/1.1\r\n{security_header}\r\n\r\n");
            assert!(parse_http_head(&raw, true).is_err(), "{security_header}");
        }
    }

    #[test]
    fn sse_connections_leave_all_request_slots_available() {
        let limits = Arc::new(ConnectionLimits::new(Arc::new(tokio::sync::Notify::new())));
        let mut streams: Vec<_> = (0..MAX_SSE_CONNECTIONS)
            .map(|_| {
                let mut slot = limits.try_request().unwrap();
                assert!(slot.promote_to_sse());
                slot
            })
            .collect();
        assert!(!limits.is_idle());

        let requests: Vec<_> = (1..MAX_REQUEST_CONNECTIONS)
            .map(|_| limits.try_request().unwrap())
            .collect();
        let mut last_request = limits.try_request().unwrap();
        assert!(!last_request.promote_to_sse());
        assert!(limits.try_request().is_none());

        drop(streams.pop().unwrap());
        assert!(last_request.promote_to_sse());
        let rpc = limits.try_request().unwrap();
        drop(requests);
        drop(streams);
        drop(last_request);
        assert!(!limits.is_idle());
        drop(rpc);
        assert!(limits.is_idle());
    }
}
