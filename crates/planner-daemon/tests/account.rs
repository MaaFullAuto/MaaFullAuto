#![cfg(windows)]
use planner_core::config::Snapshot;
use planner_daemon::account::{self, NativeSource, Source};
use planner_runtime::cancellation::Cancellation;
use serde_json::{Value, json};
use skland_api::{ClientOptions, Endpoints};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
struct Clock;
impl skland_api::Clock for Clock {
    fn now(&self) -> i64 {
        2000
    }
}
fn mock(responses: Vec<(u16, Value)>) -> (NativeSource, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let mut paths = vec![];
        for (status, value) in responses {
            let start = Instant::now();
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            start.elapsed() < Duration::from_secs(10),
                            "mock request timed out"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fixture listener {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = vec![];
            loop {
                let mut block = [0; 4096];
                let count = stream.read(&mut block).unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&block[..count]);
                if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&bytes[..end]);
                    let length = header
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|n| n.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        paths.push(
                            header
                                .lines()
                                .next()
                                .unwrap()
                                .split_whitespace()
                                .nth(1)
                                .unwrap()
                                .to_owned(),
                        );
                        break;
                    }
                }
            }
            let body = value.to_string();
            write!(stream,"HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
        paths
    });
    (
        NativeSource {
            options: ClientOptions {
                endpoints: Endpoints {
                    account: base.clone(),
                    skland: base.clone(),
                    device: format!("{base}/device"),
                },
                clock: Arc::new(Clock),
                device_id: Some("fixture-device".into()),
            },
        },
        thread,
    )
}
fn setup(root: &Path) -> Snapshot {
    fs::create_dir(root.join("auth")).unwrap();
    let documents = planner_core::config::workspace::Documents {
        daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
        accounts: [(
            "fixture".into(),
            "name='fixture'\nenabled=true\ncharacter='STRASSE'\n".into(),
        )]
        .into(),
    };
    let snapshot =
        Snapshot::parse(&documents.encode().unwrap(), &root.join("config.toml")).unwrap();
    fs::write(
        root.join("auth/fixture.json"),
        json!({"token":"t".repeat(24)}).to_string(),
    )
    .unwrap();
    snapshot
}
fn ok(value: Value) -> (u16, Value) {
    (200, json!({"code":0,"data":value}))
}
fn player() -> Value {
    json!({"status":{"storeTs":1000,"ap":{"lastApAddTime":1000,"current":10,"max":100,"completeRecoveryTime":33400}},"routine":{"daily":{"current":10,"total":100},"weekly":{"current":20,"total":500}},"campaign":{"reward":{"current":500,"total":1800}},"tower":{"reward":{"higherItem":{"current":1,"total":60},"lowerItem":{"current":2,"total":24},"termTs":99999}},"recruit":[],"charInfoMap":{},"building":{"hire":{"refreshCount":1,"completeWorkTime":1500},"labor":{"value":10,"maxValue":200,"remainSecs":1900},"tiredChars":[],"training":{"trainee":null}}})
}
fn success(player: Value) -> Vec<(u16, Value)> {
    vec![
        ok(json!({"code":"grant"})),
        ok(json!({"cred":"c".repeat(32),"token":"signing"})),
        ok(json!({})),
        ok(json!({"list":[{"appCode":"arknights","bindingList":[
            {"uid":"2","nickName":"Straße","channelMasterId":"2","channelName":"bilibili"},
            {"uid":"1","nickName":"Straße","channelMasterId":"1","channelName":"官服"}
        ]}]})),
        ok(json!({"items":[{"id":"3003","count":25}],"characters":[]})),
        ok(player),
    ]
}
#[test]
fn native_account_fetch_persists_validated_auth_atomically_and_produces_real_typed_context() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = setup(root.path());
    let (source, thread) = mock(success(player()));
    let observed = source
        .fetch(&snapshot, "fixture", 2000, &Cancellation::new())
        .unwrap();
    let paths = thread.join().unwrap();
    assert_eq!(paths.len(), 6);
    assert!(paths[4..].iter().all(|path| path.ends_with("uid=1")));
    assert_eq!(observed.character_name, "Straße");
    assert_eq!(observed.store_ts, 1000);
    let context = observed.context().unwrap();
    assert_eq!(context["inventory"]["3003"], 25);
    assert_eq!(context["overview"]["sanity"]["sanity"]["current"], 12);
    let saved: skland_api::AuthInfo =
        serde_json::from_slice(&fs::read(root.path().join("auth/fixture.json")).unwrap()).unwrap();
    assert!(saved.cred.is_some());
    assert_eq!(fs::read_dir(root.path().join("auth")).unwrap().count(), 2);
    assert!(!context.to_string().contains("signing"));
    assert!(!context.to_string().contains("password"));
}
#[test]
fn auth_failure_keeps_original_private_file_and_missing_store_time_is_not_fresh_evidence() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = setup(root.path());
    let path = root.path().join("auth/fixture.json");
    let original = fs::read(&path).unwrap();
    let (source, thread) = mock(vec![(
        503,
        json!({"code":1,"message":"private-secret-fixture"}),
    )]);
    let error = source
        .fetch(&snapshot, "fixture", 2000, &Cancellation::new())
        .err()
        .unwrap();
    thread.join().unwrap();
    assert!(matches!(error, account::Error::Authentication));
    assert!(!error.to_string().contains("private-secret-fixture"));
    assert_eq!(original, fs::read(&path).unwrap());
    let mut missing = player();
    missing["status"].as_object_mut().unwrap().remove("storeTs");
    let (source, thread) = mock(success(missing));
    assert!(matches!(
        source.fetch(&snapshot, "fixture", 2000, &Cancellation::new()),
        Err(account::Error::Observation)
    ));
    thread.join().unwrap();
    let updated: skland_api::AuthInfo = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(updated.cred.is_some());
}
#[test]
fn shared_auth_lock_wait_is_cancellable_and_oversized_auth_is_rejected_before_network() {
    use fs2::FileExt;
    let root = tempfile::tempdir().unwrap();
    let snapshot = setup(root.path());
    let path = root.path().join("auth/fixture.auth-lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    lock.lock_exclusive().unwrap();
    let cancel = Arc::new(Cancellation::new());
    let flag = cancel.clone();
    let thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        flag.cancel();
    });
    let start = Instant::now();
    assert!(matches!(
        offline().fetch(&snapshot, "fixture", 2000, &cancel),
        Err(account::Error::Cancelled)
    ));
    thread.join().unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    drop(lock);
    fs::write(root.path().join("auth/fixture.json"), vec![b' '; 65537]).unwrap();
    assert!(matches!(
        offline().fetch(&snapshot, "fixture", 2000, &Cancellation::new()),
        Err(account::Error::Storage)
    ));
}
fn offline() -> NativeSource {
    NativeSource {
        options: ClientOptions {
            endpoints: Endpoints {
                account: "http://127.0.0.1:1".into(),
                skland: "http://127.0.0.1:1".into(),
                device: "http://127.0.0.1:1".into(),
            },
            clock: Arc::new(Clock),
            device_id: Some("fixture-device".into()),
        },
    }
}
