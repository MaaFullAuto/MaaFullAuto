//! Event-driven global hotkey; emulator IPC never runs on the actor/message thread.
use planner_core::config::Snapshot;
use planner_runtime::{device::DeviceProvider, mumu::name_key};

#[derive(Default)]
pub(crate) struct Toggle {
    restore: Option<Snapshot>,
    busy: bool,
}
impl Toggle {
    pub fn begin(&mut self, current: Option<&Snapshot>) -> Option<(Snapshot, bool)> {
        if self.busy {
            return None;
        }
        let visible = self.restore.is_some();
        let snapshot = self.restore.as_ref().or(current)?.clone();
        // Remember the hide scope even when only some commands succeed.
        self.restore = Some(snapshot.clone());
        self.busy = true;
        Some((snapshot, visible))
    }
    pub fn finish(&mut self, visible: bool, success: bool) {
        self.busy = false;
        if visible && success {
            self.restore = None;
        }
    }
}

pub(crate) fn set_visible(snapshot: &Snapshot, visible: bool) -> crate::Result<()> {
    if snapshot.config.profiles.is_empty() {
        return Ok(());
    }
    let provider = crate::runtime::open_device_provider(&snapshot.config)?;
    apply(snapshot, provider.as_ref(), visible)
}

fn apply(snapshot: &Snapshot, provider: &dyn DeviceProvider, visible: bool) -> crate::Result<()> {
    let names: std::collections::BTreeSet<_> = snapshot
        .config
        .profiles
        .iter()
        .flat_map(|profile| snapshot.config.devices_for(profile))
        .map(name_key)
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    let instances = provider.list_instances()?;
    let mut failures = 0;
    for name in names {
        let matches: Vec<_> = instances
            .iter()
            .filter(|instance| name_key(&instance.name) == name)
            .collect();
        match matches.as_slice() {
            [] if visible => {} // A deleted instance cannot need restoring.
            [instance] if !instance.running => {}
            [instance] => {
                if provider.set_window_visible(instance, visible).is_err() {
                    failures += 1;
                }
            }
            _ => failures += 1,
        }
    }
    if failures > 0 {
        return Err(format!("{failures} {} window commands failed", provider.kind()).into());
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) use native::Listener;
#[cfg(not(windows))]
#[allow(dead_code)]
pub(crate) struct Listener;
#[cfg(not(windows))]
#[allow(dead_code)]
impl Listener {
    pub fn start(_handle: crate::actor::Handle) -> Self {
        Self
    }
}
#[cfg(windows)]
mod native {
    use crate::actor::{Handle, Message};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use windows_sys::Win32::{
        System::Threading::GetCurrentThreadId,
        UI::{
            Input::KeyboardAndMouse::{MOD_ALT, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey},
            WindowsAndMessaging::*,
        },
    };
    pub(crate) struct Listener {
        thread: Option<std::thread::JoinHandle<()>>,
        id: u32,
        stop: Arc<AtomicBool>,
    }
    impl Listener {
        pub fn start(handle: Handle) -> Self {
            let (ready, receive) = mpsc::sync_channel(1);
            let stop = Arc::new(AtomicBool::new(false));
            let stopping = stop.clone();
            let thread = std::thread::spawn(move || unsafe {
                // Create the thread message queue before publishing its ID.
                let mut message = std::mem::zeroed();
                PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                if RegisterHotKey(std::ptr::null_mut(), 1, MOD_ALT | MOD_NOREPEAT, b'Q' as u32) == 0
                {
                    let _ = handle.sender.try_send(Message::Log(crate::logging::record(
                        "daemon",
                        "warning",
                        "boss_key",
                        "无法注册 Alt+Q 老板键，请关闭 MuMu 自带老板键或其他占用此快捷键的软件。",
                    )));
                    let _ = ready.send(0);
                    return;
                }
                let _ = ready.send(GetCurrentThreadId());
                let _ = handle.sender.try_send(Message::Log(crate::logging::record(
                    "daemon",
                    "info",
                    "boss_key",
                    "已注册 Alt+Q：隐藏／显示所有已配置的 MuMu 模拟器。",
                )));
                while !stopping.load(Ordering::Acquire)
                    && GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0
                {
                    if message.message == WM_HOTKEY && message.wParam == 1 {
                        let _ = handle.sender.try_send(Message::BossKey);
                    }
                }
                UnregisterHotKey(std::ptr::null_mut(), 1);
            });
            Self {
                id: receive.recv().unwrap_or(0),
                thread: Some(thread),
                stop,
            }
        }
    }
    impl Drop for Listener {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if self.id != 0 {
                unsafe {
                    PostThreadMessageW(self.id, WM_QUIT, 0, 0);
                }
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planner_runtime::process::{Invocation, Output};
    use planner_runtime::{
        mumu::{MuMu, SessionProbe},
        process::ProcessRunner,
    };
    use std::{
        path::{Path, PathBuf},
        sync::Mutex,
    };

    fn snapshot(names: &[&str]) -> Snapshot {
        let documents = planner_core::config::workspace::Documents {
            daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
            accounts: names
                .iter()
                .map(|name| (name.to_string(), format!("name='{name}'\nenabled=false\n")))
                .collect(),
        };
        Snapshot::parse(
            &documents.encode().unwrap(),
            &std::path::absolute("test-config.toml").unwrap(),
        )
        .unwrap()
    }
    #[test]
    fn serializes_toggles_and_restores_original_scope_after_config_changes() {
        let old = snapshot(&["old"]);
        let new = snapshot(&["new"]);
        let mut toggle = Toggle::default();
        let (scope, visible) = toggle.begin(Some(&old)).unwrap();
        assert!(!visible);
        assert_eq!(scope.config.profiles[0].name, "old");
        assert!(toggle.begin(Some(&new)).is_none());
        toggle.finish(false, false); // One hide may have succeeded before another failed.
        let (scope, visible) = toggle.begin(None).unwrap(); // Invalid config must not block recovery.
        assert!(visible);
        assert_eq!(scope.config.profiles[0].name, "old");
        toggle.finish(true, false);
        assert!(toggle.begin(Some(&new)).unwrap().1); // Failed restore is retried.
        toggle.finish(true, true);
        assert_eq!(
            toggle.begin(Some(&new)).unwrap().0.config.profiles[0].name,
            "new"
        );
    }
    #[derive(Default)]
    struct Runner {
        calls: Mutex<Vec<Vec<String>>>,
        control_reply: Option<&'static [u8]>,
    }
    impl ProcessRunner for Runner {
        fn run(&self, invocation: &Invocation) -> planner_runtime::Result<Output> {
            let args: Vec<_> = invocation
                .args
                .iter()
                .map(|arg| arg.to_str().unwrap().to_owned())
                .collect();
            self.calls.lock().unwrap().push(args.clone());
            if args[0] == "control" && args[2] == "1" {
                return Err(planner_runtime::Error::Runtime("test failure".into()));
            }
            Ok(Output {
                stdout: if args[0] == "info" {
                    br#"{"1":{"name":"a","is_process_started":true},"2":{"name":"b","is_process_started":true},"3":{"name":"stopped","is_process_started":false},"4":{"name":"unregistered","is_process_started":true},"5":{"name":"foreign","is_process_started":true}}"#.to_vec()
                } else {
                    self.control_reply
                        .unwrap_or(br#"{"errcode":0,"errmsg":""}"#)
                        .to_vec()
                },
                stderr: vec![],
            })
        }
    }
    struct Sessions(Mutex<Vec<u32>>);
    impl SessionProbe for Sessions {
        fn check(&self, _root: &Path, index: u32) -> planner_runtime::Result<()> {
            self.0.lock().unwrap().push(index);
            if index == 5 {
                Err(planner_runtime::Error::Runtime("foreign session".into()))
            } else {
                Ok(())
            }
        }
    }
    #[test]
    fn controls_only_registered_running_owned_instances_and_continues_after_failure() {
        let config = snapshot(&["A", "b", "stopped", "foreign"]);
        let mumu = MuMu {
            root: PathBuf::from("test-root"),
            runner: Runner::default(),
            sessions: Sessions(Mutex::new(vec![])),
        };
        assert!(apply(&config, &mumu, false).is_err());
        let commands: Vec<_> = mumu
            .runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|args| args[0] == "control")
            .cloned()
            .collect();
        assert_eq!(
            commands,
            vec![
                vec!["control", "-v", "1", "hide_window"],
                vec!["control", "-v", "2", "hide_window"]
            ]
        );
        assert_eq!(*mumu.sessions.0.lock().unwrap(), vec![1, 2, 5]);
        mumu.runner.calls.lock().unwrap().clear();
        assert!(apply(&snapshot(&["b"]), &mumu, true).is_ok());
        assert!(
            mumu.runner
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|args| args == &["control", "-v", "2", "show_window"])
        );
    }
    #[test]
    fn empty_scope_does_not_observe_emulators() {
        let mumu = MuMu {
            root: PathBuf::new(),
            runner: Runner::default(),
            sessions: Sessions(Mutex::new(vec![])),
        };
        apply(&snapshot(&[]), &mumu, false).unwrap();
        assert!(mumu.runner.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn rejects_cli_error_codes_and_malformed_success_output() {
        for reply in [
            br#"{"errcode":1,"errmsg":"failed"}"#.as_slice(),
            b"{}",
            b"invalid",
        ] {
            let mumu = MuMu {
                root: PathBuf::from("test-root"),
                runner: Runner {
                    control_reply: Some(reply),
                    ..Runner::default()
                },
                sessions: Sessions(Mutex::new(vec![])),
            };
            assert!(apply(&snapshot(&["b"]), &mumu, false).is_err());
        }
    }

    #[test]
    fn skips_providers_without_window_visibility_capability() {
        let provider = planner_runtime::device::StaticAdbProvider::new(
            vec![planner_runtime::device::StaticAdbEndpoint {
                name: "b".into(),
                adb: PathBuf::from("/usr/bin/adb"),
                address: "127.0.0.1:5555".into(),
                config: "General".into(),
            }],
            Runner::default(),
        );
        apply(&snapshot(&["b"]), &provider, false).unwrap();
    }
}
