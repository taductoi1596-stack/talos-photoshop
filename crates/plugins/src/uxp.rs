//! Read-only UXP discovery. Scanning never evaluates scripts or follows a package out of its root.
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Panel {
    pub id: String,
    pub panel: String,
    pub name: String,
    pub label: String,
    pub version: String,
    pub manifest_version: u64,
    pub root: PathBuf,
    pub main: String,
    pub width: u32,
    pub height: u32,
    pub startup: bool,
    pub jsxbin: bool,
    pub warnings: Vec<String>,
}

impl Panel {
    pub fn key(&self) -> String {
        format!("{}:{}", self.id, self.panel)
    }
}

#[derive(Default, Debug, Serialize)]
pub struct Catalog {
    pub roots: Vec<PathBuf>,
    pub panels: Vec<Panel>,
    /// Files requiring a separate host. Never loaded into this process.
    pub external: Vec<PathBuf>,
    pub errors: Vec<String>,
    pub revision: u64,
}

/// Raw file limits including embedded data. The worker separately bounds parsed code.
pub const MAX_SCRIPT: u64 = 96 * 1024 * 1024;
pub const MAX_PACKAGE_SCRIPTS: u64 = 192 * 1024 * 1024;

pub fn relative(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1024
        && !name.contains([':', '\\', '\0'])
        && name.split('/').all(|part| !matches!(part, "" | "..") && (part == "." || !part.ends_with([' ', '.'])))
}

/// Resolve a package-relative reference (such as `<script src>` or `<link href>`) against a
/// base folder inside the plug-in package, stripping query/hash suffixes and collapsing `.`/`..`.
pub fn resolve_rel(base_dir: &str, reference: &str) -> Option<String> {
    let trimmed = reference.split(['?', '#']).next()?.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.len() > 1024 || trimmed.contains(['\\', ':', '\0']) {
        return None;
    }
    let mut parts = Vec::new();
    for part in base_dir.split('/').chain(trimmed.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            v => parts.push(v),
        }
    }
    let path = parts.join("/");
    relative(&path).then_some(path)
}

#[cfg(not(target_arch = "wasm32"))]
pub struct Package(cap_std::fs::Dir);

#[cfg(not(target_arch = "wasm32"))]
impl Package {
    pub fn open(path: &Path) -> Result<Self, String> {
        let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !meta.is_dir() || meta.is_symlink() {
            return Err("Expected a local directory".into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err("Reparse points are not allowed".into());
            }
        }
        cap_std::fs::Dir::open_ambient_dir(path, cap_std::ambient_authority()).map(Self).map_err(|e| e.to_string())
    }

    pub fn file_size(&self, name: &str) -> Option<u64> {
        if !relative(name) {
            return None;
        }
        self.0.metadata(name).ok().filter(|m| m.is_file()).map(|m| m.len())
    }

    pub fn is_folder(&self, name: &str) -> bool {
        relative(name) && self.0.metadata(name).is_ok_and(|m| m.is_dir())
    }

    pub fn contains(&self, name: &str) -> bool {
        self.file_size(name).is_some()
    }

    /// Local, size-bounded artwork for the panel. The caller cannot supply a wider root.
    pub fn artwork(&self, name: &str) -> Result<Vec<u8>, String> {
        use std::io::Read;
        const LIMIT: u64 = 12 * 1024 * 1024;
        if !relative(name) {
            return Err("Invalid image path".into());
        }
        let file = self.0.open(name).map_err(|e| e.to_string())?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > LIMIT {
            return Err("Invalid or oversized panel image".into());
        }
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > LIMIT {
            return Err("Oversized panel image".into());
        }
        Ok(bytes)
    }

    pub fn read(&self, name: &str, limit: u64) -> Result<String, String> {
        let mut s = self.read_verbatim(name, limit)?;
        if s.starts_with('\u{feff}') {
            s.remove(0);
        }
        Ok(s)
    }

