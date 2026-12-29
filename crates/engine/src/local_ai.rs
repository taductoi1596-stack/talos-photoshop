//! Local-only Generative Remove setup: the pinned native ONNX Runtime, the three pinned Moebius
//! graphs (`crate::moebius`), and the explicit downloads of each.
//!
//! Nothing here runs unless the user asks for it: each model file and the runtime are downloaded
//! only by [`install`], which the UI calls per component after a confirmation that names the
//! source, the size and the pinned SHA-256. Image data never leaves the machine; the only requests
//! are those file downloads. Every download is streamed to a `.part` file, checked against the pinned
//! size and SHA-256, and only then renamed into place. The runtime archive is never unpacked as a
//! tree: exactly one expected library entry is copied to a fixed file name, so archive paths can't
//! escape.
//!
//! The ONNX Runtime library is loaded at run time from the installed file (`ort` `load-dynamic`);
//! nothing is linked or bundled. See `docs/local-generative-remove.md`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};

/// Overrides the directory the Moebius model files are read from and installed into (each file is
/// still checked against its pinned size and SHA-256).
pub const MODELS_DIR_ENV: &str = "TALOS_PHOTOSHOP_MOEBIUS_DIR";
/// Overrides the directory the models and runtime are installed into.
pub const DATA_DIR_ENV: &str = "TALOS_PHOTOSHOP_AI_DIR";
/// The one ONNX Runtime version the pinned `ort` release targets.
pub const RUNTIME_VERSION: &str = "1.31.0";
/// Largest runtime library copied out of an archive.
const MAX_LIB_BYTES: u64 = 256 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveKind {
    Zip,
    TarGz,
}

/// One pinned ONNX Runtime release archive and the library inside it.
#[derive(Clone, Copy, Debug)]
pub struct RuntimeAsset<'a> {
    pub label: &'a str,
    pub url: &'a str,
    pub bytes: u64,
    pub sha256: &'a str,
    pub kind: ArchiveKind,
    /// Exact path of the library inside the archive.
    pub entry: &'a str,
    /// File name the library is installed as.
    pub lib: &'a str,
}

// Sizes and SHA-256 are the GitHub release API `digest` of the v1.31.0 assets, re-checked against
// a download of each archive.
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
pub const RUNTIME_ASSET: Option<RuntimeAsset<'static>> = Some(RuntimeAsset {
    label: "ONNX Runtime 1.31.0 for Windows x64",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-win-x64-1.31.0.zip",
    bytes: 82_887_349,
    sha256: "3958d8a44984160692c1b4ffd0de3cb48f8c39f9d34bb31e433db06e30b82195",
    kind: ArchiveKind::Zip,
    entry: "onnxruntime-win-x64-1.31.0/lib/onnxruntime.dll",
    lib: "onnxruntime.dll",
});
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const RUNTIME_ASSET: Option<RuntimeAsset<'static>> = Some(RuntimeAsset {
    label: "ONNX Runtime 1.31.0 for Linux x64",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-linux-x64-1.31.0.tgz",
    bytes: 11_408_003,
    sha256: "cc5c72baf5ae5c8238a6841f0897227be2d02826b9cf98eaf02fdefaeeb03a57",
    kind: ArchiveKind::TarGz,
    entry: "onnxruntime-linux-x64-1.31.0/lib/libonnxruntime.so.1.31.0",
    lib: "libonnxruntime.so.1.31.0",
});
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const RUNTIME_ASSET: Option<RuntimeAsset<'static>> = Some(RuntimeAsset {
    label: "ONNX Runtime 1.31.0 for macOS arm64",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-osx-arm64-1.31.0.tgz",
    bytes: 36_549_009,
    sha256: "1031b36dd3bdaa8d976a6130d9cf2a05e9be320b93ae804f8427b91dc3432afc",
    kind: ArchiveKind::TarGz,
    entry: "onnxruntime-osx-arm64-1.31.0/lib/libonnxruntime.1.31.0.dylib",
    lib: "libonnxruntime.1.31.0.dylib",
});
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
)))]
pub const RUNTIME_ASSET: Option<RuntimeAsset<'static>> = None;

const UNSUPPORTED: &str =
    "Generative Remove supports Windows x64, Linux x64 and macOS arm64 only; this platform has no pinned ONNX Runtime. The classical Remove still works";

/// One pinned model graph: where it comes from and exactly what it must be.
#[derive(Clone, Copy, Debug)]
pub struct ModelFile {
    pub label: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

/// What can be downloaded: the runtime and the three Moebius graphs, each on its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Component {
    Runtime,
    Unet,
    VaeEncoder,
    VaeDecoder,
}

impl Component {
    pub const ALL: [Component; 4] = [Self::Runtime, Self::VaeEncoder, Self::VaeDecoder, Self::Unet];
    /// The model graphs in the order the pipeline uses them.
    pub const MODELS: [Component; 3] = [Self::VaeEncoder, Self::VaeDecoder, Self::Unet];

