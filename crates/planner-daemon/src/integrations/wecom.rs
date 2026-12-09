use super::{Alert, State, describe_alert};
use crate::{
    actor::Message as ActorMessage,
    protocol::{ApiError, Code, Reply, Request},
    random_id,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::mpsc::SyncSender,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot},
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_tungstenite::{
    WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

const ENDPOINT: &str = "wss://openws.work.weixin.qq.com";
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
const HEARTBEAT: Duration = Duration::from_secs(30);
const MAX_PENDING: usize = 64;
const MAX_RECIPIENTS: usize = 32;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub enabled: bool,
    pub bot_id: String,
    pub secret: String,
    pub admins: BTreeSet<String>,
    pub routes: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    enabled: bool,
    bot_id: String,
    secret: Option<String>,
    admins: BTreeSet<String>,
    routes: BTreeMap<String, BTreeSet<String>>,
}

impl Edit {
    pub(super) fn apply(self, prior: &Settings) -> Settings {
        let secret = self.secret.unwrap_or_else(|| {
            if self.bot_id == prior.bot_id {
                prior.secret.clone()
            } else {
                String::new()
            }
        });
        Settings {
            enabled: self.enabled,
            bot_id: self.bot_id,
            secret,
            admins: self.admins,
            routes: self.routes,
        }
    }
}

impl Settings {
    pub(super) fn validate(&self) -> Result<(), ApiError> {
        let valid_id = |input: &str| {
            !input.is_empty()
                && input.len() <= 512
                && !input.chars().any(|c| c.is_whitespace() || c.is_control())
        };
        if self.enabled && (self.bot_id.is_empty() || self.secret.is_empty())
            || !self.bot_id.is_empty() && !valid_id(&self.bot_id)
            || !self.secret.is_empty() && !valid_id(&self.secret)
        {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "请填写有效的企业微信机器人 Bot ID 和 Secret。",
            ));
        }
        let valid_users = |users: &BTreeSet<String>| {
            users.len() <= MAX_RECIPIENTS
                && users
                    .iter()
                    .all(|user| user.len() <= 128 && valid_id(user) && !user.contains([',', '，']))
        };
        if !valid_users(&self.admins)
            || self.routes.len() > 64
            || self.routes.iter().any(|(name, users)| {
                !planner_core::config::valid_profile_name(name) || !valid_users(users)
            })
        {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "企业微信授权需要有效的账号名和用户 ID，每项最多 32 人，最多 64 条账号路由。",
            ));
        }
        // Keep the on-disk budget in sync with the startup reader.
        if serde_json::to_vec(self).map_or(true, |encoded| encoded.len() > 128 * 1024) {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "企业微信授权配置超出大小限制。",
            ));
        }
        Ok(())
    }

    fn known_user(&self, user: &str) -> bool {
        self.admins.contains(user) || self.routes.values().any(|users| users.contains(user))
    }

    fn has_profile(&self, user: &str, profile: &str) -> bool {
        self.admins.contains(user)
            || self
                .routes
                .get(profile)
                .is_some_and(|users| users.contains(user))
    }

    pub(super) fn authorizes(&self, user: &str, action: &Action) -> bool {
        match action {
            Action::Status(None) => self.admins.contains(user),
            Action::Alerts(None) => self.known_user(user),
            Action::Status(Some(profile))
            | Action::Alerts(Some(profile))
            | Action::Run(profile, _) => self.has_profile(user, profile),
        }
    }

    pub(super) fn recipients(&self, profile: Option<&str>) -> Option<&BTreeSet<String>> {
        match profile {
            Some(profile) => self.routes.get(profile),
            None => Some(&self.admins),
        }
    }
}

pub struct Command {
    pub(super) generation: String,
    pub(super) user: String,
    pub(super) action: Action,
    message_id: String,
}

pub(super) enum Action {
    Status(Option<String>),
    Alerts(Option<String>),
    Run(String, String),
}

