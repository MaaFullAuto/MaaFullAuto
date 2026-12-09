//! Minimal client for submitting Arknights gacha analysis jobs to arkgacha.kwer.top.
use crate::{AuthInfo, Client, ClientOptions, Error, Result, bounded_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

pub const DEFAULT_ARKGACHA_BASE: &str = "https://arkgacha.kwer.top";
pub const DEFAULT_ENDGACHA_BASE: &str = "https://endgacha.kwer.top";
const MAX_POLL_ATTEMPTS: usize = 30;
const RESPONSE_BUDGET: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArkGachaOutcome {
    pub queue_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndGachaOutcome {
    NoEndfieldAccount,
    Uploaded(ArkGachaOutcome),
}

#[derive(Debug)]
enum SubmitError {
    TokenExpired(String),
    Other(Error),
}

async fn post_json(
    http: &reqwest::Client,
    url: &str,
    body: &Value,
) -> std::result::Result<Value, SubmitError> {
    let response = http
        .post(url)
        .json(body)
        .send()
        .await
        .map_err(|e| SubmitError::Other(Error::from(e)))?;
    bounded_json(response, RESPONSE_BUDGET)
        .await
        .map_err(SubmitError::Other)
}

fn classify_api_error(reply: &Value) -> SubmitError {
    let msg = reply["msg"].as_str().unwrap_or("unknown error");
    let tip = reply["data"]["tip"].as_str();
    let detail = match tip {
        Some(t) if !t.is_empty() => format!("{msg}（{t}）"),
        _ => msg.to_owned(),
    };
    if msg.contains("token") || msg.contains("Token") || msg.contains("失效") {
        SubmitError::TokenExpired(detail)
    } else {
        SubmitError::Other(Error::Data(detail))
    }
}

async fn submit_and_poll(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    poll_interval: Duration,
) -> std::result::Result<ArkGachaOutcome, SubmitError> {
    let base = base_url.trim_end_matches('/');
    let submit_url = format!("{base}/backend/analyze/submit");
    let query_url = format!("{base}/backend/analyze/query");

    let sub = post_json(
        http,
        &submit_url,
        &json!({
            "token": token,
            "autoLogout": false,
            "fixRecord": false,
        }),
    )
    .await?;
    if sub["code"].as_i64() != Some(200) {
        return Err(classify_api_error(&sub));
    }
    let queue_id = sub["data"]["queueId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SubmitError::Other(Error::Data("missing queueId".into())))?
        .to_owned();

    for _ in 0..MAX_POLL_ATTEMPTS {
        if !poll_interval.is_zero() {
            tokio::time::sleep(poll_interval).await;
        }
        let query = post_json(http, &query_url, &json!({ "queueId": queue_id })).await?;
        if query["code"].as_i64() != Some(200) {
            return Err(classify_api_error(&query));
        }
        match query["data"]["status"].as_str() {
            Some("done" | "finished" | "success") => return Ok(ArkGachaOutcome { queue_id }),
            Some("waiting" | "processing" | "pending" | "queued" | "running") | None => continue,
            Some(other) => {
                return Err(SubmitError::Other(Error::Data(format!(
                    "unexpected arkgacha status: {other}"
                ))));
            }
        }
    }
    Err(SubmitError::Other(Error::Data(
        "arkgacha poll timed out".into(),
    )))
}

impl AuthInfo {
    /// Submit this account's Hypergryph token to arkgacha.kwer.top and wait for analysis completion.
    /// Automatically refreshes `self.token` via saved phone/password once if arkgacha reports token expiry.
    pub async fn upload_arkgacha(
        &mut self,
        options: ClientOptions,
        base_url: &str,
    ) -> Result<ArkGachaOutcome> {
        self.validate()?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()?;

        if self.token.as_deref().unwrap_or("").is_empty() {
            self.refresh_account_token(options.clone()).await?;
        }
        let token = self
            .token
            .clone()
            .ok_or(Error::Auth("missing Hypergryph account token"))?;

        let poll_interval = Duration::from_secs(2);
        match submit_and_poll(&http, base_url, &token, poll_interval).await {
            Ok(outcome) => Ok(outcome),
            Err(SubmitError::TokenExpired(msg)) => {
                if self.phone.is_some() && self.password.is_some() {
                    self.refresh_account_token(options).await?;
                    let refreshed = self
                        .token
                        .clone()
                        .ok_or(Error::Auth("failed to refresh account token"))?;
                    submit_and_poll(&http, base_url, &refreshed, poll_interval)
                        .await
                        .map_err(|e| match e {
                            SubmitError::TokenExpired(m) => Error::Data(m),
                            SubmitError::Other(err) => err,
                        })
                } else {
                    Err(Error::Data(msg))
                }
            }
            Err(SubmitError::Other(err)) => Err(err),
        }
    }

    /// Check Skland bindings for Endfield roles first; if no Endfield role is bound, returns
    /// `Ok(EndGachaOutcome::NoEndfieldAccount)` instead of submitting to endgacha.kwer.top.
    /// Otherwise submits the Hypergryph token to `base_url` and waits for completion.
    pub async fn upload_endgacha(
        &mut self,
        options: ClientOptions,
        base_url: &str,
    ) -> Result<EndGachaOutcome> {
        let mut client = self.full_auth(options.clone()).await?;
        let roles = client.endfield_roles().await?;
        if roles.is_empty() {
            return Ok(EndGachaOutcome::NoEndfieldAccount);
        }
        self.upload_arkgacha(options, base_url)
            .await
            .map(EndGachaOutcome::Uploaded)
    }

    async fn refresh_account_token(&mut self, options: ClientOptions) -> Result<()> {
        let (Some(phone), Some(password)) = (self.phone.as_deref(), self.password.as_deref())
        else {
            return Err(Error::Auth("missing phone/password to refresh token"));
        };
        let mut client = Client::new(options)?;
        let token = client.token_from_phone_password(phone, password).await?;
        self.token = Some(token);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn spawn_mock_server(
        responses: Vec<&'static str>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let mut captured = Vec::new();
            for body in responses {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).expect("read");
                captured.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(reply.as_bytes()).expect("write");
            }
            captured
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn submit_and_poll_succeeds_after_processing() {
        let (base_url, handle) = spawn_mock_server(vec![
            r#"{"code":200,"msg":"success","data":{"queueId":"q-123"}}"#,
            r#"{"code":200,"msg":"success","data":{"status":"processing"}}"#,
            r#"{"code":200,"msg":"success","data":{"status":"done"}}"#,
        ]);
        let http = reqwest::Client::new();
        let outcome = submit_and_poll(&http, &base_url, "test-token", Duration::ZERO)
            .await
            .expect("upload should succeed");
        assert_eq!(outcome.queue_id, "q-123");
        let reqs = handle.join().expect("server thread");
        assert_eq!(reqs.len(), 3);
        assert!(reqs[0].contains("POST /backend/analyze/submit"));
        assert!(reqs[0].contains(r#""autoLogout":false"#));
        assert!(reqs[0].contains(r#""fixRecord":false"#));
        assert!(reqs[1].contains("POST /backend/analyze/query"));
        assert!(reqs[1].contains(r#""queueId":"q-123""#));
    }

    #[tokio::test]
    async fn submit_and_poll_classifies_expired_token() {
        let (base_url, handle) = spawn_mock_server(vec![
            r#"{"code":200,"msg":"success","data":{"queueId":"q-exp"}}"#,
            r#"{"code":400,"msg":"token失效","data":{"tip":"请重新登录"}}"#,
        ]);
        let http = reqwest::Client::new();
        let err = submit_and_poll(&http, &base_url, "bad-token", Duration::ZERO)
            .await
            .expect_err("expired token should fail");
        match err {
            SubmitError::TokenExpired(msg) => {
                assert!(msg.contains("token失效"));
                assert!(msg.contains("请重新登录"));
            }
            SubmitError::Other(other) => panic!("expected TokenExpired, got {other}"),
        }
        handle.join().expect("server thread");
    }
}
