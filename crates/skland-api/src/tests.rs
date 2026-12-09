use super::*;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
};
struct FixedClock;
impl Clock for FixedClock {
    fn now(&self) -> i64 {
        1700000000
    }
}
fn mock(
    responses: Vec<(u16, Value)>,
) -> (
    ClientOptions,
    Arc<Mutex<Vec<String>>>,
    std::thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let r = recorded.clone();
    let thread = std::thread::spawn(move || {
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut b = [0; 4096];
                let n = stream.read(&mut b).unwrap();
                if n == 0 {
                    break;
                }
                bytes.extend_from_slice(&b[..n]);
                if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let len = headers
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            r.lock().unwrap().push(String::from_utf8(bytes).unwrap());
            let body = body.to_string();
            write!(stream,"HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    (
        ClientOptions {
            endpoints: Endpoints {
                account: base.clone(),
                skland: base.clone(),
                device: format!("{base}/device"),
            },
            clock: Arc::new(FixedClock),
            device_id: Some("Btest-device".into()),
        },
        recorded,
        thread,
    )
}
fn ok(data: Value) -> (u16, Value) {
    (200, json!({"code":0,"data":data}))
}
#[test]
fn signature_vector() {
    assert_eq!(
        sign_request(
            "test-token",
            "/api/v1/game/player/info",
            "uid=123%2B45",
            1700000000,
            "Btest-device"
        ),
        "b4f783e547c340880c5e06320d7b32e3"
    );
}
#[test]
fn auth_validation() {
    assert!(AuthInfo::default().validate().is_err());
    assert!(
        AuthInfo {
            phone: Some("12345678901".into()),
            ..Default::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        AuthInfo {
            cred: Some("c".repeat(32)),
            ..Default::default()
        }
        .validate()
        .is_ok()
    );
}
#[tokio::test]
async fn refresh_check_and_encoded_queries() {
    let (options, requests, t) = mock(vec![
        ok(json!({"token":"test-token"})),
        ok(json!({"uid":"user"})),
        ok(json!({"items":[]})),
    ]);
    let mut auth = AuthInfo {
        cred: Some("c".repeat(32)),
        ..Default::default()
    };
    let mut client = auth.full_auth(options).await.unwrap();
    let value = client.cultivate("123+45").await.unwrap();
    assert!(value["items"].is_array());
    t.join().unwrap();
    let requests = requests.lock().unwrap();
    assert!(requests[0].contains("/api/v1/auth/refresh"));
    assert!(!requests[0].contains("sign:"));
    assert!(requests[1].contains("sign:"));
    assert!(requests[2].contains("uid=123%2B45"));
}
#[tokio::test]
async fn login_fallback_commits_only_validated_secrets() {
    let (options, requests, t) = mock(vec![
        ok(json!({"token":"bad-session"})),
        (200, json!({"code":10002})),
        ok(json!({"code":"grant"})),
        ok(json!({"cred":"new-cred","token":"new-signing-token"})),
        ok(json!({})),
    ]);
    let mut auth = AuthInfo {
        cred: Some("c".repeat(32)),
        token: Some("t".repeat(24)),
        ..Default::default()
    };
    auth.full_auth(options).await.unwrap();
    t.join().unwrap();
    assert_eq!(auth.cred.as_deref(), Some("new-cred"));
    let requests = requests.lock().unwrap();
    assert!(requests[2].contains("/user/oauth2/v2/grant"));
    assert!(!requests[2].contains("cred:"));
    assert!(requests[3].contains("\"kind\":1"));
}
#[tokio::test]
async fn service_failures_never_fall_back_or_mutate() {
    let (options, requests, t) = mock(vec![(503, json!({"code":10002,"message":"secret"}))]);
    let mut auth = AuthInfo {
        cred: Some("c".repeat(32)),
        token: Some("t".repeat(24)),
        ..Default::default()
    };
    let err = auth.full_auth(options).await.err().unwrap();
    t.join().unwrap();
    assert!(!err.to_string().contains("secret"));
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert_eq!(auth.cred, Some("c".repeat(32)));
}
#[tokio::test]
async fn device_exchange_validates_response() {
    let (options, requests, t) = mock(vec![(
        200,
        json!({"code":1100,"detail":{"deviceId":"sample"}}),
    )]);
    let did = device::fetch_device_id(
        &reqwest::Client::new(),
        &options.endpoints.device,
        1700000000,
    )
    .await
    .unwrap();
    t.join().unwrap();
    assert_eq!(did, "Bsample");
    let requests = requests.lock().unwrap();
    assert!(requests[0].contains("\"compress\":2"));
    assert!(requests[0].contains("\"encode\":5"));
}
#[tokio::test]
async fn cached_device_id_reuses_single_fetch_across_clients() {
    let (mut options, requests, t) = mock(vec![
        ok(json!({"token":"t1"})),
        (200, json!({"code":1100,"detail":{"deviceId":"cached123"}})),
        ok(json!({"uid":"u1"})),
        ok(json!({"token":"t2"})),
        ok(json!({"uid":"u2"})),
    ]);
    options.device_id = None;
    let mut a1 = AuthInfo {
        cred: Some("c".repeat(32)),
        ..Default::default()
    };
    let mut a2 = AuthInfo {
        cred: Some("d".repeat(32)),
        ..Default::default()
    };
    a1.full_auth(options.clone()).await.unwrap();
    a2.full_auth(options).await.unwrap();
    t.join().unwrap();
    let requests = requests.lock().unwrap();
    let device_hits = requests
        .iter()
        .filter(|r| r.starts_with("POST /device "))
        .count();
    assert_eq!(device_hits, 1);
    assert!(
        requests
            .iter()
            .filter(|r| r.contains("did: Bcached123") || r.contains("dId: Bcached123"))
            .count()
            == 2
    );
}
fn character() -> CharacterInfo {
    CharacterInfo {
        name: "test".into(),
        uid: "1".into(),
        cultivate: json!({"items":[{"id":"3003","count":25},{"id":"unknown","count":9}],"characters":[{"id":"char_1001_amiya2","evolvePhase":2,"skills":[{"level":0}]}]}),
        player_info: json!({"status":{"storeTs":1000,"ap":{"lastApAddTime":1000,"current":10,"max":100,"completeRecoveryTime":33400}},"routine":{"daily":{"current":10,"total":100},"weekly":{"current":20,"total":500}},"campaign":{"reward":{"current":500,"total":1800}},"tower":{"reward":{"higherItem":{"current":1,"total":60},"lowerItem":{"current":2,"total":24},"termTs":99999}},"recruit":[{"state":0},{"state":2,"finishTs":4000}],"charInfoMap":{"amiya":{"id":"char_1001_amiya2","name":"阿米娅"}},"building":{"hire":{"refreshCount":1,"completeWorkTime":1500},"labor":{"value":10,"maxValue":200,"remainSecs":1900},"tiredChars":[{"charId":"char_1001_amiya2"}],"training":{"trainee":{"charId":"char_1001_amiya2","targetSkill":0},"trainer":null,"speed":1.0,"remainPoint":30000,"remainSecs":28000}}}),
    }
}
#[test]
fn inventory_accepts_decimal_strings_and_rejects_invalid_counts() {
    let mut c = character();
    c.cultivate["items"] = json!([
        {"id":"3003","count":"25"},
        {"id":"unknown","count":9},
        {"id":"zero","count":"0"}
    ]);
    assert_eq!(c.inventory().unwrap()["unknown"], 9);
    assert_eq!(c.inventory().unwrap()["zero"], 0);
    assert_eq!(c.depot().unwrap()["赤金"], 25);
    for invalid in [
        json!(null),
        json!(true),
        json!(1.5),
        json!("1.5"),
        json!(""),
        json!("invalid"),
        json!("9223372036854775808"),
        json!(9223372036854775808_u64),
    ] {
        c.cultivate["items"][0]["count"] = invalid;
        assert!(c.inventory().is_err());
    }
    c.cultivate["items"] = json!([{"id":"3003"}]);
    assert!(c.inventory().is_err());
}
#[test]
fn observations_use_store_time_and_request_time_correctly() {
    let c = character();
    let o = c.overview(2000).unwrap();
    assert_eq!(c.depot().unwrap()["赤金"], 25);
    assert_eq!(c.inventory().unwrap()["unknown"], 9);
    assert_eq!(o.sanity.sanity.current, 12);
    assert_eq!(o.infrast.drones.current, 110);
    assert_eq!(o.infrast.drones_full_in, 900);
    let m = o.infrast.mastery.unwrap();
    assert_eq!(m.remain_seconds, 28000);
    assert_eq!(m.progress.current, 1041);
    assert_eq!(m.trainee_name, "阿米娅(近卫)");
    assert_eq!(o.recruit.refresh.current, 2);
    assert_eq!(o.recruit.recruits[1].finish_at, Some(4000));
    assert_eq!(o.routine.annihilation.current, 500);
}
#[test]
fn overcap_and_missing_data() {
    let mut c = character();
    c.player_info["status"]["ap"]["current"] = json!(120);
    assert_eq!(c.sanity(99999).unwrap().sanity.current, 120);
    c.cultivate = json!({});
    assert!(c.depot().is_err());
    assert!(
        CharacterInfo {
            name: "".into(),
            uid: "".into(),
            cultivate: json!({}),
            player_info: json!({})
        }
        .overview(0)
        .is_err()
    );
}
#[test]
fn monday_reset_boundary() {
    let monday = chrono::DateTime::parse_from_rfc3339("2026-11-16T04:00:00+08:00")
        .unwrap()
        .timestamp();
    assert_eq!(annihilation_reset_at(monday - 1), monday);
    assert_eq!(annihilation_reset_at(monday), monday + 7 * 86400);
}
#[test]
fn role_selection() {
    let b: Vec<Binding> = serde_json::from_value(
        json!([{"uid":"1","nickName":"Doctor"},{"uid":"2","channelName":"bilibili"}]),
    )
    .unwrap();
    assert_eq!(Binding::select(&b, Some("DOCTOR")).unwrap().uid, "1");
    assert!(Binding::select(&b, Some("absent")).is_err());
    assert_eq!(Binding::select(&b, None).unwrap().uid, "1");
}
#[test]
fn upstream_device_crypto_vectors() {
    // Generated by the frozen SDK sm.py, without invoking get_d_id or HTTP.
    assert_eq!(
        device::des_encrypt("default", b"uy7mzc4h").unwrap(),
        "Xoz/PL65pzA="
    );
    assert_eq!(
        device::des_encrypt("-480", b"1uv05lj5").unwrap(),
        "ZiEGW6ynU0Q="
    );
    assert_eq!(
        device::aes_encrypt(b"hello world", b"0123456789abcdef").unwrap(),
        "b69e15fb926d8abb317791b3243bc539"
    );
}
#[tokio::test]
async fn grant_rejection_falls_back_to_password() {
    let (options, requests, t) = mock(vec![
        (401, json!({"status":3})),
        ok(json!({"token":"p".repeat(24)})),
        ok(json!({"code":"grant"})),
        ok(json!({"cred":"n".repeat(32),"token":"sign-key"})),
        ok(json!({})),
    ]);
    let mut auth = AuthInfo {
        phone: Some("13800000000".into()),
        password: Some("test".into()),
        token: Some("t".repeat(24)),
        cred: None,
    };
    auth.full_auth(options).await.unwrap();
    t.join().unwrap();
    assert_eq!(auth.token, Some("p".repeat(24)));
    let r = requests.lock().unwrap();
    assert!(r[1].contains("/user/auth/v1/token_by_phone_password"));
}
#[tokio::test]
async fn binding_filter_and_character_data_endpoints() {
    let (options, requests, t) = mock(vec![
        ok(
            json!({"list":[{"appCode":"other","bindingList":[{"uid":"99"}]},{"appCode":"arknights","bindingList":[{"uid":"123","nickName":"Doctor"}]}]}),
        ),
        ok(json!({"items":[],"characters":[]})),
        ok(json!({"status":{"storeTs":10}})),
    ]);
    let mut client = Client::new(options).unwrap();
    let roles = client.binding_list(Some("arknights")).await.unwrap();
    assert_eq!(roles.len(), 1);
    let info = client.load_character("test", &roles[0]).await.unwrap();
    assert_eq!(info.player_info["status"]["storeTs"], 10);
    assert!(info.depot().unwrap().is_empty());
    t.join().unwrap();
    let r = requests.lock().unwrap();
    assert!(r[1].contains("/api/v1/game/cultivate/player?uid=123"));
    assert!(r[2].contains("/api/v1/game/player/info?uid=123"));
}
#[tokio::test]
async fn malformed_data_does_not_become_empty_inventory() {
    let (options, _, t) = mock(vec![ok(json!({"token":"key"})), ok(json!({}))]);
    let mut client = Client::new(options).unwrap();
    client.set_cred(&"c".repeat(32)).await.unwrap();
    let value = client.cultivate("1").await.unwrap();
    t.join().unwrap();
    let c = CharacterInfo {
        name: "test".into(),
        uid: "1".into(),
        cultivate: value,
        player_info: json!({}),
    };
    assert!(c.depot().is_err());
}
#[tokio::test]
async fn invalid_json_stops_authentication() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let t = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut b = [0; 2048];
        let count = s.read(&mut b).unwrap();
        assert!(count > 0);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret")
            .unwrap();
    });
    let options = ClientOptions {
        endpoints: Endpoints {
            skland: base,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut auth = AuthInfo {
        cred: Some("c".repeat(32)),
        token: Some("t".repeat(24)),
        ..Default::default()
    };
    let error = auth.full_auth(options).await.err().unwrap();
    t.join().unwrap();
    assert!(!format!("{error:?}").contains("secret"));
}

#[tokio::test]
async fn response_budget_counts_decoded_gzip_and_chunked_bytes() {
    use std::io::Write;
    for gzip in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let payload = json!({"private":"secret-fixture".repeat(200)})
            .to_string()
            .into_bytes();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            assert!(stream.read(&mut request).unwrap() > 0);
            let bytes = if gzip {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(&payload).unwrap();
                encoder.finish().unwrap()
            } else {
                payload
            };
            let encoding = if gzip {
                "Content-Encoding: gzip\r\n"
            } else {
                ""
            };
            write!(stream,"HTTP/1.1 200 OK\r\n{encoding}Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",bytes.len()).unwrap();
            stream.write_all(&bytes).unwrap();
            stream.write_all(b"\r\n0\r\n\r\n").unwrap();
        });
        let response = reqwest::Client::new().get(url).send().await.unwrap();
        let error = crate::bounded_json(response, 1024).await.unwrap_err();
        thread.join().unwrap();
        assert!(matches!(error, Error::Data(_)));
        assert!(!format!("{error:?}").contains("secret-fixture"));
    }
}
#[tokio::test]
async fn declared_response_over_budget_does_not_fall_back_or_mutate_auth() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        assert!(stream.read(&mut request).unwrap() > 0);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            32 * 1024 * 1024 + 1
        )
        .unwrap();
    });
    let options = ClientOptions {
        endpoints: Endpoints {
            account: base.clone(),
            skland: base.clone(),
            device: base,
        },
        device_id: Some("fixture".into()),
        clock: Arc::new(FixedClock),
    };
    let mut auth = AuthInfo {
        cred: Some("c".repeat(32)),
        token: Some("t".repeat(24)),
        ..Default::default()
    };
    let before = serde_json::to_vec(&auth).unwrap();
    let error = auth.full_auth(options).await.err().unwrap();
    thread.join().unwrap();
    assert!(matches!(error, Error::Data(_)));
    assert_eq!(before, serde_json::to_vec(&auth).unwrap());
}