impl Command {
    pub(super) fn request(&self, bot_id: &str, now: i64) -> Request {
        let (method, params) = match &self.action {
            Action::Status(None) => ("daemon.status", json!({})),
            Action::Status(Some(profile)) => ("daily.status", json!({"profile":profile})),
            Action::Alerts(profile) => {
                ("alert.list", json!({"active_only":true,"profile":profile}))
            }
            Action::Run(profile, schedule_id) => {
                let mut digest = Sha256::new();
                for part in [bot_id, &self.user, &self.message_id] {
                    digest.update(part.as_bytes());
                    digest.update([0]);
                }
                let key = format!("wecom-{}", hex::encode(digest.finalize()));
                (
                    "daily.run",
                    json!({"profile":profile,"schedule_id":schedule_id,"expires_at":now.saturating_add(7200),"idempotency_key":key}),
                )
            }
        };
        Request {
            request_id: random_id(),
            method: method.into(),
            params,
        }
    }
}

const HELP: &str = "MAA Full Auto 命令\n\n/status 账号：查看账号执行状态\n\n/alerts [账号]：查看授权范围内的当前告警\n\n/run 账号 / 方案：运行账号已保存的方案\n\n/help：查看命令。管理员可以用 /status 查询 daemon 状态。";

fn parse_command(text: &str) -> Option<Action> {
    let (name, args) = text
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((text.trim(), ""));
    let args = args.trim();
    let profile = (!args.is_empty()).then(|| args.to_owned());
    match name {
        "/status" => Some(Action::Status(profile)),
        "/alerts" => Some(Action::Alerts(profile)),
        "/run" => {
            let (profile, scheme) = args.split_once('/')?;
            let (profile, scheme) = (profile.trim(), scheme.trim());
            if profile.is_empty() || scheme.is_empty() || scheme.contains('/') {
                return None;
            }
            Some(Action::Run(profile.into(), scheme.into()))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Offline,
    AuthFailed,
    Replaced,
}

struct Connection<'a> {
    settings: &'a Settings,
    generation: &'a str,
    actor: &'a SyncSender<ActorMessage>,
    alerts: mpsc::Receiver<Alert>,
    state: State,
    seen: VecDeque<String>,
}

pub(super) async fn run(
    settings: Settings,
    generation: String,
    actor: SyncSender<ActorMessage>,
    alerts: mpsc::Receiver<Alert>,
    state: State,
) {
    let mut connection = Connection {
        settings: &settings,
        generation: &generation,
        actor: &actor,
        alerts,
        state,
        seen: VecDeque::new(),
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024));
    let mut delay = Duration::from_secs(1);
    loop {
        let mut transport = timeout(
            IO_TIMEOUT,
            connect_async_with_config(ENDPOINT, Some(config), true),
        )
        .await;
        let end = match &mut transport {
            Ok(Ok((socket, _))) => connection.session(socket).await,
            _ => End::Offline,
        };
        let was_online = connection.state.connection() == "connected";
        match end {
            End::Offline => connection.state.set_connection("reconnecting"),
            End::AuthFailed => connection.state.set_connection("auth_failed"),
            End::Replaced => connection.state.set_connection("replaced"),
        }
        // Drop the socket before reconnecting so the next session has no prior acknowledgements.
        drop(transport);
        while connection.alerts.try_recv().is_ok() {
            connection.state.dropped();
        }
        if end != End::Offline {
            return;
        }
        if was_online {
            delay = Duration::from_secs(1);
        }
        sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

fn frame(cmd: &str, req_id: &str, body: Option<Value>) -> Value {
    let mut result = json!({"cmd": cmd, "headers": {"req_id": req_id}});
    if let Some(body) = body {
        result["body"] = body;
    }
    result
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    data: Value,
) -> Result<(), End> {
    timeout(
        IO_TIMEOUT,
        socket.send(Message::Text(data.to_string().into())),
    )
    .await
    .map_err(|_| End::Offline)?
    .map_err(|_| End::Offline)
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Result<Value, End> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Text(text))) => {
                if let Ok(value) = serde_json::from_str(&text) {
                    return Ok(value);
                }
            }
            Some(Ok(Message::Ping(_))) => {
                timeout(IO_TIMEOUT, socket.flush())
                    .await
                    .map_err(|_| End::Offline)?
                    .map_err(|_| End::Offline)?;
            }
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Err(End::Offline),
            _ => {}
        }
    }
}

