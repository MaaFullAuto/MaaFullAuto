use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub request_id: String,
    pub method: String,
    #[serde(default = "object")]
    pub params: Value,
}
fn object() -> Value {
    json!({})
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    InvalidRequest,
    Unauthorized,
    NotFound,
    Conflict,
    InvalidConfig,
    Unavailable,
    DeadlineExceeded,
    InternalError,
    Cancelled,
    Busy,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: Code,
    pub message: String,
}
impl ApiError {
    pub fn new(code: Code, message: &str) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
pub type Reply = std::result::Result<Value, ApiError>;
impl From<planner_core::Error> for ApiError {
    fn from(error: planner_core::Error) -> Self {
        use planner_core::Error;
        match error {
            Error::Conflict(_) => Self::new(Code::Conflict, "state or revision changed"),
            Error::NotFound(_) => Self::new(Code::NotFound, "object not found"),
            Error::Invalid(_) | Error::Toml(_) => {
                Self::new(Code::InvalidRequest, "invalid request or configuration")
            }
            _ => Self::new(Code::InternalError, "persistent state unavailable"),
        }
    }
}
pub fn envelope(request_id: &str, reply: Reply) -> Value {
    match reply {
        Ok(result) => json!({"request_id":request_id,"ok":true,"result":result}),
        Err(error) => json!({"request_id":request_id,"ok":false,"error":error}),
    }
}
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RpcRoute {
    Actor,
    Local,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebRoute {
    ControlOnly,
    Actor,
    LoopbackActor,
    Local,
}

macro_rules! actor_methods {
    ($visibility:vis $methods:ident, $web_routes:ident; $($method:literal => $web:ident),+ $(,)?) => {
        $visibility const $methods: &[&str] = &[$($method),+];

        #[cfg(any(windows, test))]
        const $web_routes: &[(&str, WebRoute)] = &[$(($method, WebRoute::$web)),+];
    };
}

actor_methods! {
    pub METHODS, WEB_CONTROL_METHODS;
    "api.describe" => ControlOnly,
    "daemon.status" => Actor,
    "daemon.stop" => ControlOnly,
    "daemon.restart" => ControlOnly,
    "config.get" => ControlOnly,
    "config.reload" => ControlOnly,
    "config.validate" => ControlOnly,
    "config.replace" => ControlOnly,
    "config.summary" => Actor,
    "planning.save" => Actor,
    "profile.save" => Actor,
    "profile.delete" => Actor,
    "settings.save" => Actor,
    "integrations.get" => LoopbackActor,
    "integrations.save" => LoopbackActor,
    "profile.list" => ControlOnly,
    "account.overview" => Actor,
    "account.history" => Actor,
    "emulator.list" => Actor,
    "operation.get" => ControlOnly,
    "operation.find" => ControlOnly,
    "operation.list" => ControlOnly,
    "operation.cancel" => ControlOnly,
    "event.list" => ControlOnly,
    "logs.list" => Actor,
    "alert.list" => Actor,
    "execution.run" => ControlOnly,
    "queue.get" => Actor,
    "queue.list" => Actor,
    "queue.reorder" => Actor,
    "queue.set_preemptible" => Actor,
    "queue.cancel_batch" => Actor,
    "skland.checkin.status" => Actor,
    "skland.checkin.run" => Actor,
    "skland.checkin.set" => Actor,
    "arkgacha.upload.status" => Actor,
    "arkgacha.upload.run" => Actor,
    "arkgacha.upload.set" => Actor,
    "daily.next" => Actor,
    "daily.status" => Actor,
    "daily.stop" => Actor,
    "daily.get" => ControlOnly,
    "daily.pause" => Actor,
    "daily.skip" => Actor,
    "daily.postpone" => Actor,
    "daily.override.set" => Actor,
    "daily.override.list" => Actor,
    "daily.override.clear" => Actor,
    "daily.followup.list" => Actor,
    "daily.followup.cancel" => Actor,
    "infrast.orundum.get" => Actor,
    "infrast.orundum.request" => Actor,
}

const LOCAL_METHODS: &[&str] = &[
    "account.authenticate",
    "account.reveal_log",
    "startup.get",
    "startup.set",
];

actor_methods! {
    DAILY_METHODS, WEB_DAILY_METHODS;
    "daily.run" => Actor,
    "daily.retry" => ControlOnly,
    "daily.retry_now" => Actor,
    "queue.run" => Actor,
    "schedule.run" => Actor,
}

pub(super) const MAINTENANCE_METHODS: &[&str] = &[
    "game.inspect",
    "news.collect",
    "activity.fetch",
    "assets.prepare",
    "runtime.ensure",
    "runtime.prepare",
    "resource.prepare_and_check",
    "resource.update",
    "cache.clean",
];

#[cfg(any(windows, test))]
pub(crate) fn control_route(method: &str) -> RpcRoute {
    if LOCAL_METHODS.contains(&method) {
        RpcRoute::Local
    } else {
        RpcRoute::Actor
    }
}

#[cfg(any(windows, test))]
pub(crate) fn web_route(method: &str) -> WebRoute {
    if LOCAL_METHODS.contains(&method) {
        return WebRoute::Local;
    }
    WEB_CONTROL_METHODS
        .iter()
        .chain(WEB_DAILY_METHODS)
        .find_map(|(name, route)| (*name == method).then_some(*route))
        .unwrap_or(WebRoute::ControlOnly)
}

pub(crate) fn advertised_methods(
    daily_available: bool,
    account_available: bool,
    maintenance_available: bool,
) -> Vec<&'static str> {
    let mut methods = METHODS.to_vec();
    methods.extend(LOCAL_METHODS);
    if daily_available {
        methods.extend(DAILY_METHODS);
    }
    if account_available {
        methods.push("account.context.fetch");
    }
    if maintenance_available {
        methods.extend(MAINTENANCE_METHODS);
    }
    methods
}

pub fn parse<T: serde::de::DeserializeOwned>(params: Value) -> std::result::Result<T, ApiError> {
    serde_json::from_value(params)
        .map_err(|_| ApiError::new(Code::InvalidRequest, "invalid or unknown parameters"))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_routes_keep_web_access_and_desktop_work_on_the_http_thread() {
        let web_methods = [
            "daemon.status",
            "emulator.list",
            "daily.run",
            "daily.retry_now",
            "schedule.run",
            "queue.run",
            "queue.get",
            "queue.list",
            "queue.reorder",
            "queue.set_preemptible",
            "queue.cancel_batch",
            "skland.checkin.status",
            "skland.checkin.run",
            "skland.checkin.set",
            "arkgacha.upload.status",
            "arkgacha.upload.run",
            "arkgacha.upload.set",
            "daily.next",
            "daily.status",
            "daily.pause",
            "daily.skip",
            "daily.postpone",
            "daily.override.set",
            "daily.override.list",
            "daily.override.clear",
            "daily.followup.list",
            "daily.followup.cancel",
            "infrast.orundum.get",
            "infrast.orundum.request",
            "account.overview",
            "account.history",
            "logs.list",
            "alert.list",
            "daily.stop",
            "config.summary",
            "planning.save",
            "profile.save",
            "profile.delete",
            "settings.save",
        ];
        let loopback_methods = ["integrations.get", "integrations.save"];
        let local_methods = [
            "account.authenticate",
            "account.reveal_log",
            "startup.get",
            "startup.set",
        ];
        let advertised = advertised_methods(true, true, true);
        for method in advertised.iter().copied().chain(["unknown"]) {
            let expected = if web_methods.contains(&method) {
                WebRoute::Actor
            } else if loopback_methods.contains(&method) {
                WebRoute::LoopbackActor
            } else if local_methods.contains(&method) {
                WebRoute::Local
            } else {
                WebRoute::ControlOnly
            };
            assert_eq!(web_route(method), expected, "{method}");
            let control = if expected == WebRoute::Local {
                RpcRoute::Local
            } else {
                RpcRoute::Actor
            };
            assert_eq!(control_route(method), control, "{method}");
        }
        for method in web_methods
            .into_iter()
            .chain(loopback_methods)
            .chain(local_methods)
        {
            assert!(advertised.contains(&method), "{method}");
        }
    }
}