#[tokio::test]
async fn endfield_roles_and_checkin_skip_or_post() {
    let (options, requests, t) = mock(vec![
        ok(json!({
            "list": [
                {"appCode": "endfield", "bindingList": [{"uid": "u1", "roles": []}]}
            ]
        })),
        ok(json!({
            "list": [
                {"appCode": "endfield", "bindingList": [{"uid": "u2", "roles": [
                    {"roleId": "1000000001", "serverId": "1", "nickname": "DoctorA"}
                ]}]}
            ]
        })),
        ok(json!({"hasToday": true})),
        ok(json!({"hasToday": false})),
        ok(json!({
            "awardIds": [{"id": "a1"}],
            "resourceInfoMap": {"a1": {"name": "折金票", "count": 5000}}
        })),
    ]);
    let mut client = Client::new(options).unwrap();
    let empty_roles = client.endfield_roles().await.unwrap();
    assert!(empty_roles.is_empty());

    let roles = client.endfield_roles().await.unwrap();
    assert_eq!(roles.len(), 1);
    assert_eq!(roles[0].role_id, "1000000001");
    assert_eq!(roles[0].server_id, "1");
    assert_eq!(roles[0].nickname, "DoctorA");

    let skipped = client.checkin_endfield_if_needed(&roles[0]).await.unwrap();
    assert!(skipped.already_checked_in);
    assert!(skipped.awards.is_empty());

    let signed = client.checkin_endfield_if_needed(&roles[0]).await.unwrap();
    assert!(!signed.already_checked_in);
    assert_eq!(signed.awards.len(), 1);
    assert_eq!(signed.awards[0].name, "折金票");
    assert_eq!(signed.awards[0].count, 5000);

    t.join().unwrap();
    let r = requests.lock().unwrap();
    assert!(r[2].contains("GET /web/v1/game/endfield/attendance"));
    assert!(
        r[2].to_ascii_lowercase()
            .contains("sk-game-role: 3_1000000001_1")
    );
    assert!(r[4].contains("POST /web/v1/game/endfield/attendance"));
    assert!(
        r[4].to_ascii_lowercase()
            .contains("sk-game-role: 3_1000000001_1")
    );
}
