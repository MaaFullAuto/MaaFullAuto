use crate::{Error, Result};
use image::{DynamicImage, ImageFormat, ImageReader, Limits};
use planner_runtime::{
    core::{CallbackEvent, RunSpec, Task, TransportOutcome, execute_adb_probe, process_task_name},
    process::{NativeRunner, ProcessRunner, invocation},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Cursor, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub const USAGE: &str =
    "planner-executor --probe-ui capture --address <adb-address> --output <png> [--adb <path>]
planner-executor --probe-ui inspect --image <png> [--roi <x,y,width,height> --output <crop.png>]
planner-executor --probe-ui run-graph --resource-dir <path> --address <adb-address> --graph <json>
    --entry <node> --out <new-directory> [--core-library <dll>] [--adb <path>]
    [--namespace <Planner@Name>] [--bindings <json>] [--timeout <seconds>]";

const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_NAMESPACE: &str = "Planner@Probe";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Capture {
        adb: Adb,
        output: PathBuf,
    },
    Inspect {
        image: PathBuf,
        crop: Option<([u32; 4], PathBuf)>,
    },
    RunGraph(GraphRun),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Adb {
    executable: Option<PathBuf>,
    address: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct GraphRun {
    adb: Adb,
    resource_dir: PathBuf,
    core_library: Option<PathBuf>,
    graph: PathBuf,
    entry: String,
    namespace: String,
    bindings: Option<PathBuf>,
    out: PathBuf,
    timeout: u64,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command> {
    let mut args = args.into_iter();
    let mode = args.next().and_then(|arg| arg.into_string().ok());
    let mut options = Options::default();
    while let Some(flag) = args.next() {
        let flag = flag
            .into_string()
            .map_err(|_| invalid("probe option is not UTF-8"))?;
        let value = args
            .next()
            .filter(|value| !value.is_empty() && !value.to_string_lossy().starts_with("--"))
            .ok_or_else(|| invalid(format!("missing value for {flag}")))?;
        if !flag.starts_with("--") || options.0.insert(flag.clone(), value).is_some() {
            return Err(invalid(format!(
                "unexpected or repeated probe option {flag}"
            )));
        }
    }
    let command = match mode.as_deref() {
        Some("capture") => Command::Capture {
            adb: options.adb()?,
            output: options.path("--output")?,
        },
        Some("inspect") => {
            let image = options.path("--image")?;
            let crop = options
                .text("--roi")?
                .map(|roi| Ok::<_, Error>((parse_roi(&roi)?, options.path("--output")?)))
                .transpose()?;
            Command::Inspect { image, crop }
        }
        Some("run-graph") => {
            let timeout = options.text("--timeout")?.map_or(Ok(120), |value| {
                value
                    .parse::<u64>()
                    .ok()
                    .filter(|s| *s > 0)
                    .ok_or_else(|| invalid("--timeout must be a positive number of seconds"))
            })?;
            let entry = options
                .text("--entry")?
                .ok_or_else(|| invalid("missing --entry"))?;
            let namespace = options.text("--namespace")?.unwrap_or_else(|| {
                entry
                    .rsplit_once('@')
                    .map(|(prefix, _)| prefix)
                    .filter(|prefix| prefix.starts_with("Planner@"))
                    .unwrap_or(DEFAULT_NAMESPACE)
                    .into()
            });
            Command::RunGraph(GraphRun {
                adb: options.adb()?,
                resource_dir: options.path("--resource-dir")?,
                core_library: options.optional_path("--core-library"),
                graph: options.path("--graph")?,
                entry,
                namespace,
                bindings: options.optional_path("--bindings"),
                out: options.path("--out")?,
                timeout,
            })
        }
        _ => return Err(invalid("expected capture, inspect or run-graph")),
    };
    if let Some((flag, _)) = options.0.first_key_value() {
        return Err(invalid(format!(
            "unknown option for this operation: {flag}"
        )));
    }
    Ok(command)
}

#[derive(Default)]
struct Options(BTreeMap<String, OsString>);

impl Options {
    fn text(&mut self, flag: &str) -> Result<Option<String>> {
        self.0
            .remove(flag)
            .map(|value| {
                value
                    .into_string()
                    .map_err(|_| invalid(format!("{flag} must be UTF-8")))
            })
            .transpose()
    }

    fn path(&mut self, flag: &str) -> Result<PathBuf> {
        self.optional_path(flag)
            .ok_or_else(|| invalid(format!("missing {flag}")))
    }

    fn optional_path(&mut self, flag: &str) -> Option<PathBuf> {
        self.0.remove(flag).map(PathBuf::from)
    }

    fn adb(&mut self) -> Result<Adb> {
        let address = self
            .text("--address")?
            .ok_or_else(|| invalid("missing --address"))?;
        if address.starts_with('-')
            || !address.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'-' | b'_' | b'[' | b']')
            })
        {
            return Err(invalid("invalid ADB address or device serial"));
        }
        Ok(Adb {
            address,
            executable: self.optional_path("--adb"),
        })
    }
}