    /// The pinned file of a model component; `None` for the runtime.
    pub fn model_file(self) -> Option<&'static ModelFile> {
        crate::moebius::file(self)
    }
}

/// What a confirmation dialog must tell the user before a download starts.
#[derive(Clone, Debug)]
pub struct DownloadInfo {
    pub what: String,
    pub url: String,
    pub host: String,
    pub bytes: u64,
    pub sha256: String,
    pub license: &'static str,
}

fn host_of(url: &str) -> String {
    url.strip_prefix("https://").and_then(|r| r.split('/').next()).unwrap_or("").to_string()
}

pub fn download_info(c: Component) -> Result<DownloadInfo, String> {
    if let Some(f) = c.model_file() {
        return Ok(DownloadInfo {
            what: f.label.into(),
            url: f.url.into(),
            host: host_of(f.url),
            bytes: f.bytes,
            sha256: f.sha256.into(),
            license: "Apache-2.0",
        });
    }
    let a = RUNTIME_ASSET.ok_or_else(|| UNSUPPORTED.to_string())?;
    Ok(DownloadInfo { what: a.label.into(), url: a.url.into(), host: host_of(a.url), bytes: a.bytes, sha256: a.sha256.into(), license: "MIT" })
}
/// The directory the model and runtime are installed into (created only by a download).
pub fn data_dir() -> Result<PathBuf, String> {
    if let Some(d) = std::env::var_os(DATA_DIR_ENV).filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    #[cfg(target_os = "windows")]
    let base = var("LOCALAPPDATA").map(|p| p.join("TalosPhotoshop"));
    #[cfg(target_os = "macos")]
    let base = var("HOME").map(|p| p.join("Library").join("Application Support").join("TalosPhotoshop"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local").join("share"))).map(|p| p.join("talos-photoshop"));
    base.map(|b| b.join("ai")).ok_or_else(|| format!("no data directory; set {DATA_DIR_ENV}"))
}

pub fn models_dir_in(dir: &Path) -> PathBuf {
    dir.join(crate::moebius::MODELS_SUBDIR)
}

fn runtime_dir_in(dir: &Path) -> PathBuf {
    dir.join(format!("onnxruntime-{RUNTIME_VERSION}"))
}

pub fn runtime_path_in(dir: &Path, a: &RuntimeAsset<'_>) -> PathBuf {
    runtime_dir_in(dir).join(a.lib)
}

fn sidecar(lib: &Path) -> PathBuf {
    let mut s = lib.as_os_str().to_owned();
    s.push(".sha256");
    PathBuf::from(s)
}

/// The directory the model files are read from: [`MODELS_DIR_ENV`] when set, else the pinned
/// revision's folder in the data directory.
pub fn models_dir() -> Result<PathBuf, String> {
    match std::env::var_os(MODELS_DIR_ENV).filter(|p| !p.is_empty()) {
        Some(p) => Ok(PathBuf::from(p)),
        None => data_dir().map(|d| models_dir_in(&d)),
    }
}

/// Whether a component is installed (a cheap check: no hashing).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Part {
    Ready(PathBuf),
    /// Not installed, or the installed file is the wrong size: download it.
    Missing(String),
    /// This platform can't have it.
    Unsupported(String),
}

pub fn model_part(path: &Path, f: &ModelFile) -> Part {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() == f.bytes => Part::Ready(path.to_path_buf()),
        Ok(m) if m.is_file() => Part::Missing(format!("{} at {} is {} bytes, expected {}; reinstall it", f.label, path.display(), m.len(), f.bytes)),
        Ok(_) => Part::Missing(format!("{} is not a file", path.display())),
        Err(_) => Part::Missing(format!("{} is not installed at {}", f.label, path.display())),
    }
}

pub fn runtime_part(dir: &Path, asset: Option<&RuntimeAsset<'_>>) -> Part {
    let Some(a) = asset else { return Part::Unsupported(UNSUPPORTED.into()) };
    let lib = runtime_path_in(dir, a);
    let ok = std::fs::metadata(&lib).is_ok_and(|m| m.is_file() && m.len() > 0) && std::fs::metadata(sidecar(&lib)).is_ok_and(|m| m.is_file());
    if ok { Part::Ready(lib) } else { Part::Missing(format!("ONNX Runtime {RUNTIME_VERSION} is not installed in {}", runtime_dir_in(dir).display())) }
}

#[derive(Clone, Debug)]
pub struct Readiness {
    /// The three model graphs, in [`Component::MODELS`] order.
    pub models: [Part; 3],
    pub runtime: Part,
}

impl Readiness {
    pub fn ready(&self) -> bool {
        self.models.iter().chain(std::iter::once(&self.runtime)).all(|p| matches!(p, Part::Ready(_)))
    }