fn request_id(frame: &Value) -> Option<&str> {
    frame["headers"]["req_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)
}

fn new_request_id(cmd: &str) -> String {
    format!("{cmd}_{}", &random_id()[..24])
}

async fn authenticate<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    settings: &Settings,
) -> Result<(), End> {
    let id = new_request_id("aibot_subscribe");
    send(
        socket,
        frame(
            "aibot_subscribe",
            &id,
            Some(json!({"bot_id":settings.bot_id,"secret":settings.secret})),
        ),
    )
    .await?;
    timeout(IO_TIMEOUT, async {
        loop {
            let response = receive(socket).await?;
            if request_id(&response) == Some(&id) {
                return match response["errcode"].as_i64() {
                    Some(0) => Ok(()),
                    Some(_) => Err(End::AuthFailed),
                    None => Err(End::Offline),
                };
            }
        }
    })
    .await
    .map_err(|_| End::Offline)?
}

impl Connection<'_> {
    async fn session<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        socket: &mut WebSocketStream<S>,
    ) -> End {
        let mut deliveries = HashMap::new();
        let end = self
            .run_session(socket, &mut deliveries)
            .await
            .unwrap_or_else(|end| end);
        if !deliveries.is_empty() {
            self.state.delivery("network_error");
        }
        end
    }

    async fn run_session<S: AsyncRead + AsyncWrite + Unpin>(
        &mut self,
        socket: &mut WebSocketStream<S>,
        deliveries: &mut HashMap<String, Instant>,
    ) -> Result<End, End> {
        authenticate(socket, self.settings).await?;
        self.state.set_connection("connected");
        let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut ping = None::<(String, Instant)>;
        loop {
            tokio::select! {
                incoming = receive(socket) => {
                    let incoming = incoming?;
                    let Some(id) = request_id(&incoming) else { continue };
                    match incoming["cmd"].as_str() {
                        Some("aibot_msg_callback") if deliveries.len() < MAX_PENDING => {
                            let deadline = Instant::now() + IO_TIMEOUT;
                            if let Some(content) = self.command_reply(&incoming["body"]).await {
                                let mut end = content.len().min(20_000);
                                while !content.is_char_boundary(end) {
                                    end -= 1;
                                }
                                let reply = json!({"msgtype":"stream","stream":{"id":new_request_id("stream"),"finish":true,"content":&content[..end]}});
                                timeout_at(deadline, send(socket, frame("aibot_respond_msg", id, Some(reply))))
                                    .await.map_err(|_| End::Offline)??;
                                deliveries.insert(id.to_owned(), Instant::now() + IO_TIMEOUT);
                            }
                        }
                        Some("aibot_event_callback") if incoming["body"]["event"]["eventtype"] == "disconnected_event" => return Ok(End::Replaced),
                        _ if ping.as_ref().is_some_and(|(request, _)| request == id) => {
                            if incoming["errcode"] != 0 { return Err(End::Offline); }
                            ping = None;
                        }
                        _ if deliveries.remove(id).is_some() => {
                            self.state.delivery(if incoming["errcode"] == 0 { "accepted" } else { "rejected" });
                        }
                        _ => {}
                    }
                }
                alert = self.alerts.recv() => {
                    let Some(alert) = alert else { return Ok(End::Offline) };
                    if alert.expired() {
                        self.state.dropped();
                        continue;
                    }
                    for user in self.settings.recipients(alert.profile.as_deref()).into_iter().flatten() {
                        if deliveries.len() >= MAX_PENDING {
                            self.state.dropped();
                            break;
                        }
                        let id = new_request_id("aibot_send_msg");
                        let message = json!({"chatid":user,"msgtype":"markdown","markdown":{"content":format!("**{}**\n\n{}", alert.title, alert.description)}});
                        if let Err(error) = send(socket, frame("aibot_send_msg", &id, Some(message))).await {
                            self.state.delivery("network_error");
                            return Err(error);
                        }
                        deliveries.insert(id, Instant::now() + IO_TIMEOUT);
                    }
                }
                _ = heartbeat.tick() => {
                    let id = new_request_id("ping");
                    send(socket, frame("ping", &id, None)).await?;
                    ping = Some((id, Instant::now() + IO_TIMEOUT));
                }
                _ = tick.tick() => {
                    let now = Instant::now();
                    if ping.as_ref().is_some_and(|(_, deadline)| now >= *deadline) {
                        return Err(End::Offline);
                    }
                    let before = deliveries.len();
                    deliveries.retain(|_, deadline| now < *deadline);
                    if deliveries.len() != before {
                        self.state.delivery("timeout");
                    }
                }
            }
        }
    }

    async fn command_reply(&mut self, body: &Value) -> Option<String> {
        let user = body["from"]["userid"].as_str()?;
        let message_id = body["msgid"].as_str()?;
        if body["chattype"] != "single"
            || body["msgtype"] != "text"
            || body["aibotid"] != self.settings.bot_id.as_str()
            || message_id.is_empty()
            || message_id.len() > 256
            || !self.settings.known_user(user)
            || self.seen.iter().any(|seen| seen == message_id)
        {
            return None;
        }
        let text = body["text"]["content"].as_str()?;
        if text.len() > 2048 {
            return None;
        }
        self.seen.push_back(message_id.to_owned());
        if self.seen.len() > 256 {
            self.seen.pop_front();
        }
        let Some(action) = parse_command(text) else {
            return Some(HELP.into());
        };
        if !self.settings.authorizes(user, &action) {
            return Some("没有该账号或命令的权限。".into());
        }
        let command = Command {
            generation: self.generation.into(),
            user: user.into(),
            action,
            message_id: message_id.into(),
        };
        let (replied, reply) = oneshot::channel();
        let response_type = match &command.action {
            Action::Status(None) => ResponseType::Daemon,
            Action::Status(Some(_)) => ResponseType::Daily,
            Action::Alerts(profile) => ResponseType::Alerts(profile.clone()),
            Action::Run(_, _) => ResponseType::Run,
        };
        if self
            .actor
            .try_send(ActorMessage::WeComCommand(Box::new(command), replied))
            .is_err()
        {
            return Some("后台当前繁忙，请稍后重试。".into());
        }
        match timeout(COMMAND_TIMEOUT, reply).await {
            Ok(Ok(Some(result))) => Some(response_type.render(result, self.settings, user)),
            Ok(Ok(None)) => None,
            _ => Some("后台未及时回复，操作是否接纳请以账号状态为准。".into()),
        }
    }
}