fn parse_roi(value: &str) -> Result<[u32; 4]> {
    let wrong_shape = || invalid("--roi requires x,y,width,height with positive dimensions");
    let rect = value
        .split(',')
        .map(|part| part.trim().parse())
        .collect::<std::result::Result<Vec<u32>, _>>()
        .map_err(|_| wrong_shape())?;
    let rect: [u32; 4] = rect.try_into().map_err(|_| wrong_shape())?;
    if rect[2] == 0 || rect[3] == 0 {
        return Err(wrong_shape());
    }
    Ok(rect)
}

pub fn run(command: Command) -> Result<()> {
    match command {
        Command::Capture { adb, output } => {
            let executable = adb.path()?;
            let (bytes, image) = adb.capture(&executable)?;
            write_new(&output, &bytes)?;
            print_image(&output, &image)
        }
        Command::Inspect { image, crop } => {
            let decoded = decode_image(&read_bounded(&image, MAX_PNG_BYTES)?)?;
            print_image(&image, &decoded)?;
            if let Some(([x, y, w, h], output)) = crop {
                if x.checked_add(w).is_none_or(|r| r > decoded.width())
                    || y.checked_add(h).is_none_or(|b| b > decoded.height())
                {
                    return Err(invalid("crop ROI is outside the PNG"));
                }
                let crop = decoded.crop_imm(x, y, w, h);
                crop.write_to(&mut new_file(&output)?, ImageFormat::Png)?;
                println!(
                    "{}",
                    json!({"crop":std::path::absolute(output)?,"roi":[x,y,w,h]})
                );
            }
            Ok(())
        }
        Command::RunGraph(run) => run.execute(),
    }
}

fn new_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new().write(true).create_new(true).open(path)?)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    new_file(path)?.write_all(bytes)?;
    Ok(())
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(invalid(format!("{} exceeds {limit} bytes", path.display())));
    }
    Ok(bytes)
}

fn decode_image(bytes: &[u8]) -> Result<DynamicImage> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

fn print_image(path: &Path, image: &DynamicImage) -> Result<()> {
    println!(
        "{}",
        json!({
            "png":std::path::absolute(path)?,
            "width":image.width(),
            "height":image.height(),
        })
    );
    Ok(())
}

impl Adb {
    fn path(&self) -> Result<PathBuf> {
        if let Some(path) = &self.executable {
            return Ok(std::path::absolute(path)?);
        }
        let name = if cfg!(windows) { "adb.exe" } else { "adb" };
        let paths = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&paths)
            .map(|path| path.join(name))
            .find(|path| path.is_file())
            .map(std::path::absolute)
            .transpose()?
            .ok_or_else(|| invalid("ADB executable not found on PATH; set --adb"))
    }

    fn capture(&self, executable: &Path) -> Result<(Vec<u8>, DynamicImage)> {
        let timeout = Duration::from_secs(15);
        if self
            .address
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok())
        {
            NativeRunner.run(&invocation(
                executable,
                &["connect", &self.address],
                timeout,
            ))?;
        }
        let mut capture = invocation(
            executable,
            &["-s", &self.address, "exec-out", "screencap", "-p"],
            timeout,
        );
        capture.max_output = MAX_PNG_BYTES;
        let bytes = NativeRunner.run(&capture)?.stdout;
        let image = decode_image(&bytes)?;
        Ok((bytes, image))
    }
}