    pub fn part(&self, c: Component) -> &Part {
        match c {
            Component::Runtime => &self.runtime,
            Component::VaeEncoder => &self.models[0],
            Component::VaeDecoder => &self.models[1],
            Component::Unet => &self.models[2],
        }
    }

    /// An actionable explanation of what is missing; `None` when everything is installed.
    pub fn problem(&self) -> Option<String> {
        let mut parts = Vec::new();
        for p in self.models.iter().chain(std::iter::once(&self.runtime)) {
            match p {
                Part::Ready(_) => {}
                Part::Missing(m) => parts.push(m.clone()),
                Part::Unsupported(m) => return Some(m.clone()),
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!(
                "Generative Remove needs the local Moebius model (three files, about 1.24 GB) and ONNX Runtime, which are only downloaded when you ask: {}. Use Set up in the Remove options (Generative Remove). No image data is ever sent anywhere; the classical Remove is unaffected",
                parts.join("; ")
            ))
        }
    }
}

pub fn readiness() -> Readiness {
    let models = match models_dir() {
        Ok(dir) => Component::MODELS.map(|c| match c.model_file() {
            Some(f) => model_part(&dir.join(f.file), f),
            None => Part::Unsupported("not a model".into()),
        }),
        Err(e) => Component::MODELS.map(|_| Part::Missing(e.clone())),
    };
    let runtime = match data_dir() {
        Ok(d) => runtime_part(&d, RUNTIME_ASSET.as_ref()),
        Err(e) if RUNTIME_ASSET.is_some() => Part::Missing(e),
        Err(_) => Part::Unsupported(UNSUPPORTED.into()),
    };
    Readiness { models, runtime }
}
// ---------------------------------------------------------------------------------------------
// Downloads

/// Shared between the thread doing a download and whoever shows or cancels it.
#[derive(Debug, Default)]
pub struct DownloadCtl {
    cancel: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
    phase: Mutex<String>,
}

impl DownloadCtl {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Bytes done and expected in the current phase.
    pub fn progress(&self) -> (u64, u64) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }

    pub fn phase(&self) -> String {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set(&self, phase: &str, total: u64) {
        *self.phase.lock().unwrap_or_else(PoisonError::into_inner) = phase.into();
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum DownloadError {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("download cancelled"),
            Self::Failed(m) => f.write_str(m),
        }
    }
}