enum ResponseType {
    Daemon,
    Daily,
    Alerts(Option<String>),
    Run,
}

impl ResponseType {
    fn render(self, result: Reply, settings: &Settings, user: &str) -> String {
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                return format!(
                    "请求未完成（{}）。",
                    match error.code {
                        Code::InvalidRequest | Code::NotFound => "请检查账号和方案",
                        Code::InvalidConfig | Code::Conflict => "请检查后台配置",
                        Code::Busy | Code::Unavailable => "后台暂时不可用",
                        _ => "请查看后台日志",
                    }
                );
            }
        };
        let mut rows = Vec::new();
        match self {
            Self::Daemon => {
                rows.push(format!(
                    "daemon {}，配置{}。",
                    if value["draining"] == true {
                        "正在停止"
                    } else {
                        "正在运行"
                    },
                    if value["config_valid"] == true {
                        "有效"
                    } else {
                        "无效"
                    }
                ));
            }
            Self::Daily => {
                rows.push(format!(
                    "账号：{}{}",
                    value["profile"].as_str().unwrap_or_default(),
                    if value["paused"] == true {
                        "（已暂停）"
                    } else {
                        ""
                    }
                ));
                for occurrence in value["occurrences"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(20)
                {
                    rows.push(format!(
                        "{} · {}",
                        occurrence["schedule_id"].as_str().unwrap_or_default(),
                        occurrence["status"].as_str().unwrap_or_default()
                    ));
                }
                if rows.len() == 1 {
                    rows.push("当前没有待执行或正在执行的任务。".into());
                }
            }
            Self::Alerts(profile) => {
                for alert in value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|alert| match alert["profile"].as_str() {
                        Some(account) => {
                            profile.as_deref().is_none_or(|target| target == account)
                                && settings.has_profile(user, account)
                        }
                        None => settings.admins.contains(user) && profile.is_none(),
                    })
                    .take(20)
                {
                    let (title, text) = describe_alert(alert);
                    rows.push(format!("**{title}**\n\n{text}"));
                }
                if rows.is_empty() {
                    rows.push("授权范围内没有当前告警。".into());
                }
            }
            Self::Run => rows.push(format!(
                "已提交方案。操作 ID：{}",
                value["operation_id"].as_str().unwrap_or_default()
            )),
        }
        rows.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, connect_async};

    #[tokio::test]
    async fn local_robot_authenticates_and_handles_only_scoped_private_messages() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (requests, actor) = std::sync::mpsc::sync_channel(1);
        let (notices, alerts) = mpsc::channel(4);
        let state = State::new("connecting");
        let worker_state = state.clone();
        let worker = tokio::spawn(async move {
            let (mut socket, _) = connect_async(format!("ws://{address}")).await.unwrap();
            let settings: Settings = serde_json::from_value(json!({
                "enabled":true, "bot_id":"fixture-bot", "secret":"fixture-secret",
                "admins":["admin-user"], "routes":{"account A":["owner-a"],"account B":["owner-b"]}
            }))
            .unwrap();
            let mut connection = Connection {
                settings: &settings,
                generation: "generation",
                actor: &requests,
                alerts,
                state: worker_state,
                seen: VecDeque::new(),
            };
            connection.session(&mut socket).await
        });
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(socket).await.unwrap();
        let next = |result: Result<Value, End>| result.ok().expect("expected a robot frame");
        let subscription = next(timeout(IO_TIMEOUT, receive(&mut socket)).await.unwrap());
        assert_eq!(subscription["cmd"], "aibot_subscribe");
        assert_eq!(
            subscription["body"],
            json!({"bot_id":"fixture-bot","secret":"fixture-secret"})
        );
        let ack = json!({"headers":subscription["headers"],"errcode":0});
        assert!(send(&mut socket, ack).await.is_ok());

        let callback = |req: &str, id: &str, sender: &str, chat: &str, text: &str| {
            json!({
                "cmd":"aibot_msg_callback","headers":{"req_id":req},
                "body":{"msgid":id,"aibotid":"fixture-bot","chattype":chat,"from":{"userid":sender},
                    "msgtype":"text","text":{"content":text}}
            })
        };
        for message in [
            callback(
                "unknown",
                "foreign",
                "stranger",
                "single",
                "/run account A / sample",
            ),
            callback(
                "group",
                "public",
                "owner-a",
                "group",
                "/run account A / sample",
            ),
            callback(
                "wrong-account",
                "one",
                "owner-a",
                "single",
                "/run account B / sample",
            ),
        ] {
            assert!(send(&mut socket, message).await.is_ok());
        }
        let denied = next(timeout(IO_TIMEOUT, receive(&mut socket)).await.unwrap());
        assert_eq!(denied["cmd"], "aibot_respond_msg");
        assert_eq!(denied["headers"]["req_id"], "wrong-account");
        assert!(
            denied["body"]["stream"]["content"]
                .as_str()
                .unwrap()
                .contains("没有")
        );
        assert!(actor.try_recv().is_err());
        assert!(
            send(
                &mut socket,
                json!({"headers":denied["headers"],"errcode":0})
            )
            .await
            .is_ok()
        );

        let run = callback(
            "allowed",
            "two",
            "owner-a",
            "single",
            "/run account A / scheme 1",
        );
        assert!(send(&mut socket, run.clone()).await.is_ok());
        let (command, reply) = timeout(IO_TIMEOUT, async {
            loop {
                if let Ok(ActorMessage::WeComCommand(command, reply)) = actor.try_recv() {
                    break (command, reply);
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(command.user, "owner-a");
        assert_eq!(command.generation, "generation");
        let admitted = command.request("fixture-bot", 100);
        assert_eq!(admitted.method, "daily.run");
        assert_eq!(admitted.params["profile"], "account A");
        assert_eq!(admitted.params["schedule_id"], "scheme 1");
        assert_eq!(admitted.params["expires_at"], 7300);
        assert_eq!(
            command.request("fixture-bot", 200).params["idempotency_key"],
            admitted.params["idempotency_key"]
        );
        assert!(
            reply
                .send(Some(Ok(json!({"operation_id":"operation"}))))
                .is_ok()
        );
        let accepted = next(timeout(IO_TIMEOUT, receive(&mut socket)).await.unwrap());
        assert_eq!(accepted["headers"]["req_id"], "allowed");
        assert_eq!(accepted["body"]["stream"]["finish"], true);
        assert!(
            accepted["body"]["stream"]["content"]
                .as_str()
                .unwrap()
                .contains("operation")
        );
        assert!(
            send(
                &mut socket,
                json!({"headers":accepted["headers"],"errcode":0})
            )
            .await
            .is_ok()
        );

        // A repeated callback cannot submit a second operation.
        assert!(send(&mut socket, run).await.is_ok());
        assert!(
            send(
                &mut socket,
                callback("help", "three", "owner-a", "single", "/help")
            )
            .await
            .is_ok()
        );
        let help = next(timeout(IO_TIMEOUT, receive(&mut socket)).await.unwrap());
        assert_eq!(help["headers"]["req_id"], "help");
        assert!(
            send(&mut socket, json!({"headers":help["headers"],"errcode":0}))
                .await
                .is_ok()
        );
        assert!(actor.try_recv().is_err());

        for profile in [Some("account A".to_owned()), None] {
            assert!(
                notices
                    .send(Alert {
                        profile,
                        title: "title".into(),
                        description: "description".into(),
                        created: std::time::Instant::now(),
                    })
                    .await
                    .is_ok()
            );
        }
        for user in ["owner-a", "admin-user"] {
            let notice = next(timeout(IO_TIMEOUT, receive(&mut socket)).await.unwrap());
            assert_eq!(notice["cmd"], "aibot_send_msg");
            assert_eq!(notice["body"]["chatid"], user);
            assert_eq!(notice["body"]["msgtype"], "markdown");
            assert!(
                send(
                    &mut socket,
                    json!({"headers":notice["headers"],"errcode":0})
                )
                .await
                .is_ok()
            );
        }
        assert!(
            send(
                &mut socket,
                json!({
                    "cmd":"aibot_event_callback", "headers":{"req_id":"replace"},
                    "body":{"event":{"eventtype":"disconnected_event"}}
                })
            )
            .await
            .is_ok()
        );
        assert!(matches!(worker.await.unwrap(), End::Replaced));
        assert_eq!(state.0.lock().unwrap().last_delivery, Some("accepted"));
    }

    #[test]
    fn alerts_reply_redacts_unrelated_and_global_alerts_for_route_users() {
        let settings: Settings = serde_json::from_value(json!({
            "enabled":true, "bot_id":"fixture-bot", "secret":"fixture-secret",
            "admins":["admin-user"], "routes":{"account A":["owner-a"],"account B":["owner-b"]}
        }))
        .unwrap();
        let alerts = json!([
            {"profile":"account A","kind":"daily_failed","reason":"account-a-detail"},
            {"profile":"account B","kind":"daily_failed","reason":"other_profile_thing"},
            {"profile":null,"kind":"configuration_invalid","reason":"global_thing"}
        ]);
        let routed = ResponseType::Alerts(None).render(Ok(alerts.clone()), &settings, "owner-a");
        assert!(routed.contains("日程执行失败"));
        assert!(routed.contains("account-a-detail"));
        assert!(!routed.contains("other_profile_thing"));
        assert!(!routed.contains("global_thing"));
        let admin = ResponseType::Alerts(None).render(Ok(alerts), &settings, "admin-user");
        assert!(admin.contains("other_profile_thing"));
        assert!(admin.contains("global_thing"));
    }
}