impl GraphRun {
    fn execute(self) -> Result<()> {
        let bindings = self
            .bindings
            .as_deref()
            .map(|path| {
                let bytes = read_bounded(path, 1024 * 1024)?;
                serde_json::from_slice::<Value>(
                    bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
                )
                .map_err(Error::from)
            })
            .transpose()?
            .unwrap_or_else(|| json!({}));
        let nodes =
            planner_planning::graph_assets::probe_graph(&self.graph, &self.namespace, &bindings)?;
        let entry = if nodes.contains_key(&self.entry) {
            self.entry.clone()
        } else {
            format!("{}@{}", self.namespace, self.entry)
        };
        if !nodes.contains_key(&entry) {
            return Err(invalid(format!(
                "entry {} is not in {}",
                self.entry,
                self.graph.display()
            )));
        }
        planner_runtime::require_windows()?;
        let root = resource_root(&self.resource_dir)?;
        let library = self.library(&root)?;
        let adb = self.adb.path()?;
        let location = std::path::absolute(&self.out)?;
        let parent = location
            .parent()
            .ok_or_else(|| invalid("--out must name a new directory"))?;
        let parent = fs::canonicalize(parent)?;
        let location = parent.join(
            location
                .file_name()
                .ok_or_else(|| invalid("invalid --out"))?,
        );
        if location.starts_with(&root)
            || library
                .parent()
                .and_then(|p| fs::canonicalize(p).ok())
                .is_some_and(|p| location.starts_with(p))
        {
            return Err(invalid(
                "--out must be outside the shared Core and resource trees",
            ));
        }
        fs::create_dir(&location)?;
        let overlay = location.join("overlay");
        let tasks = overlay.join("resource/tasks");
        fs::create_dir_all(&tasks)?;
        write_new(
            &tasks.join("planner-probe.json"),
            &serde_json::to_vec_pretty(&nodes)?,
        )?;
        let work_dir = location.join("core");
        let callbacks = work_dir.join("callbacks.jsonl");
        let spec = RunSpec {
            attempt_id: "ui-probe".into(),
            library,
            expected_core_version: String::new(),
            resources: vec![root, overlay],
            work_dir,
            callbacks: callbacks.clone(),
            transport: planner_runtime::device::CoreTransport::adb_general(),
            adb: adb.clone(),
            address: self.adb.address.clone(),
            touch_mode: "Adb".into(),
            client_type: "Official".into(),
            tasks: vec![Task::custom(&entry)],
            core: Default::default(),
            ocr: None,
            instance_options: BTreeMap::new(),
            execution_timeout_seconds: self.timeout,
        };
        let before = self.snapshot(&adb, &location, "before");
        let report = execute_adb_probe(&spec);
        let after = self.snapshot(&adb, &location, "after");
        if callbacks.is_file() {
            export_callbacks(&callbacks, &location.join("process-tasks.jsonl"))?;
        }
        println!(
            "{}",
            json!({
                "entry":entry,
                "callbacks":callbacks.is_file().then_some(&callbacks),
                "process_tasks":callbacks.is_file().then(|| location.join("process-tasks.jsonl")),
                "screenshots":{"before":before,"after":after},
                "core_debug_dir":spec.work_dir,
            })
        );
        match report?.outcome {
            TransportOutcome::ChainsCompleted => Ok(()),
            outcome => Err(invalid(format!("Custom probe ended with {outcome:?}"))),
        }
    }

    fn snapshot(&self, adb: &Path, directory: &Path, phase: &str) -> Option<PathBuf> {
        let path = directory.join(format!("{phase}.png"));
        match self
            .adb
            .capture(adb)
            .and_then(|(bytes, _)| write_new(&path, &bytes))
        {
            Ok(()) => Some(path),
            Err(error) => {
                eprintln!("UI probe {phase} screenshot: {error}");
                None
            }
        }
    }

    fn library(&self, resource_root: &Path) -> Result<PathBuf> {
        if let Some(library) = &self.core_library {
            return Ok(std::path::absolute(library)?);
        }
        let executable = std::env::current_exe()?;
        [
            resource_root.join("MaaCore.dll"),
            resource_root.join("lib/MaaCore.dll"),
            executable.with_file_name("MaaCore.dll"),
        ].into_iter().find(|path| path.is_file())
            .ok_or_else(|| invalid("MaaCore.dll not found next to resources, in lib/, or next to the executor; set --core-library"))
    }
}

