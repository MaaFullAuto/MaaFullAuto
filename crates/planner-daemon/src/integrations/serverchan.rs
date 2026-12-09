use super::{Alert, State};
use crate::protocol::{ApiError, Code};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};
use tokio::sync::mpsc;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub enabled: bool,
    #[serde(default, alias = "send_key", deserialize_with = "read_send_keys")]
    pub send_keys: Vec<String>,
}

fn read_send_keys<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Keys {
        List(Vec<String>),
        Single(String),
    }
    Ok(match Keys::deserialize(input)? {
        Keys::List(keys) => keys,
        Keys::Single(key) if key.is_empty() => Vec::new(),
        Keys::Single(key) => vec![key],
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    enabled: bool,
    #[serde(default)]
    add_send_keys: Vec<String>,
    #[serde(default)]
    remove_send_keys: Vec<usize>,
}

impl Edit {
    pub(super) fn apply(self, prior: &Settings) -> Result<Settings, ApiError> {
        let removed: BTreeSet<_> = self.remove_send_keys.into_iter().collect();
        if removed
            .last()
            .is_some_and(|&index| index >= prior.send_keys.len())
        {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "要删除的 SendKey 不存在。",
            ));
        }
        let mut send_keys: Vec<_> = prior
            .send_keys
            .iter()
            .enumerate()
            .filter(|(index, _)| !removed.contains(index))
            .map(|(_, key)| key.clone())
            .collect();
        for key in self.add_send_keys {
            if !send_keys.contains(&key) {
                send_keys.push(key);
            }
        }
        Ok(Settings {
            enabled: self.enabled,
            send_keys,
        })
    }
}

impl Settings {
    pub(super) fn validate(&self) -> Result<(), ApiError> {
        if self.enabled && self.send_keys.is_empty() {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "启用 Server酱时至少添加一个 SendKey。",
            ));
        }
        if self.send_keys.len() > 16 {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "Server酱最多可保存 16 个 SendKey。",
            ));
        }
        let mut seen = BTreeSet::new();
        if self
            .send_keys
            .iter()
            .any(|key| endpoint(key).is_none() || !seen.insert(key))
        {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "请填写有效且不重复的 Server酱 Turbo 或 Server酱³ SendKey。",
            ));
        }
        Ok(())
    }
}

pub(super) fn mask(key: &str) -> String {
    if key.len() < 14 || !key.is_ascii() {
        return "****".into();
    }
    format!("{}****{}", &key[..6], &key[key.len() - 4..])
}

fn endpoint(key: &str) -> Option<String> {
    fn valid_suffix(suffix: &str) -> bool {
        !suffix.is_empty()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }
    if key.len() > 250 {
        return None;
    }
    if key.strip_prefix("SCT").is_some_and(valid_suffix) {
        return Some(format!("https://sctapi.ftqq.com/{key}.send"));
    }
    let (uid, suffix) = key.strip_prefix("sctp")?.split_once('t')?;
    if uid.is_empty()
        || uid.len() > 20
        || !uid.bytes().all(|byte| byte.is_ascii_digit())
        || !valid_suffix(suffix)
    {
        return None;
    }
    Some(format!("https://{uid}.push.ft07.com/send/{key}.send"))
}

fn client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
}

pub(super) async fn run(send_key: String, mut alerts: mpsc::Receiver<Alert>, state: State) {
    let (Some(url), Ok(client)) = (endpoint(&send_key), client()) else {
        state.set_connection("unavailable");
        return;
    };
    while let Some(alert) = alerts.recv().await {
        if alert.expired() {
            state.dropped();
        } else {
            state.delivery(deliver(&client, &url, &alert).await);
        }
    }
}

async fn deliver(client: &reqwest::Client, url: &str, alert: &Alert) -> &'static str {
    let Ok(mut response) = client
        .post(url)
        .json(&json!({"title":alert.title,"desp":alert.description}))
        .send()
        .await
    else {
        return "network_error";
    };
    if !response.status().is_success() {
        return "rejected";
    }
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if body.len() + chunk.len() <= 16 * 1024 => {
                body.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            Ok(Some(_)) => return "rejected",
            Err(_) => return "network_error",
        }
    }
    if serde_json::from_slice::<Value>(&body).is_ok_and(|reply| reply["code"] == 0) {
        "accepted"
    } else {
        "rejected"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    #[test]
    fn supported_keys_choose_the_official_endpoint() {
        assert_eq!(
            endpoint("SCTtest").as_deref(),
            Some("https://sctapi.ftqq.com/SCTtest.send")
        );
        assert_eq!(
            endpoint("sctp123ttest").as_deref(),
            Some("https://123.push.ft07.com/send/sctp123ttest.send")
        );
        for key in ["SCT", "SCT/xx", "sctp1.example.comtA", "sctp1t", "sctpxtA"] {
            assert!(endpoint(key).is_none(), "{key}");
        }
        assert_eq!(mask("SCTa"), "****");
        assert_eq!(mask("sctp123tPrivate9876"), "sctp12****9876");
    }

    #[tokio::test]
    async fn posts_alert_and_requires_application_success_without_redirecting() {
        for (reply, expected) in [
            (
                "200 OK\r\nContent-Length: 10\r\n\r\n{\"code\":0}",
                "accepted",
            ),
            (
                "200 OK\r\nContent-Length: 10\r\n\r\n{\"code\":1}",
                "rejected",
            ),
            (
                "302 Found\r\nContent-Length: 0\r\nLocation: http://127.0.0.1:1/\r\n\r\n",
                "rejected",
            ),
        ] {
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/test.send", server.local_addr().unwrap());
            let fake = std::thread::spawn(move || {
                let (mut stream, _) = server.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, "POST /test.send HTTP/1.1\r\n");
                let mut length = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("content-length: ") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&body).unwrap(),
                    json!({"title":"标题","desp":"详情"})
                );
                write!(stream, "HTTP/1.1 {reply}").unwrap();
            });
            let alert = Alert {
                profile: None,
                title: "标题".into(),
                description: "详情".into(),
                created: Instant::now(),
            };
            assert_eq!(deliver(&client().unwrap(), &url, &alert).await, expected);
            fake.join().unwrap();
        }
    }
}