fn failed(m: impl Into<String>) -> DownloadError {
    DownloadError::Failed(m.into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Download `url` into `dir/name`, via `dir/name.part`, only if it is exactly `bytes` long with
/// SHA-256 `sha256`. `https_only` is always true outside tests. The part file is removed on any
/// failure or cancel, and the final file only ever appears complete and verified.
pub fn download_verified(url: &str, dir: &Path, name: &str, bytes: u64, sha256: &str, https_only: bool, ctl: &DownloadCtl) -> Result<PathBuf, DownloadError> {
    if https_only && !url.starts_with("https://") {
        return Err(failed("refusing a download that is not HTTPS"));
    }
    std::fs::create_dir_all(dir).map_err(|e| failed(format!("can't create {}: {e}", dir.display())))?;
    let dest = dir.join(name);
    let part = dir.join(format!("{name}.part"));
    match fetch_to(url, &part, bytes, sha256, https_only, ctl) {
        Ok(()) => std::fs::rename(&part, &dest).map(|()| dest).map_err(|e| {
            let _ = std::fs::remove_file(&part);
            failed(format!("can't replace {name} ({e}); the previous file was kept. If Talos Photoshop or another program is using it, close that and try again"))
        }),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

fn is_loopback_url(url: &str) -> bool {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")).unwrap_or("");
    let host_port = rest.split('/').next().unwrap_or("");
    let host = host_port
        .strip_prefix('[')
        .and_then(|s| s.split(']').next())
        .unwrap_or_else(|| host_port.split(':').next().unwrap_or(""));
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

fn fetch_to(url: &str, part: &Path, bytes: u64, sha256: &str, https_only: bool, ctl: &DownloadCtl) -> Result<(), DownloadError> {
    ctl.set("Connecting", bytes);
    let mut cfg = ureq::Agent::config_builder()
        .https_only(https_only)
        .timeout_connect(Some(std::time::Duration::from_secs(20)))
        .user_agent("Photocraft-dev");
    if is_loopback_url(url) {
        cfg = cfg.proxy(None);
    }
    let agent: ureq::Agent = cfg.build().into();
    if ctl.cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let response = agent.get(url).call().map_err(|e| failed(format!("download failed: {e}")))?;
    if let Some(len) = response.body().content_length()
        && len != bytes
    {
        return Err(failed(format!("the server announced {len} bytes, expected {bytes}; refusing it")));
    }
    let mut body = response.into_body();
    let mut reader = body.with_config().limit(bytes.saturating_add(1)).reader();
    let mut file = std::fs::File::create(part).map_err(|e| failed(format!("can't write {}: {e}", part.display())))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024];
    let mut done = 0_u64;
    ctl.set("Downloading", bytes);
    loop {
        if ctl.cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let n = reader.read(&mut buf).map_err(|e| failed(format!("download interrupted: {e}")))?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > bytes {
            return Err(failed(format!("the download is larger than the pinned {bytes} bytes; refusing it")));
        }
        let chunk = buf.get(..n).unwrap_or(&[]);
        hash.update(chunk);
        file.write_all(chunk).map_err(|e| failed(format!("can't write {}: {e}", part.display())))?;
        ctl.done.store(done, Ordering::Relaxed);
    }
    file.flush().map_err(|e| failed(format!("can't write {}: {e}", part.display())))?;
    drop(file);
    if done != bytes {
        return Err(failed(format!("the download is {done} bytes, expected {bytes}")));
    }
    if hex(&hash.finalize()) != sha256 {
        return Err(failed("the download's SHA-256 does not match the pinned value; it was discarded"));
    }
    Ok(())
}

/// Download and verify one model file into `dir`.
pub fn install_model(f: &ModelFile, dir: &Path, ctl: &DownloadCtl) -> Result<PathBuf, DownloadError> {
    release_session();
    download_verified(f.url, dir, f.file, f.bytes, f.sha256, true, ctl)
}

/// Download and verify one component into its install location (always HTTPS).
pub fn install(c: Component, ctl: &DownloadCtl) -> Result<PathBuf, DownloadError> {
    if let Some(f) = c.model_file() {
        return install_model(f, &models_dir().map_err(failed)?, ctl);
    }
    let asset = RUNTIME_ASSET.ok_or_else(|| failed(UNSUPPORTED))?;
    install_runtime(&data_dir().map_err(failed)?, &asset, true, ctl)
}

/// Download the pinned runtime archive into `dir`, verify it, then copy the one library out of it.
pub fn install_runtime(dir: &Path, asset: &RuntimeAsset<'_>, https_only: bool, ctl: &DownloadCtl) -> Result<PathBuf, DownloadError> {
    release_session();
    let rt_dir = runtime_dir_in(dir);
    let archive_name = asset.url.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("onnxruntime.archive");
    let archive = download_verified(asset.url, &rt_dir, archive_name, asset.bytes, asset.sha256, https_only, ctl)?;
    ctl.set("Unpacking", 0);
    let lib = runtime_path_in(dir, asset);
    let result = extract_entry(&archive, asset, &lib, ctl);
    let _ = std::fs::remove_file(&archive);
    result?;
    Ok(lib)
}

fn hash_err(e: HashError) -> DownloadError {
    match e {
        HashError::Cancelled => DownloadError::Cancelled,
        HashError::Other(m) => DownloadError::Failed(m),
    }
}

/// Copy the archive's one expected entry to `lib` (via a part file) and record its SHA-256.
fn extract_entry(archive: &Path, asset: &RuntimeAsset<'_>, lib: &Path, ctl: &DownloadCtl) -> Result<(), DownloadError> {
    let mut part_name = lib.as_os_str().to_owned();
    part_name.push(".part");
    let part = PathBuf::from(part_name);
    let r = (|| -> Result<String, DownloadError> {
        let src = std::fs::File::open(archive).map_err(|e| failed(format!("can't read the archive: {e}")))?;
        let mut out = std::fs::File::create(&part).map_err(|e| failed(format!("can't write {}: {e}", part.display())))?;
        let copied = match asset.kind {
            ArchiveKind::Zip => copy_zip_entry(src, asset.entry, &mut out, ctl)?,
            ArchiveKind::TarGz => copy_tar_entry(src, asset.entry, &mut out, ctl)?,
        };
        out.flush().map_err(|e| failed(format!("can't write {}: {e}", part.display())))?;
        drop(out);
        let (len, digest) = hash_file(&part, MAX_LIB_BYTES, || ctl.cancelled()).map_err(hash_err)?;
        if len != copied || len == 0 {
            return Err(failed("the unpacked runtime library is empty or truncated"));
        }
        Ok(digest)
    })();
    match r {
        Ok(digest) => {
            let side = sidecar(lib);
            let mut side_part = side.as_os_str().to_owned();
            side_part.push(".part");
            let side_part = PathBuf::from(side_part);
            let done = std::fs::write(&side_part, format!("{digest}\n"))
                .map_err(|e| failed(format!("can't record the runtime hash: {e}")))
                .and_then(|()| {
                    std::fs::rename(&part, lib).map_err(|e| {
                        failed(format!("can't replace the runtime library ({e}); the previous one was kept. If Talos Photoshop has used it in this session, restart Talos Photoshop and try again"))
                    })
                })
                .and_then(|()| std::fs::rename(&side_part, &side).map_err(|e| failed(format!("can't record the runtime hash: {e}; reinstall the runtime"))));
            if done.is_err() {
                let _ = std::fs::remove_file(&part);
                let _ = std::fs::remove_file(&side_part);
            }
            done
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// Copy at most [`MAX_LIB_BYTES`] from `r`, which must hold exactly `declared` bytes.
fn bounded_copy(r: &mut dyn Read, out: &mut dyn Write, declared: u64, ctl: &DownloadCtl) -> Result<u64, DownloadError> {
    if declared > MAX_LIB_BYTES {
        return Err(failed("the runtime library in the archive is larger than allowed"));
    }
    ctl.set("Unpacking", declared);
    let mut buf = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        if ctl.cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let n = r.read(&mut buf).map_err(|e| failed(format!("can't unpack the runtime: {e}")))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > declared {
            return Err(failed("the runtime library is larger than its archive entry declares"));
        }
        out.write_all(buf.get(..n).unwrap_or(&[])).map_err(|e| failed(format!("can't write the runtime: {e}")))?;
        ctl.done.store(total, Ordering::Relaxed);
    }
    if total != declared {
        return Err(failed("the runtime library is shorter than its archive entry declares"));
    }
    Ok(total)
}

fn copy_zip_entry(src: std::fs::File, entry: &str, out: &mut dyn Write, ctl: &DownloadCtl) -> Result<u64, DownloadError> {
    let mut zip = zip::ZipArchive::new(src).map_err(|e| failed(format!("the runtime archive is not a valid zip: {e}")))?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| failed(format!("the runtime archive is damaged: {e}")))?;
        // Only an exact match on the expected name; no archive path is ever used for writing.
        if f.name().is_ok_and(|n| n == entry) && f.is_file() {
            let size = f.size();
            return bounded_copy(&mut f, out, size, ctl);
        }
    }
    Err(failed(format!("the runtime archive has no {entry}")))
}

fn copy_tar_entry(src: std::fs::File, entry: &str, out: &mut dyn Write, ctl: &DownloadCtl) -> Result<u64, DownloadError> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(src));
    let entries = tar.entries().map_err(|e| failed(format!("the runtime archive is not a valid tgz: {e}")))?;
    for e in entries {
        let mut e = e.map_err(|e| failed(format!("the runtime archive is damaged: {e}")))?;
        if ctl.cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let is_match = e.header().entry_type().is_file() && e.path().is_ok_and(|p| p.to_string_lossy().trim_start_matches("./") == entry);
        if is_match {
            let size = e.header().size().map_err(|e| failed(format!("the runtime archive is damaged: {e}")))?;
            return bounded_copy(&mut e, out, size, ctl);
        }
    }
    Err(failed(format!("the runtime archive has no {entry}")))
}

#[derive(Debug, Eq, PartialEq)]
pub enum HashError {
    Cancelled,
    Other(String),
}

impl std::fmt::Display for HashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::Other(m) => f.write_str(m),
        }
    }
}