fn resource_root(path: &Path) -> Result<PathBuf> {
    let path = fs::canonicalize(path)?;
    if path.join("resource").is_dir() {
        return Ok(path);
    }
    if path.is_dir()
        && path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("resource"))
    {
        return Ok(path.parent().expect("absolute resource path").to_path_buf());
    }
    Err(invalid(
        "--resource-dir must be resource/ or its parent directory",
    ))
}

fn summarize(event: &CallbackEvent) -> Option<Value> {
    let payload = &event.payload;
    if payload["subtask"] != "ProcessTask" {
        return None;
    }
    let details = &payload["details"];
    Some(json!({
        "message":event.message,
        "full_task": process_task_name(payload),
        "algorithm":details["algorithm"],
        "result":details["result"],
    }))
}

fn export_callbacks(callbacks: &Path, destination: &Path) -> Result<()> {
    let mut output = new_file(destination)?;
    for line in BufReader::new(File::open(callbacks)?).lines() {
        let event = serde_json::from_str(&line?)?;
        if let Some(summary) = summarize(&event) {
            serde_json::to_writer(&mut output, &summary)?;
            writeln!(output)?;
            println!("{summary}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Command> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn parses_modes_and_rejects_ambiguous_or_incomplete_options() {
        assert!(matches!(
            parse_args(&[
                "capture",
                "--address",
                "127.0.0.1:7555",
                "--output",
                "screen.png"
            ])
            .unwrap(),
            Command::Capture {
                adb: Adb {
                    executable: None,
                    ..
                },
                ..
            }
        ));
        assert_eq!(
            parse_args(&[
                "inspect",
                "--image",
                "screen.png",
                "--roi",
                "620,625,40,35",
                "--output",
                "crop.png"
            ])
            .unwrap(),
            Command::Inspect {
                image: "screen.png".into(),
                crop: Some(([620, 625, 40, 35], "crop.png".into()))
            }
        );
        let base = [
            "run-graph",
            "--resource-dir",
            "base/resource",
            "--address",
            "emulator-5554",
            "--graph",
            "rewards.json",
            "--entry",
            "Received",
            "--out",
            "probe",
        ];
        let Command::RunGraph(run) = parse_args(&base).unwrap() else {
            panic!("run-graph mode")
        };
        assert_eq!(
            (run.timeout, run.namespace.as_str()),
            (120, DEFAULT_NAMESPACE)
        );
        assert!(parse_args(&[&base[..], &["--timeout", "0"]].concat()).is_err());
        assert!(parse_args(&[&base[..], &["--graph", "again.json"]].concat()).is_err());
        assert!(parse_args(&[&base[..], &["--unused", "true"]].concat()).is_err());
        assert!(parse_args(&["inspect", "--image", "screen.png", "--roi", "1,2,no,3,4"]).is_err());
        assert!(parse_args(&["capture", "--address", "x", "--output"]).is_err());
    }

    #[test]
    fn summarizes_process_callbacks_and_keeps_recognition_evidence() {
        let mut event = CallbackEvent {
            message: 20001,
            received_at_ms: 0,
            payload: json!({"subtask":"ProcessTask","details":{
                "task":"MissionReady","full_task":"Planner@Probe@MissionReady","algorithm":"OcrDetect",
                "result":{"text":"示例任务","rect":[10,20,30,40],"score":0.92}
            }}),
        };
        assert_eq!(
            summarize(&event),
            Some(json!({
                "message":20001,"full_task":"Planner@Probe@MissionReady","algorithm":"OcrDetect",
                "result":{"text":"示例任务","rect":[10,20,30,40],"score":0.92}
            }))
        );
        event.payload["details"] = json!({"task":"Received","algorithm":"MatchTemplate",
            "result":{"template":"Received.png","rect":[33,40,50,60],"score":0.98}});
        let summary = summarize(&event).unwrap();
        assert_eq!(summary["full_task"], "Received");
        assert_eq!(summary["result"]["template"], "Received.png");
        event.payload["subtask"] = json!("SomeOtherTask");
        assert_eq!(summarize(&event), None);
    }
}
