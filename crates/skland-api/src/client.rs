use crate::{Binding, CharacterInfo, Error, Result, field, string};
use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub trait Clock: Send + Sync {
    fn now(&self) -> i64;
}
#[derive(Default)]
pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
    }
}
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub account: String,
    pub skland: String,
    pub device: String,
}
impl Default for Endpoints {
    fn default() -> Self {
        Self {
            account: "https://as.hypergryph.com".into(),
            skland: "https://zonai.skland.com".into(),
            device: "https://fp-it.portal101.cn/deviceprofile/v4".into(),
        }
    }
}
/// Secrets deliberately do not implement Debug. Persist only to a private file.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthInfo {
    pub phone: Option<String>,
    pub password: Option<String>,
    pub token: Option<String>,
    pub cred: Option<String>,
}
impl AuthInfo {
    pub fn validate(&self) -> Result<()> {
        let present = |v: &Option<String>| v.as_ref().is_some_and(|s| !s.is_empty());
        if present(&self.phone) != present(&self.password) {
            return Err(Error::Auth("phone and password must be supplied together"));
        }
        if ![&self.phone, &self.token, &self.cred]
            .into_iter()
            .any(present)
        {
            return Err(Error::Auth("no credentials"));
        }
        if self
            .phone
            .as_ref()
            .is_some_and(|s| s.len() != 11 || !s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(Error::Auth("phone must contain 11 digits"));
        }
        if self.token.as_ref().is_some_and(|s| s.len() != 24) {
            return Err(Error::Auth("token must contain 24 bytes"));
        }
        if self.cred.as_ref().is_some_and(|s| s.len() != 32) {
            return Err(Error::Auth("cred must contain 32 bytes"));
        }
        Ok(())
    }
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let auth: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        auth.validate()?;
        Ok(auth)
    }
    /// Tries cred, then account token, then phone/password. Only explicit login
    /// rejection allows fallback; service, malformed-data and transport errors stop.
    /// Mutates saved secrets only after user/check validates the candidate session.
    pub async fn full_auth(&mut self, options: ClientOptions) -> Result<Client> {
        self.validate()?;
        for method in 0..3 {
            if (method == 0 && self.cred.is_none())
                || (method == 1 && self.token.is_none())
                || (method == 2 && self.phone.is_none())
            {
                continue;
            }
            let mut client = Client::new(options.clone())?;
            let mut token = self.token.clone();
            let attempt: Result<()> = async {
                if method == 0 {
                    client.set_cred(self.cred.as_deref().unwrap()).await?;
                } else {
                    if method == 2 {
                        token = Some(
                            client
                                .token_from_phone_password(
                                    self.phone.as_deref().unwrap(),
                                    self.password.as_deref().unwrap(),
                                )
                                .await?,
                        );
                    }
                    client.cred_from_token(token.as_deref().unwrap()).await?;
                }
                client.check_cred().await?;
                Ok(())
            }
            .await;
            match attempt {
                Ok(()) => {
                    self.token = token;
                    self.cred = client.cred.clone();
                    return Ok(client);
                }
                Err(Error::Api {
                    service,
                    code,
                    http_status,
                }) if [200, 400, 401].contains(&http_status)
                    && ((service == "skland" && code == 10002)
                        || (service == "grant" && code == 3)) => {}
                Err(e) => return Err(e),
            }
        }
        Err(Error::Auth("all credentials rejected"))
    }
}
#[derive(Clone)]
pub struct ClientOptions {
    pub endpoints: Endpoints,
    pub clock: Arc<dyn Clock>,
    pub device_id: Option<String>,
}
impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            endpoints: Endpoints::default(),
            clock: Arc::new(SystemClock),
            device_id: None,
        }
    }
}
/// HMAC-SHA256 hexadecimal digest, followed by MD5 of that lowercase hex.
/// Header order is part of the wire protocol and cannot be sorted.
pub fn sign_request(
    token: &str,
    path: &str,
    payload: &str,
    timestamp: i64,
    device_id: &str,
) -> String {
    let header = format!(
        "{{\"platform\":\"3\",\"timestamp\":\"{timestamp}\",\"dId\":{},\"vName\":\"1.0.0\"}}",
        serde_json::to_string(device_id).expect("string JSON")
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(token.as_bytes()).expect("HMAC accepts any key");
    mac.update(format!("{path}{payload}{timestamp}{header}").as_bytes());
    hex::encode(Md5::digest(
        hex::encode(mac.finalize().into_bytes()).as_bytes(),
    ))
}
pub struct Client {
    http: reqwest::Client,
    options: ClientOptions,
    cred: Option<String>,
    signing_token: Option<String>,
    device_id: Option<String>,
}
impl Client {
    pub fn new(options: ClientOptions) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            device_id: options.device_id.clone(),
            options,
            cred: None,
            signing_token: None,
        })
    }
    pub fn cred(&self) -> Option<&str> {
        self.cred.as_deref()
    }
    pub fn now(&self) -> i64 {
        self.options.clock.now()
    }
    async fn request(
        &mut self,
        method: Method,
        account: bool,
        path: &str,
        query: Option<(&str, &str)>,
        body: Option<Value>,
    ) -> Result<Value> {
        self.request_with_headers(method, account, path, query, body, &[])
            .await
    }
    async fn request_with_headers(
        &mut self,
        method: Method,
        account: bool,
        path: &str,
        query: Option<(&str, &str)>,
        body: Option<Value>,
        extra_headers: &[(&str, &str)],
    ) -> Result<Value> {
        let base = if account {
            &self.options.endpoints.account
        } else {
            &self.options.endpoints.skland
        };
        let mut url = reqwest::Url::parse(&format!("{}{path}", base.trim_end_matches('/')))
            .map_err(|_| Error::Data("endpoint URL".into()))?;
        if let Some((k, v)) = query {
            url.query_pairs_mut().append_pair(k, v);
        }
        let payload = if method == Method::GET {
            url.query().unwrap_or("").to_owned()
        } else {
            body.as_ref()
                .map(serde_json::to_string)
                .transpose()?
                .unwrap_or_default()
        };
        let mut request=self.http.request(method.clone(),url.clone())
            .header("User-Agent","Mozilla/5.0 (Linux; Android 12; SM-A5560 Build/V417IR; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/101.0.4951.61 Safari/537.36; SKLand/1.52.1")
            .header("X-Requested-With","com.hypergryph.skland");
        for (name, value) in extra_headers {
            request = request.header(*name, *value);
        }
        if let Some(cred) = &self.cred {
            request = request.header("cred", cred);
        }
        if let Some(token) = &self.signing_token {
            if self.device_id.is_none() {
                self.device_id = Some(
                    crate::device::cached_device_id(
                        &self.http,
                        &self.options.endpoints.device,
                        self.now(),
                    )
                    .await?,
                );
            }
            let did = self.device_id.as_deref().unwrap();
            let timestamp = self.now();
            request = request
                .header(
                    "sign",
                    sign_request(token, url.path(), &payload, timestamp, did),
                )
                .header("platform", "3")
                .header("timestamp", timestamp.to_string())
                .header("dId", did)
                .header("vName", "1.0.0");
        }
        if body.is_some() {
            request = request
                .header("content-type", "application/json")
                .body(payload);
        }
        let response = request.send().await?;
        let http_status = response.status().as_u16();
        let data = crate::bounded_json(response, 32 * 1024 * 1024).await?;
        let code = data
            .get("status")
            .and_then(Value::as_i64)
            .filter(|n| *n != 0)
            .or_else(|| data.get("code").and_then(Value::as_i64))
            .unwrap_or(0);
        if code != 0 || !(200..300).contains(&http_status) {
            return Err(Error::Api {
                service: if !account {
                    "skland"
                } else if path == "/user/oauth2/v2/grant" {
                    "grant"
                } else {
                    "account"
                },
                code,
                http_status,
            });
        }
        Ok(field(&data, "data")?.clone())
    }
    pub async fn token_from_phone_password(
        &mut self,
        phone: &str,
        password: &str,
    ) -> Result<String> {
        let v = self
            .request(
                Method::POST,
                true,
                "/user/auth/v1/token_by_phone_password",
                None,
                Some(json!({"phone":phone,"password":password})),
            )
            .await?;
        string(&v, "token")
    }
    pub async fn cred_from_token(&mut self, token: &str) -> Result<String> {
        let v = self
            .request(
                Method::POST,
                true,
                "/user/oauth2/v2/grant",
                None,
                Some(json!({"token":token,"appCode":"4ca99fa6b56cc2ba","type":0})),
            )
            .await?;
        let code = string(&v, "code")?;
        let v = self
            .request(
                Method::POST,
                false,
                "/api/v1/user/auth/generate_cred_by_code",
                None,
                Some(json!({"code":code,"kind":1})),
            )
            .await?;
        let cred = string(&v, "cred")?;
        let signing_token = string(&v, "token")?;
        self.cred = Some(cred.clone());
        self.signing_token = Some(signing_token);
        Ok(cred)
    }
    pub async fn set_cred(&mut self, cred: &str) -> Result<()> {
        self.cred = Some(cred.into());
        self.signing_token = None;
        self.refresh().await
    }
    pub async fn refresh(&mut self) -> Result<()> {
        let v = self
            .request(Method::GET, false, "/api/v1/auth/refresh", None, None)
            .await?;
        self.signing_token = Some(string(&v, "token")?);
        Ok(())
    }
    pub async fn check_cred(&mut self) -> Result<Value> {
        self.request(Method::GET, false, "/api/v1/user/check", None, None)
            .await
    }
    pub async fn binding_list(&mut self, app_code: Option<&str>) -> Result<Vec<Binding>> {
        let v = self
            .request(
                Method::GET,
                false,
                "/api/v1/game/player/binding",
                None,
                None,
            )
            .await?;
        let games = field(&v, "list")?
            .as_array()
            .ok_or_else(|| Error::Data("binding list".into()))?;
        let mut result = Vec::new();
        for game in games {
            if app_code.is_some_and(|a| game["appCode"].as_str() != Some(a)) {
                continue;
            }
            for b in field(game, "bindingList")?
                .as_array()
                .ok_or_else(|| Error::Data("bindingList".into()))?
            {
                result.push(serde_json::from_value(b.clone())?);
            }
        }
        Ok(result)
    }
    pub async fn cultivate(&mut self, uid: &str) -> Result<Value> {
        self.request(
            Method::GET,
            false,
            "/api/v1/game/cultivate/player",
            Some(("uid", uid)),
            None,
        )
        .await
    }
    pub async fn player_info(&mut self, uid: &str) -> Result<Value> {
        self.request(
            Method::GET,
            false,
            "/api/v1/game/player/info",
            Some(("uid", uid)),
            None,
        )
        .await
    }
    pub async fn load_character(
        &mut self,
        name: impl Into<String>,
        binding: &Binding,
    ) -> Result<CharacterInfo> {
        let cultivate = self.cultivate(&binding.uid).await?;
        let player_info = self.player_info(&binding.uid).await?;
        Ok(CharacterInfo {
            name: name.into(),
            uid: binding.uid.clone(),
            cultivate,
            player_info,
        })
    }
    pub async fn attendance_status(&mut self, uid: &str) -> Result<Value> {
        self.request(
            Method::GET,
            false,
            "/api/v1/game/attendance",
            Some(("uid", uid)),
            None,
        )
        .await
    }
    pub async fn execute_attendance(&mut self, uid: &str) -> Result<Value> {
        self.request(
            Method::POST,
            false,
            "/api/v1/game/attendance",
            None,
            Some(json!({ "gameId": 1, "uid": uid })),
        )
        .await
    }
    /// Check today's (UTC+8) attendance status first; skip POST if already signed in.
    pub async fn checkin_if_needed(&mut self, uid: &str, now_utc: i64) -> Result<CheckinOutcome> {
        let status = self.attendance_status(uid).await?;
        let today_day = (now_utc + 8 * 3600).div_euclid(86_400);
        let already = status
            .get("records")
            .and_then(Value::as_array)
            .is_some_and(|records| {
                records.iter().any(|rec| {
                    let ts = rec.get("ts").and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                    });
                    ts.is_some_and(|t| (t + 8 * 3600).div_euclid(86_400) == today_day)
                })
            });
        if already {
            return Ok(CheckinOutcome {
                already_checked_in: true,
                awards: Vec::new(),
            });
        }
        let data = self.execute_attendance(uid).await?;
        let awards = data
            .get("awards")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|award| {
                        let name = award
                            .get("resource")
                            .and_then(|r| r.get("name"))
                            .and_then(Value::as_str)?
                            .to_owned();
                        let count = award.get("count").and_then(Value::as_i64).unwrap_or(1);
                        Some(CheckinAward { name, count })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(CheckinOutcome {
            already_checked_in: false,
            awards,
        })
    }

    /// Return all bound Arknights: Endfield roles for this Skland account.
    /// Returns an empty vector when the account has no Endfield role bound.
    pub async fn endfield_roles(&mut self) -> Result<Vec<EndfieldRole>> {
        let bindings = self.binding_list(Some("endfield")).await?;
        let mut roles = Vec::new();
        for binding in bindings {
            let Some(list) = binding.fields.get("roles").and_then(Value::as_array) else {
                continue;
            };
            for role in list {
                let role_id = role
                    .get("roleId")
                    .and_then(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                    .filter(|s| !s.is_empty());
                let server_id = role
                    .get("serverId")
                    .and_then(|v| {
                        v.as_str()
                            .map(str::to_owned)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                    .filter(|s| !s.is_empty());
                if let (Some(role_id), Some(server_id)) = (role_id, server_id) {
                    let nickname = role
                        .get("nickname")
                        .and_then(Value::as_str)
                        .unwrap_or(&role_id)
                        .to_owned();
                    roles.push(EndfieldRole {
                        role_id,
                        server_id,
                        nickname,
                    });
                }
            }
        }
        Ok(roles)
    }

    pub async fn endfield_attendance_status(&mut self, role: &EndfieldRole) -> Result<Value> {
        let game_role = format!("3_{}_{}", role.role_id, role.server_id);
        self.request_with_headers(
            Method::GET,
            false,
            "/web/v1/game/endfield/attendance",
            None,
            None,
            &[
                ("sk-game-role", &game_role),
                ("referer", "https://game.skland.com/"),
                ("origin", "https://game.skland.com/"),
            ],
        )
        .await
    }

    pub async fn execute_endfield_attendance(&mut self, role: &EndfieldRole) -> Result<Value> {
        let game_role = format!("3_{}_{}", role.role_id, role.server_id);
        self.request_with_headers(
            Method::POST,
            false,
            "/web/v1/game/endfield/attendance",
            None,
            None,
            &[
                ("content-type", "application/json"),
                ("sk-game-role", &game_role),
                ("referer", "https://game.skland.com/"),
                ("origin", "https://game.skland.com/"),
            ],
        )
        .await
    }

    /// Check today's Endfield attendance first; skip POST if `hasToday` is true.
    pub async fn checkin_endfield_if_needed(
        &mut self,
        role: &EndfieldRole,
    ) -> Result<CheckinOutcome> {
        let status = self.endfield_attendance_status(role).await?;
        if status.get("hasToday").and_then(Value::as_bool) == Some(true) {
            return Ok(CheckinOutcome {
                already_checked_in: true,
                awards: Vec::new(),
            });
        }
        let data = self.execute_endfield_attendance(role).await?;
        let resource_map = data.get("resourceInfoMap").and_then(Value::as_object);
        let awards = data
            .get("awardIds")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|entry| {
                        let id = entry.get("id").and_then(Value::as_str)?;
                        let info = resource_map?.get(id)?;
                        let name = info.get("name").and_then(Value::as_str)?.to_owned();
                        let count = info.get("count").and_then(Value::as_i64).unwrap_or(1);
                        Some(CheckinAward { name, count })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(CheckinOutcome {
            already_checked_in: false,
            awards,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndfieldRole {
    pub role_id: String,
    pub server_id: String,
    pub nickname: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckinAward {
    pub name: String,
    pub count: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckinOutcome {
    pub already_checked_in: bool,
    pub awards: Vec<CheckinAward>,
}