/// Length and SHA-256 of a file, reading at most `cap` bytes (more is an error).
pub fn hash_file(path: &Path, cap: u64, cancelled: impl Fn() -> bool) -> Result<(u64, String), HashError> {
    let f = std::fs::File::open(path).map_err(|e| HashError::Other(format!("can't read {}: {e}", path.display())))?;
    hash_reader(f, cap, cancelled)
}

pub fn hash_reader(mut r: impl Read, cap: u64, cancelled: impl Fn() -> bool) -> Result<(u64, String), HashError> {
    let mut hash = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        if cancelled() {
            return Err(HashError::Cancelled);
        }
        let n = r.read(&mut buf).map_err(|e| HashError::Other(format!("read failed: {e}")))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > cap {
            return Err(HashError::Other(format!("the file is larger than the expected {cap} bytes")));
        }
        hash.update(buf.get(..n).unwrap_or(&[]));
    }
    Ok((total, hex(&hash.finalize())))
}

type VerifiedKey = (PathBuf, u64, Option<std::time::SystemTime>);
static VERIFIED: Mutex<Vec<VerifiedKey>> = Mutex::new(Vec::new());

/// Check a model file against its pinned size and SHA-256. Remembered per (path, size, mtime) so a
/// run doesn't re-read a gigabyte each time.
pub fn verify_model(path: &Path, f: &ModelFile, cancelled: impl Fn() -> bool) -> Result<(), HashError> {
    let meta = std::fs::metadata(path).map_err(|_| HashError::Other(format!("{} is not installed at {}", f.label, path.display())))?;
    let key: VerifiedKey = (path.to_path_buf(), meta.len(), meta.modified().ok());
    if VERIFIED.lock().unwrap_or_else(PoisonError::into_inner).contains(&key) {
        return Ok(());
    }
    let file = std::fs::File::open(path).map_err(|e| HashError::Other(format!("can't read {}: {e}", f.label)))?;
    verify_stream_size_hash(file, meta.len(), f.bytes, f.sha256, f.label, cancelled)?;
    let mut verified = VERIFIED.lock().unwrap_or_else(PoisonError::into_inner);
    verified.retain(|k| k.0 != key.0);
    verified.push(key);
    Ok(())
}

