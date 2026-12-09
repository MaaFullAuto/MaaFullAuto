//! Admitted worker finalization: close the bound game, retaining the emulator.
use crate::{Result, invalid};
use planner_runtime::{
    core::RunSpec,
    mumu::SessionProbe,
    process::{ProcessRunner, invocation},
};
use serde_json::json;
use std::{
    fs::OpenOptions,
    io::Write,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn package(client: &str) -> Result<&'static str> {
    match client {
        "Official" => Ok("com.hypergryph.arknights"),
        "Bilibili" => Ok("com.hypergryph.arknights.bilibili"),
        "YoStarEN" => Ok("com.YoStarEN.Arknights"),
        "YoStarJP" => Ok("com.YoStarJP.Arknights"),
        "YoStarKR" => Ok("com.YoStarKR.Arknights"),
        "txwy" => Ok("tw.txwy.and.arknights"),
        _ => Err(invalid("unsupported client for game closedown")),
    }
}

pub(crate) struct Guard<'a> {
    spec: &'a RunSpec,
    root: &'a Path,
    sessions: &'a dyn SessionProbe,
    runner: &'a dyn ProcessRunner,
    finished: bool,
}
impl<'a> Guard<'a> {
    /// Construct only after the parent has admitted this worker.
    pub fn new(
        spec: &'a RunSpec,
        root: &'a Path,
        sessions: &'a dyn SessionProbe,
        runner: &'a dyn ProcessRunner,
    ) -> Self {
        Self {
            spec,
            root,
            sessions,
            runner,
            finished: false,
        }
    }
    pub fn finish(&mut self) -> Result<()> {
        self.finished = true;
        let result = (|| {
            let package = package(&self.spec.client_type)?;
            // Do not act on a recycled instance or an emulator in another session.
            self.spec.transport.verify_session(self.sessions)?;
            let mut call = invocation(
                &self.spec.adb,
                &[
                    "-s",
                    &self.spec.address,
                    "shell",
                    "am",
                    "force-stop",
                    package,
                ],
                Duration::from_secs(3),
            );
            call.max_output = 16 * 1024;
            self.runner
                .run(&call)
                .map_err(|_| invalid("bound game client closedown failed"))?;
            Ok(())
        })();
        let receipt = json!({"format":1,"attempt_id":self.spec.attempt_id,"client_type":self.spec.client_type,"closed":result.is_ok(),"observed_at_ms":SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|invalid("clock before epoch"))?.as_millis(),"method":"adb_am_force_stop"});
        planner_runtime::cache::reject_reparse(self.root)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.root.join("client-closedown.json"))?;
        serde_json::to_writer(&mut file, &receipt)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        result
    }
}
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planner_runtime::process::{Invocation, Output};
    use std::sync::Mutex;

    struct Session(bool);
    impl SessionProbe for Session {
        fn check(&self, _: &Path, index: u32) -> planner_runtime::Result<()> {
            assert_eq!(index, 7);
            if self.0 {
                Ok(())
            } else {
                Err(planner_runtime::Error::Runtime("session mismatch".into()))
            }
        }
    }
    #[derive(Default)]
    struct Runner {
        calls: Mutex<Vec<Invocation>>,
        fail: bool,
    }
    impl ProcessRunner for Runner {
        fn run(&self, call: &Invocation) -> planner_runtime::Result<Output> {
            self.calls.lock().unwrap().push(call.clone());
            if self.fail {
                Err(planner_runtime::Error::Runtime("ADB failed".into()))
            } else {
                Ok(Output {
                    stdout: vec![],
                    stderr: vec![],
                })
            }
        }
    }
    fn spec(root: &Path) -> RunSpec {
        RunSpec {
            attempt_id: "close-account".into(),
            library: root.join("core.dll"),
            expected_core_version: "6.22.0".into(),
            resources: vec![],
            work_dir: root.into(),
            callbacks: root.join("callbacks.jsonl"),
            transport: planner_runtime::device::CoreTransport::mumu12(root.join("mumu"), 7),
            adb: root.join("adb.exe"),
            address: "127.0.0.1:16416".into(),
            touch_mode: "MiniTouch".into(),
            client_type: "Official".into(),
            tasks: vec![],
            core: Default::default(),
            ocr: None,
            instance_options: Default::default(),
            execution_timeout_seconds: 60,
        }
    }
    fn receipt(root: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(root.join("client-closedown.json")).unwrap()).unwrap()
    }
    #[test]
    fn finish_closes_only_bound_game_once_and_records_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec(dir.path());
        let runner = Runner::default();
        {
            let mut guard = Guard::new(&spec, dir.path(), &Session(true), &runner);
            guard.finish().unwrap();
        }
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].executable, spec.adb);
        assert_eq!(
            calls[0].args,
            [
                "-s",
                "127.0.0.1:16416",
                "shell",
                "am",
                "force-stop",
                "com.hypergryph.arknights"
            ]
            .map(std::ffi::OsString::from)
        );
        assert_eq!(calls[0].timeout, Duration::from_secs(3));
        assert_eq!(calls[0].max_output, 16 * 1024);
        let receipt = receipt(dir.path());
        assert_eq!(receipt["closed"], true);
        assert_eq!(receipt["attempt_id"], spec.attempt_id);
    }
    #[test]
    fn unwinding_still_closes_game() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec(dir.path());
        let runner = Runner::default();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = Guard::new(&spec, dir.path(), &Session(true), &runner);
            panic!("execution failed");
        }));
        assert!(result.is_err());
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
        assert_eq!(receipt(dir.path())["closed"], true);
    }
    #[test]
    fn unsafe_session_or_unknown_client_does_not_issue_adb_commands() {
        for valid_session in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut spec = spec(dir.path());
            if valid_session {
                spec.client_type = "unknown".into();
            }
            let runner = Runner::default();
            assert!(
                Guard::new(&spec, dir.path(), &Session(valid_session), &runner)
                    .finish()
                    .is_err()
            );
            assert!(runner.calls.lock().unwrap().is_empty());
            assert_eq!(receipt(dir.path())["closed"], false);
        }
    }
    #[test]
    fn adb_failure_is_not_reported_as_closed() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec(dir.path());
        let runner = Runner {
            fail: true,
            ..Default::default()
        };
        assert!(
            Guard::new(&spec, dir.path(), &Session(true), &runner)
                .finish()
                .is_err()
        );
        assert_eq!(receipt(dir.path())["closed"], false);
        assert_eq!(runner.calls.lock().unwrap().len(), 1);
    }
}
