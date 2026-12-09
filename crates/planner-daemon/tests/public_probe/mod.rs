//! Public-only smoke adapters: record verified transport artifacts and retain
//! isolated version-probe output. No account or emulator APIs are available.
use planner_runtime::{
    Error, Result,
    process::ProcessJob,
    snapshots::{CoreProbe, Http, PublicHttp},
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
fn digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut block = [0; 65536];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        hash.update(&block[..n]);
    }
    Ok(hex::encode(hash.finalize()))
}
pub struct RecordedHttp {
    pub inner: PublicHttp,
    pub root: PathBuf,
}
impl Http for RecordedHttp {
    fn download(&self, url: &str, output: &mut dyn Write, max: u64) -> Result<u64> {
        if !url.ends_with(".zip") {
            return self.inner.download(url, output, max);
        }
        fs::create_dir_all(&self.root)?;
        let key = hex::encode(Sha256::digest(url.as_bytes()));
        let path = self.root.join(format!("{key}.zip"));
        let evidence = self.root.join(format!("{key}.json"));
        if path.exists() {
            let manifest: serde_json::Value = serde_json::from_slice(&fs::read(&evidence)?)?;
            let size = path.metadata()?.len();
            if manifest["url"].as_str() != Some(url)
                || manifest["size"].as_u64() != Some(size)
                || size > max
                || manifest["sha256"].as_str() != Some(&digest(&path)?)
            {
                return Err(Error::Invalid("public diagnostic archive changed".into()));
            }
            println!("reusing public archive {} ({} bytes)", path.display(), size);
            return Ok(std::io::copy(&mut fs::File::open(path)?, output)?);
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        struct Tee<'a> {
            file: &'a mut fs::File,
            output: &'a mut dyn Write,
        }
        impl Write for Tee<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.output.write_all(bytes)?;
                self.file.write_all(bytes)?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.file.flush()?;
                self.output.flush()
            }
        }
        let size = self.inner.download(
            url,
            &mut Tee {
                file: file.as_file_mut(),
                output,
            },
            max,
        )?;
        file.as_file().sync_all()?;
        let hash = digest(file.path())?;
        fs::write(
            &evidence,
            serde_json::to_vec(&serde_json::json!({"url":url,"size":size,"sha256":hash}))?,
        )?;
        file.persist_noclobber(&path).map_err(|e| e.error)?;
        println!(
            "retained public archive {} ({} bytes)",
            path.display(),
            size
        );
        Ok(size)
    }
}
pub struct DiagnosticProbe {
    pub worker: PathBuf,
    pub root: PathBuf,
}
impl CoreProbe for DiagnosticProbe {
    fn version(&self, library: &Path) -> Result<String> {
        use std::os::windows::process::CommandExt;
        fs::create_dir_all(&self.root)?;
        let folder = tempfile::Builder::new()
            .prefix("probe-")
            .tempdir_in(&self.root)?
            .keep();
        let stdout = folder.join("stdout.log");
        let stderr = folder.join("stderr.log");
        let mut child = Command::new(&self.worker)
            .arg("--probe")
            .arg(library)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?)
            .creation_flags(0x08000000)
            .spawn()?;
        let job = match ProcessJob::assign(&child) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        let began = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if began.elapsed() > Duration::from_secs(30)
                || stdout.metadata()?.len() > 1024 * 1024
                || stderr.metadata()?.len() > 1024 * 1024
            {
                let _ = child.kill();
                let _ = child.wait();
                drop(job);
                return Err(Error::Runtime(format!(
                    "public DLL probe deadline/output budget; logs {}",
                    folder.display()
                )));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        drop(job);
        let out = fs::read(&stdout)?;
        let err = fs::read(&stderr)?;
        println!(
            "isolated Core probe status={status}; logs={}",
            folder.display()
        );
        if !status.success() {
            return Err(Error::Runtime(format!(
                "public DLL probe failed: {}",
                String::from_utf8_lossy(&err[..err.len().min(8192)])
            )));
        }
        let value: serde_json::Value = serde_json::from_slice(&out)?;
        value["core_version"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::Invalid("public probe returned no core version".into()))
    }
}

pub fn inspect_native_imports(root: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(
            name: *const u16,
            file: *mut std::ffi::c_void,
            flags: u32,
        ) -> *mut std::ffi::c_void;
        fn GetLastError() -> u32;
        fn FreeLibrary(module: *mut std::ffi::c_void) -> i32;
    }
    let archives = root.join("public-archives");
    let archives = fs::read_dir(archives)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|v| v == "zip"))
        .map(|e| e.path())
        .collect::<Vec<_>>();
    let archive = archives
        .first()
        .ok_or_else(|| Error::Invalid("no retained public Core archive".into()))?;
    let mut zip = planner_runtime::snapshots::checked_zip(fs::File::open(archive)?)?;
    let destination = root.join("loader-diagnostics");
    fs::create_dir_all(&destination)?;
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = entry.name().to_owned();
        if name.contains('/') || !name.to_ascii_lowercase().ends_with(".dll") {
            continue;
        }
        let relative = planner_runtime::snapshots::safe_path(&name)?;
        total += entry.size();
        if total > 512 * 1024 * 1024 || entry.size() > 256 * 1024 * 1024 {
            return Err(Error::Invalid("public native dependency budget".into()));
        }
        let path = destination.join(relative);
        if !path.exists() {
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)?;
            std::io::copy(&mut entry, &mut file)?;
            file.sync_all()?;
        }
        println!(
            "selected native DLL {} ({} bytes)",
            path.display(),
            entry.size()
        );
    }
    let library = destination.join("MaaCore.dll");
    let output = Command::new("dumpbin.exe")
        .arg("/dependents")
        .arg(&library)
        .output()?;
    println!(
        "actual official Core imports:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let path = library
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let handle = unsafe { LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), 0x100 | 0x1000) };
    if handle.is_null() {
        let code = unsafe { GetLastError() };
        println!(
            "direct Win32 LoadLibraryExW last-error={code}: {}",
            std::io::Error::from_raw_os_error(code as i32)
        );
        return Err(Error::Runtime(format!(
            "actual official Core LoadLibraryExW error {code}"
        )));
    }
    unsafe {
        FreeLibrary(handle);
    };
    println!("direct Win32 Core load succeeded");
    for (label, path) in [
        ("native", library.clone()),
        (
            "mixed",
            PathBuf::from(format!("{}/MaaCore.dll", destination.display())),
        ),
        ("canonical", fs::canonicalize(&library)?),
    ] {
        let wide = path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let h = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x100 | 0x1000) };
        if h.is_null() {
            let code = unsafe { GetLastError() };
            println!(
                "Win32 path={label} error={code}: {}",
                std::io::Error::from_raw_os_error(code as i32)
            );
        } else {
            unsafe {
                FreeLibrary(h);
            };
            println!("Win32 path={label} loaded");
        }
        use planner_runtime::core::CoreApi;
        match planner_runtime::core::DynamicCore::load(&path) {
            Ok(core) => println!("DynamicCore path={label} version={}", core.version()?),
            Err(error) => println!("DynamicCore path={label} error={error:?}"),
        }
    }
    Ok(())
}
