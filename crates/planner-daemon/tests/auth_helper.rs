#![cfg(windows)]
use planner_daemon::auth_helper::{self, Code, Request};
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
fn mock(responses: Vec<(u16, Value)>) -> (ClientOptions, std::thread::JoinHandle<Vec<String>>) {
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
        ClientOptions {
            endpoints: Endpoints {
                account: base.clone(),
                skland: base.clone(),
                device: format!("{base}/device"),
            },
            clock: Arc::new(Clock),
            device_id: Some("fixture-device".into()),
        },
        thread,
    )
}

fn request(root: &Path, name: &str) -> Request {
    Request {
        phone: "13800000000".into(),
        password: "private-password-fixture".into(),
        auth_dir: root.join("auth"),
        profile: name.into(),
        replace_existing: false,
    }
}
fn success() -> Vec<(u16, Value)> {
    [
        json!({"token":"t".repeat(24)}),
        json!({"code":"grant"}),
        json!({"cred":"c".repeat(32),"token":"signing"}),
        json!({}),
    ]
    .into_iter()
    .map(|data| (200, json!({"code":0,"data":data})))
    .collect()
}
#[test]
fn validated_login_saves_the_complete_private_credential_and_returns_only_its_reference() {
    let root = tempfile::tempdir().unwrap();
    let (options, server) = mock(success());
    let response = auth_helper::authenticate(
        request(root.path(), "new-guid"),
        options,
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(server.join().unwrap().len(), 4);
    let output = serde_json::to_value(response).unwrap();
    assert_eq!(output["ok"], true);
    assert_eq!(output["profile"], "new-guid");
    assert_eq!(output.as_object().unwrap().len(), 3);
    let bytes = fs::read(root.path().join("auth/new-guid.json")).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved.as_object().unwrap().len(), 4);
    assert_eq!(saved["phone"], "13800000000");
    assert_eq!(saved["password"], "private-password-fixture");
    assert_eq!(saved["token"], "t".repeat(24));
    assert_eq!(saved["cred"], "c".repeat(32));
    let response = output.to_string();
    for secret in saved.as_object().unwrap().values() {
        assert!(!response.contains(secret.as_str().unwrap()));
    }
    assert!(!String::from_utf8(bytes).unwrap().contains("signing"));
}
#[test]
fn failures_preserve_existing_auth_and_do_not_leave_pending_files() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("auth")).unwrap();
    let old = root.path().join("auth/old.json");
    fs::write(&old, "existing-private-fixture").unwrap();
    assert_eq!(
        auth_helper::authenticate(
            request(root.path(), "old"),
            Default::default(),
            Duration::from_secs(1)
        )
        .err(),
        Some(Code::Conflict)
    );
    let (options, server) = mock(vec![(
        403,
        json!({"code":1,"message":"secret-server-fixture"}),
    )]);
    assert_eq!(
        auth_helper::authenticate(request(root.path(), "new"), options, Duration::from_secs(5))
            .err(),
        Some(Code::Authentication)
    );
    server.join().unwrap();
    assert_eq!(fs::read_to_string(old).unwrap(), "existing-private-fixture");
    assert!(!root.path().join("auth/new.json").exists());
    let mut files: Vec<_> = fs::read_dir(root.path().join("auth"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(files, ["new.auth-lock", "old.auth-lock", "old.json"]);
    let output =
        serde_json::to_string(&auth_helper::Response::failure(Code::Authentication)).unwrap();
    assert!(!output.contains("secret-server-fixture"));
}
#[test]
fn existing_profile_credential_is_replaced_only_after_successful_authentication() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("auth")).unwrap();
    let path = root.path().join("auth/测试账号.json");
    fs::write(&path, "previous").unwrap();
    let reauthenticate = |options| {
        let mut input = request(root.path(), "测试账号");
        input.replace_existing = true;
        auth_helper::authenticate(input, options, Duration::from_secs(5))
    };
    let (options, server) = mock(vec![(403, json!({"code":1}))]);
    assert_eq!(reauthenticate(options).err(), Some(Code::Authentication));
    server.join().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"previous");
    let (options, server) = mock(success());
    reauthenticate(options).unwrap();
    server.join().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()["cred"],
        "c".repeat(32)
    );
}
#[test]
fn strict_protocol_rejects_oversize_unknown_fields_and_malicious_paths() {
    assert!(matches!(
        auth_helper::read_request(&vec![b' '; 16385][..]),
        Err(Code::InvalidRequest)
    ));
    let root = tempfile::tempdir().unwrap();
    for name in ["../escape", "x:y", "CON", "nul", "a/b", "a\\b", "", "x."] {
        assert_eq!(
            auth_helper::authenticate(
                request(root.path(), name),
                Default::default(),
                Duration::from_secs(1)
            )
            .err(),
            Some(Code::InvalidRequest)
        );
    }
    for path in ["relative", "C:\\auth\\..\\elsewhere", "\\\\?\\C:\\auth"] {
        let mut input = request(root.path(), "new");
        input.auth_dir = path.into();
        assert_eq!(
            auth_helper::authenticate(input, Default::default(), Duration::from_secs(1)).err(),
            Some(Code::InvalidRequest)
        );
    }
    let bad = json!({"phone":"13800000000","password":"fixture","auth_dir":root.path(),"profile":"new","endpoint":"http://127.0.0.1"});
    assert!(matches!(
        auth_helper::read_request(bad.to_string().as_bytes()),
        Err(Code::InvalidRequest)
    ));
}
#[test]
fn uses_the_same_account_lock_and_reports_busy_before_network() {
    use fs2::FileExt;
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("auth")).unwrap();
    let lock = fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(root.path().join("auth/new.auth-lock"))
        .unwrap();
    lock.lock_exclusive().unwrap();
    assert_eq!(
        auth_helper::authenticate(
            request(root.path(), "new"),
            Default::default(),
            Duration::from_secs(1)
        )
        .err(),
        Some(Code::Busy)
    );
    assert!(!root.path().join("auth/new.json").exists());
}
#[test]
fn authentication_deadline_is_explicit_and_never_persists_partial_auth() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let options = ClientOptions {
        endpoints: Endpoints {
            account: base.clone(),
            skland: base.clone(),
            device: base,
        },
        device_id: Some("fixture".into()),
        ..Default::default()
    };
    assert_eq!(
        auth_helper::authenticate(
            request(root.path(), "new"),
            options,
            Duration::from_millis(30)
        )
        .err(),
        Some(Code::Timeout)
    );
    assert!(!root.path().join("auth/new.json").exists());
}
#[test]
fn executable_protocol_rejects_invalid_input_without_network_or_secret_output() {
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_planner-daemon"))
        .arg("auth")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"phone":"private-fixture"}"#)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["error"]["code"], "invalid_request");
    assert!(
        !String::from_utf8(output.stdout)
            .unwrap()
            .contains("private-fixture")
    );
}
#[test]
fn rejects_junction_ancestors_before_creating_auth_directory() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let junction = root.path().join("junction");
    let result = std::process::Command::new("powershell.exe")
        .args(["-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:MAA_FIXTURE_LINK -Target $env:MAA_FIXTURE_TARGET | Out-Null"])
        .env("MAA_FIXTURE_LINK", &junction).env("MAA_FIXTURE_TARGET", outside.path()).output().unwrap();
    assert!(result.status.success(), "junction fixture failed");
    let mut input = request(root.path(), "new");
    input.auth_dir = junction.join("auth");
    assert_eq!(
        auth_helper::authenticate(input, Default::default(), Duration::from_secs(1)).err(),
        Some(Code::Storage)
    );
    assert!(!outside.path().join("auth").exists());
    fs::remove_dir(junction).unwrap();
}
#[test]
fn successful_storage_has_private_protected_windows_acls() {
    let root = tempfile::tempdir().unwrap();
    let (options, server) = mock(success());
    auth_helper::authenticate(request(root.path(), "new"), options, Duration::from_secs(5))
        .unwrap();
    server.join().unwrap();
    let result = std::process::Command::new("powershell.exe")
        .args(["-NonInteractive", "-Command", "$ErrorActionPreference='Stop'; $owner=[Security.Principal.WindowsIdentity]::GetCurrent().User.Value; foreach($path in @($env:MAA_FIXTURE_AUTH,(Join-Path $env:MAA_FIXTURE_AUTH 'new.json'),(Join-Path $env:MAA_FIXTURE_AUTH 'new.auth-lock'))) { $acl=Get-Acl -LiteralPath $path; if(!$acl.AreAccessRulesProtected){throw 'inherited ACL'}; foreach($entry in $acl.Access) { $sid=$entry.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value; if($sid -notin @($owner,'S-1-5-18','S-1-5-32-544')){throw 'unexpected principal'} } }"])
        .env("MAA_FIXTURE_AUTH", root.path().join("auth")).output().unwrap();
    assert!(result.status.success(), "private ACL fixture failed");
}