    /// Read UTF-8 without dropping a byte order mark from a file passed to another host.
    pub fn read_verbatim(&self, name: &str, limit: u64) -> Result<String, String> {
        use std::io::Read;
        if !relative(name) {
            return Err(format!("Invalid package path: {name}"));
        }
        let file = self.0.open(name).map_err(|e| format!("{name}: {e}"))?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > limit {
            return Err(format!("Invalid or oversized file: {name}"));
        }
        let mut s = String::new();
        file.take(limit.saturating_add(1)).read_to_string(&mut s).map_err(|e| format!("{name}: {e}"))?;
        if s.len() as u64 > limit {
            return Err(format!("Oversized file: {name}"));
        }
        Ok(s)
    }
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or_else(|| format!("Missing or invalid {key}"))
}

fn identifier(v: &Value) -> Result<String, String> {
    let id = field(v, "id")?;
    if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
        return Err("Invalid UXP id".into());
    }
    Ok(id.into())
}

pub fn parse(root: &Path, manifest: &str) -> Result<Vec<Panel>, String> {
    if manifest.len() > 256 * 1024 {
        return Err("Manifest too large".into());
    }
    let m: Value = serde_json::from_str(manifest).map_err(|e| e.to_string())?;
    let manifest_version = m.get("manifestVersion").and_then(Value::as_u64).filter(|v| matches!(v, 4 | 5)).ok_or("Expected manifest v4 or v5")?;
    let host = m.get("host").ok_or("Missing host")?;
    let ps = |h: &Value| h.get("app").and_then(Value::as_str) == Some("PS");
    if !ps(host) && !host.as_array().is_some_and(|list| list.iter().any(ps)) {
        return Err("Manifest does not target Photoshop".into());
    }
    let id = identifier(&m)?;
    let name = field(&m, "name")?;
    let version = field(&m, "version")?;
    let main = field(&m, "main")?;
    if !relative(main) {
        return Err("Invalid main path".into());
    }
    let entries = m.get("entrypoints").and_then(Value::as_array).filter(|a| a.len() <= 64).ok_or("Missing or excessive entrypoints")?;
    let mut out = Vec::new();
    for ep in entries.iter().filter(|e| e.get("type").and_then(Value::as_str) == Some("panel")) {
        let panel = identifier(ep)?;
        if out.iter().any(|p: &Panel| p.panel == panel) {
            return Err("Duplicate panel id".into());
        }
        let label = ep
            .get("label")
            .and_then(|v| v.as_str().or_else(|| v.get("default")?.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .unwrap_or(name);
        let dim = |k: &str, d: u64| ep.get("preferredDockedSize").and_then(|v| v.get(k)).and_then(Value::as_u64).unwrap_or(d).clamp(160, 1200) as u32;
        let startup = ep.get("runOnStartup").or_else(|| m.get("runOnStartup")).and_then(Value::as_bool).unwrap_or(false);
        out.push(Panel {
            id: id.clone(),
            panel,
            name: name.into(),
            label: label.into(),
            version: version.into(),
            manifest_version,
            root: root.into(),
            main: main.into(),
            width: dim("width", 320),
            height: dim("height", 480),
            startup,
            jsxbin: false,
            warnings: Vec::new(),
        });
    }
    if out.is_empty() {
        return Err("No panel entry point".into());
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn inspect(dir: &Path) -> Result<Vec<Panel>, String> {
    let pkg = Package::open(dir)?;
    let mut panels = parse(dir, &pkg.read("manifest.json", 256 * 1024)?)?;
    if let Some(first) = panels.first() {
        let main = first.main.clone();
        let meta = pkg.0.metadata(&main).map_err(|e| format!("{main}: {e}"))?;
        if !meta.is_file() {
            return Err("Expected main file".into());
        }
        if main.to_ascii_lowercase().ends_with(".html") {
            let html = pkg.read(&main, 2 * 1024 * 1024)?;
            let base = main.rsplit_once('/').map_or(String::new(), |(d, _)| format!("{d}/"));
            // Advisory diagnostics only. Actual script loading uses the HTML parser in the worker.
            let mut warnings = vec![];
            let mut jsxbin = html.contains("@JSXBIN@");
            let mut remaining = 512 * 1024u64;
            let mut total = 0_u64;
            for tag in html.split("<script").skip(1).take(128) {
                let Some((attrs, _)) = tag.split_once('>') else { continue };
                let Some((_, src)) = attrs.split_once("src=") else { continue };
                let Some(q) = src.chars().next().filter(|c| matches!(c, '"' | '\'')) else { continue };
                let Some((file, _)) = src.get(1..).and_then(|s| s.split_once(q)) else { continue };
                if file.len() > 1024 {
                    return Err("Script path too long".into());
                }
                let Some(path) = resolve_rel(&base, file) else { continue };
                let meta = pkg.0.metadata(&path).ok().filter(|m| m.is_file());
                if let Some(meta) = meta {
                    total = total.saturating_add(meta.len());
                    if meta.len() > MAX_SCRIPT {
                        warnings.push(format!("Script exceeds 96 MiB: {path}"));
                    }
                    if !jsxbin
                        && remaining > 0
                        && let Ok(file) = pkg.0.open(&path)
                    {
                        use std::io::Read;
                        let mut prefix = Vec::new();
                        let limit = remaining.min(65536);
                        remaining = remaining.saturating_sub(meta.len().min(limit));
                        if file.take(limit).read_to_end(&mut prefix).is_ok() {
                            jsxbin = prefix.windows(8).any(|w| w == b"@JSXBIN@");
                        }
                    }
                } else {
                    warnings.push(format!("Missing or inaccessible: {path}"));
                }
                if warnings.len() >= 8 {
                    break;
                }
            }
            if total > MAX_PACKAGE_SCRIPTS {
                warnings.push("Scripts exceed 192 MiB".into());
            }
            for p in &mut panels {
                p.jsxbin = jsxbin;
                p.warnings.clone_from(&warnings);
            }
        }
    }
    Ok(panels)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn scan(roots: Vec<PathBuf>) -> Catalog {
    let mut c = Catalog::default();
    let mut seen = std::collections::BTreeMap::new();
    for root in roots.into_iter().take(2) {
        let root = root.canonicalize().unwrap_or(root);
        if c.roots.contains(&root) {
            continue;
        }
        c.roots.push(root.clone());
        let entries = match std::fs::read_dir(&root) {
            Ok(r) => r,
            Err(e) => {
                c.errors.push(format!("{}: {e}", root.display()));
                continue;
            }
        };
        let mut paths = vec![];
        for (i, entry) in entries.enumerate() {
            if i >= 1024 {
                c.errors.push("Folder scan limit reached (1024)".into());
                break;
            }
            match entry {
                Ok(e) if e.file_type().is_ok_and(|f| f.is_dir() || f.is_symlink()) => paths.push(e.path()),
                Ok(e)
                    if c.external.len() < 128
                        && e.file_type().is_ok_and(|f| f.is_file())
                        && e.path()
                            .extension()
                            .and_then(|v| v.to_str())
                            .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "8bf" | "jsx" | "jsxbin")) =>
                {
                    c.external.push(e.path())
                }
                Err(e) => c.errors.push(e.to_string()),
                _ => {}
            }
        }
        paths.sort();
        for path in paths {
            if c.panels.len() >= 128 || c.errors.len() >= 128 {
                c.errors.push("UXP discovery limit reached".into());
                return c;
            }
            if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Plug-ins")) && !path.join("manifest.json").is_file() {
                c.errors.push(format!("Nested Plug-ins folder: {}", path.display()));
                continue;
            }
            match inspect(&path) {
                Ok(panels) => {
                    if let Some(first) = panels.first() {
                        if let Some(old) = seen.get(&first.id) {
                            c.errors.push(format!("Duplicate {}: {} / {old}", first.id, path.display()));
                            continue;
                        }
                        seen.insert(first.id.clone(), path.display().to_string());
                    }
                    c.panels.extend(panels.into_iter().take(128_usize.saturating_sub(c.panels.len())));
                }
                Err(e) => c.errors.push(format!("{}: {e}", path.display())),
            }
        }
    }
    c.external.sort();
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn folder_scan_warns_without_executing_and_handles_removal() {
        let base = std::env::temp_dir().join(format!(
            "photocraft-uxp-scan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir(&base).unwrap();
        for name in ["PS.8BF", "Plugin.JsX", "Panel.jsxbin", "other.dll"] {
            std::fs::write(base.join(name), b"mock").unwrap();
        }
        let pkg = Package::open(&base).unwrap();
        assert_eq!(pkg.artwork("PS.8BF").unwrap(), b"mock");
        let verbatim = "\u{feff}header\r\n";
        std::fs::write(base.join("Plugin.JsX"), verbatim).unwrap();
        assert_eq!(pkg.read("Plugin.JsX", 128).unwrap(), "header\r\n");
        assert_eq!(pkg.read_verbatim("Plugin.JsX", 128).unwrap(), verbatim);
        assert!(pkg.read_verbatim("Plugin.JsX", 8).is_err());
        for bad in ["../outside.png", "https://example.test/a.jpg", "//host/share", "C:/outside.png", "nul:stream"] {
            assert!(pkg.artwork(bad).is_err());
        }
        drop(pkg);
        let scan_external = scan(vec![base.clone()]);
        assert_eq!(scan_external.external.len(), 3);
        assert!(scan_external.panels.is_empty());
        for name in ["PS.8BF", "Plugin.JsX", "Panel.jsxbin", "other.dll"] {
            std::fs::remove_file(base.join(name)).unwrap();
        }
        let dir = base.join("Demo");
        std::fs::create_dir(&dir).unwrap();
        let m = json!({"host":{"app":"PS"},"manifestVersion":5,"version":"1","name":"Demo","id":"demo","main":"index.html","entrypoints":[{"id":"p","type":"panel"}],"runOnStartup":true});
        std::fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
        std::fs::write(dir.join("index.html"), r#"<script src="data.js"></script><script src="missing.js"></script>"#).unwrap();
        std::fs::write(dir.join("data.js"), "@JSXBIN@").unwrap();
        let package = Package::open(&base).unwrap();
        assert!(package.is_folder("Demo"));
        assert!(!package.is_folder("Demo/data.js"));
        assert!(!package.is_folder("../Demo"));
        drop(package);
        let catalog = scan(vec![base.clone()]);
        assert!(catalog.errors.is_empty());
        assert_eq!(catalog.panels.len(), 1);
        let p = &catalog.panels[0];
        assert!(p.startup && p.jsxbin);
        assert_eq!(p.warnings, ["Missing or inaccessible: missing.js"]);
        assert_eq!(resolve_rel("panels/main", "../shared/app.js?v=2#init").as_deref(), Some("panels/shared/app.js"));
        assert!(resolve_rel("panels", "../../escape.js").is_none());
        assert!(resolve_rel("", "/abs.js").is_none());
        for name in ["manifest.json", "index.html", "data.js"] {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
        assert!(scan(vec![base.clone()]).panels.is_empty());
        std::fs::remove_dir(base).unwrap();
    }
    #[test]
    fn rejects_escapes_and_handles_multiple_panels() {
        let mut m = json!({"id":"test.uxp","host":[{"app":"PS"}],"version":"1","manifestVersion":4,"name":" Test ","main":"./index.html","entrypoints":[{"id":"first","type":"panel"},{"id":"next","type":"panel"}]});
        let parsed = parse(Path::new("."), &m.to_string()).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "Test");
        for main in ["../evil", "C:/secret", "//server/file", "a\\b", "/root", "a/../b", "a/.../b", "dir/file:ads"] {
            m["main"] = json!(main);
            assert!(parse(Path::new("."), &m.to_string()).is_err());
        }
        m["main"] = json!("index.html");
        m["host"] = json!({"app":"AI"});
        assert!(parse(Path::new("."), &m.to_string()).is_err());
    }
}