/// `reader` must hold exactly `expected_size` bytes (`size` is what the file system reported) with
/// SHA-256 `expected_sha256`.
pub fn verify_stream_size_hash(
    reader: impl Read,
    size: u64,
    expected_size: u64,
    expected_sha256: &str,
    what: &str,
    cancelled: impl Fn() -> bool,
) -> Result<(), HashError> {
    if size != expected_size {
        return Err(HashError::Other(format!("{what} must be exactly {expected_size} bytes")));
    }
    let (read, digest) = hash_reader(reader, expected_size, cancelled)?;
    if read != expected_size {
        return Err(HashError::Other(format!("{what} must be exactly {expected_size} bytes")));
    }
    if digest != expected_sha256 {
        return Err(HashError::Other(format!("{what} does not match its pinned SHA-256; reinstall it from Remove options > Set up")));
    }
    Ok(())
}

/// Forget the loaded sessions and the cached model verification, before files are replaced.
pub fn release_session() {
    crate::moebius::unload();
    VERIFIED.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// Full integrity check of an installed component (hashes the files; local only, no network). The
/// cheap [`readiness`] only looks at sizes, so this is what finds a same-size corrupt file.
pub fn check_installed(c: Component, cancelled: impl Fn() -> bool) -> Result<(), HashError> {
    if let Some(f) = c.model_file() {
        let p = models_dir().map_err(HashError::Other)?.join(f.file);
        return match model_part(&p, f) {
            Part::Ready(p) => {
                // A cached success would hide a file changed behind the cache's back.
                VERIFIED.lock().unwrap_or_else(PoisonError::into_inner).retain(|k| k.0 != p);
                verify_model(&p, f, cancelled)
            }
            Part::Missing(m) | Part::Unsupported(m) => Err(HashError::Other(m)),
        };
    }
    let d = data_dir().map_err(HashError::Other)?;
    match runtime_part(&d, RUNTIME_ASSET.as_ref()) {
        Part::Ready(p) => verify_runtime(&p, cancelled),
        Part::Missing(m) | Part::Unsupported(m) => Err(HashError::Other(m)),
    }
}

/// Check an installed runtime library against the hash recorded when it was unpacked.
pub fn verify_runtime(lib: &Path, cancelled: impl Fn() -> bool) -> Result<(), HashError> {
    let want = std::fs::read_to_string(sidecar(lib))
        .map_err(|_| HashError::Other("the ONNX Runtime install is incomplete; reinstall it from Remove options > Set up".into()))?;
    let (_, got) = hash_file(lib, MAX_LIB_BYTES, cancelled)?;
    if want.trim() == got {
        Ok(())
    } else {
        Err(HashError::Other("the installed ONNX Runtime library changed since it was installed; reinstall it from Remove options > Set up".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    fn sha(bytes: &[u8]) -> String {
        use sha2::Digest;
        hex(&sha2::Sha256::digest(bytes))
    }

    fn scratch(name: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("talos-photoshop-lama-{}-{name}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Serve `body` once on localhost, claiming `claimed` as its length.
    fn serve(body: Vec<u8>, claimed: usize) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f.bin", l.local_addr().unwrap());
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                let mut req = [0_u8; 2048];
                let _ = s.read(&mut req);
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {claimed}\r\nConnection: close\r\n\r\n");
                let _ = s.write_all(&body);
            }
        });
        url
    }

    #[test]
    fn pins_are_well_formed_and_the_release_is_the_expected_one() {
        if let Some(a) = RUNTIME_ASSET {
            assert_eq!(a.sha256.len(), 64);
            assert!(a.url.starts_with("https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/"));
        }
        for c in Component::ALL {
            if let Ok(i) = download_info(c) {
                assert!(i.url.starts_with("https://") && i.bytes > 0 && !i.host.is_empty() && i.sha256.len() == 64, "{c:?}");
            }
        }
        assert_eq!(Component::MODELS.iter().filter_map(|c| c.model_file()).count(), 3);
    }

    fn missing_models(dir: &Path) -> [Part; 3] {
        Component::MODELS.map(|c| model_part(&dir.join(c.model_file().unwrap().file), c.model_file().unwrap()))
    }

    #[test]
    fn readiness_explains_missing_parts_and_unsupported_platforms() {
        let dir = scratch("ready");
        let missing = Readiness { models: missing_models(&dir), runtime: runtime_part(&dir, RUNTIME_ASSET.as_ref()) };
        assert!(!missing.ready());
        let msg = missing.problem().unwrap();
        assert!(msg.contains("Set up") || msg.contains("supports"), "{msg}");
        assert!(matches!(missing.part(Component::Unet), Part::Missing(_)));
        let none = Readiness { models: missing_models(&dir), runtime: runtime_part(&dir, None) };
        assert!(none.problem().unwrap().contains("Windows x64, Linux x64 and macOS arm64"));
        let ok = Readiness { models: [Part::Ready("a".into()), Part::Ready("b".into()), Part::Ready("c".into())], runtime: Part::Ready("d".into()) };
        assert!(ok.ready() && ok.problem().is_none());
        let partial = Readiness { models: [Part::Ready("a".into()), Part::Missing("x".into()), Part::Ready("c".into())], runtime: Part::Ready("d".into()) };
        assert!(!partial.ready() && partial.problem().unwrap().contains('x'));
    }

    #[test]
    fn model_with_the_wrong_size_is_not_ready_and_each_file_is_judged_alone() {
        let dir = scratch("size");
        std::fs::create_dir_all(&dir).unwrap();
        let f = Component::Unet.model_file().unwrap();
        let p = dir.join(f.file);
        std::fs::write(&p, b"tiny").unwrap();
        assert!(matches!(model_part(&p, f), Part::Missing(m) if m.contains("expected")));
        let other = Component::VaeDecoder.model_file().unwrap();
        assert!(matches!(model_part(&dir.join(other.file), other), Part::Missing(m) if m.contains("not installed")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_verification_checks_size_then_hash_and_reports_what_failed() {
        let body = b"synthetic graph".to_vec();
        let good = sha(&body);
        let size = body.len() as u64;
        assert!(verify_stream_size_hash(&body[..], size, size, &good, "the UNet", || false).is_ok());
        let e = verify_stream_size_hash(&body[..], size, size, &"0".repeat(64), "the UNet", || false).unwrap_err();
        assert!(e.to_string().contains("the UNet") && e.to_string().contains("SHA-256"), "{e}");
        assert!(verify_stream_size_hash(&body[..], size, size + 1, &good, "the UNet", || false).is_err());
        assert_eq!(verify_stream_size_hash(&body[..], size, size, &good, "the UNet", || true), Err(HashError::Cancelled));
    }

    #[test]
    fn download_verifies_size_and_hash_and_leaves_no_partial_file() {
        let body = b"synthetic download".to_vec();
        let dir = scratch("dl");
        let ctl = DownloadCtl::default();
        let url = serve(body.clone(), body.len());
        let got = download_verified(&url, &dir, "f.bin", body.len() as u64, &sha(&body), false, &ctl).unwrap();
        assert_eq!(std::fs::read(got).unwrap(), body);
        assert_eq!(ctl.progress().0, body.len() as u64);

        let url = serve(body.clone(), body.len());
        let bad = download_verified(&url, &dir, "g.bin", body.len() as u64, &"0".repeat(64), false, &DownloadCtl::default());
        assert!(matches!(bad, Err(DownloadError::Failed(m)) if m.to_lowercase().contains("sha")), "wrong hash must fail");
        let url = serve(body.clone(), body.len());
        assert!(download_verified(&url, &dir, "h.bin", body.len() as u64 + 1, &sha(&body), false, &DownloadCtl::default()).is_err());
        let url = serve(body.clone(), body.len() + 5);
        assert!(download_verified(&url, &dir, "i.bin", body.len() as u64, &sha(&body), false, &DownloadCtl::default()).is_err());
        for n in ["g.bin", "h.bin", "i.bin"] {
            assert!(!dir.join(n).exists() && !dir.join(format!("{n}.part")).exists(), "{n}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_refuses_plain_http_when_https_is_required_and_honours_cancel() {
        let dir = scratch("https");
        let ctl = DownloadCtl::default();
        let r = download_verified("http://127.0.0.1:9/x", &dir, "x", 1, &"0".repeat(64), true, &ctl);
        assert!(matches!(r, Err(DownloadError::Failed(m)) if m.contains("HTTPS")));
        let body = vec![7_u8; 1 << 20];
        let url = serve(body.clone(), body.len());
        let ctl = DownloadCtl::default();
        ctl.cancel();
        let r = download_verified(&url, &dir, "c.bin", body.len() as u64, &sha(&body), false, &ctl);
        assert_eq!(r, Err(DownloadError::Cancelled));
        assert!(!dir.join("c.bin").exists() && !dir.join("c.bin.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn zip_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (n, b) in entries {
            w.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn tgz_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut t = tar::Builder::new(Vec::new());
        for (n, b) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(b.len() as u64);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_mode(0o644);
            h.set_cksum();
            t.append_data(&mut h, n, *b).unwrap();
        }
        let raw = t.into_inner().unwrap();
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(&raw).unwrap();
        e.finish().unwrap()
    }

    fn install_from(archive: Vec<u8>, kind: ArchiveKind, dir: &Path) -> Result<PathBuf, DownloadError> {
        let url = serve(archive.clone(), archive.len());
        let url = format!("{url}.{}", if kind == ArchiveKind::Zip { "zip" } else { "tgz" });
        let hash = sha(&archive);
        let asset = RuntimeAsset {
            label: "test",
            url: &url,
            bytes: archive.len() as u64,
            sha256: &hash,
            kind,
            entry: "rt/lib/onnxruntime.lib",
            lib: "onnxruntime.lib",
        };
        install_runtime(dir, &asset, false, &DownloadCtl::default())
    }

    #[test]
    fn runtime_extraction_takes_only_the_exact_entry_and_records_its_hash() {
        for kind in [ArchiveKind::Zip, ArchiveKind::TarGz] {
            let dir = scratch("ex");
            let lib_bytes = b"fake runtime library";
            let decoy: (&str, &[u8]) = if kind == ArchiveKind::Zip { ("../evil.txt", b"x") } else { ("evil.txt", b"x") };
            let files: [(&str, &[u8]); 3] = [decoy, ("rt/lib/other.lib", b"y"), ("rt/lib/onnxruntime.lib", lib_bytes)];
            let archive = if kind == ArchiveKind::Zip { zip_with(&files) } else { tgz_with(&files) };
            let lib = install_from(archive, kind, &dir).unwrap();
            assert_eq!(std::fs::read(&lib).unwrap(), lib_bytes);
            assert_eq!(std::fs::read_to_string(sidecar(&lib)).unwrap().trim(), sha(lib_bytes));
            assert!(verify_runtime(&lib, || false).is_ok());
            assert!(!dir.join("evil.txt").exists() && !dir.parent().unwrap().join("evil.txt").exists());
            std::fs::write(&lib, b"tampered").unwrap();
            assert!(verify_runtime(&lib, || false).is_err());
            assert!(matches!(verify_runtime(&lib, || true), Err(HashError::Cancelled) | Err(HashError::Other(_))));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn reinstalling_over_a_corrupt_runtime_repairs_it_and_a_failed_reinstall_keeps_the_old_one() {
        let dir = scratch("repair");
        let good = zip_with(&[("rt/lib/onnxruntime.lib", b"fake runtime library")]);
        let lib = install_from(good.clone(), ArchiveKind::Zip, &dir).unwrap();
        std::fs::write(&lib, b"corrupt but").unwrap();
        assert!(verify_runtime(&lib, || false).is_err());
        let again = install_from(good, ArchiveKind::Zip, &dir).unwrap();
        assert_eq!(again, lib);
        assert!(verify_runtime(&lib, || false).is_ok());
        // An archive with a bad entry fails, and the repaired install stays valid.
        let bad = zip_with(&[("rt/lib/other.lib", b"y")]);
        assert!(install_from(bad, ArchiveKind::Zip, &dir).is_err());
        assert!(verify_runtime(&lib, || false).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_replaces_an_existing_file_and_a_failed_one_leaves_it_untouched() {
        let dir = scratch("replace");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f.bin"), b"old corrupt bytes").unwrap();
        let body = b"fresh verified".to_vec();
        let url = serve(body.clone(), body.len());
        let bad = download_verified(&url, &dir, "f.bin", body.len() as u64, &"0".repeat(64), false, &DownloadCtl::default());
        assert!(bad.is_err());
        assert_eq!(std::fs::read(dir.join("f.bin")).unwrap(), b"old corrupt bytes");
        let url = serve(body.clone(), body.len());
        download_verified(&url, &dir, "f.bin", body.len() as u64, &sha(&body), false, &DownloadCtl::default()).unwrap();
        assert_eq!(std::fs::read(dir.join("f.bin")).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_archive_without_the_entry_or_with_an_oversized_one_is_rejected() {
        let dir = scratch("bad");
        let none = zip_with(&[("rt/lib/other.lib", b"y")]);
        let e = install_from(none, ArchiveKind::Zip, &dir).unwrap_err().to_string();
        assert!(e.contains("no rt/lib/onnxruntime.lib"), "{e}");
        let tgz = tgz_with(&[("unrelated", b"y")]);
        assert!(install_from(tgz, ArchiveKind::TarGz, &dir).is_err());
        assert!(!runtime_dir_in(&dir).join("onnxruntime.lib").exists());
        let mut sink = Vec::new();
        let r = bounded_copy(&mut std::io::empty(), &mut sink, MAX_LIB_BYTES + 1, &DownloadCtl::default());
        assert!(r.is_err());
        let r = bounded_copy(&mut std::io::Cursor::new(vec![1_u8; 10]), &mut sink, 5, &DownloadCtl::default());
        assert!(r.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
