//! Last-resort crash guard (AGENTS.md, Never crash).
//!
//! Code must return errors, never panic. This is the safety net for a panic that escapes anyway:
//! the hook logs it, and [`guard`] turns a panic during file import/export into an error the UI
//! shows, so the open documents stay in place. Commands get the same treatment in
//! `Session::execute`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock, PoisonError};

static LAST_PANIC: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<String>> {
    LAST_PANIC.get_or_init(|| Mutex::new(None))
}

/// Clears any stored panic text before starting a guarded loop.
pub fn clear_last_panic() {
    *slot().lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Returns the most recent panic message captured by [`install_hook`], if any.
pub fn last_panic() -> Option<String> {
    slot().lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Whether `msg` looks like a runtime `egui_wgpu` / `wgpu` device-loss or staging-buffer panic
/// (e.g. Windows Vulkan TDR or VRAM exhaustion during heavy local AI workloads).
pub fn is_gpu_renderer_panic(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    low.contains("egui_wgpu")
        || low.contains("egui-wgpu")
        || low.contains("staging buffer")
        || low.contains("device is lost")
        || low.contains("devicelost")
        || low.contains("outofmemory")
        || (low.contains("wgpu") && (low.contains("lost") || low.contains("buffer") || low.contains("validation")))
}

/// Log every panic (with its location) before the default hook prints it.
pub fn install_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info.to_string();
        *slot().lock().unwrap_or_else(PoisonError::into_inner) = Some(msg.clone());
        log::error!("Talos Photoshop internal error: {msg}");
        default(info);
    }));
}

/// Run `f`; a panic inside it becomes an `Err` naming `what`.
pub fn guard<T>(what: &str, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(format!("{what} failed with an internal error (logged); your open documents are unchanged")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_turns_a_panic_into_an_error() {
        let r: Result<(), String> = guard("Open", || panic!("boom"));
        assert!(r.unwrap_err().contains("Open failed"));
        assert_eq!(guard("Open", || Ok(3)), Ok(3));
        assert_eq!(guard::<()>("Open", || Err("bad file".into())), Err("bad file".into()));
    }

    #[test]
    fn detects_runtime_gpu_renderer_panics() {
        assert!(is_gpu_renderer_panic("panicked at egui-wgpu-0.36.2\\src\\renderer.rs:984:17: Failed to create staging buffer for index data"));
        assert!(is_gpu_renderer_panic("wgpu device is lost"));
        assert!(!is_gpu_renderer_panic("index out of bounds in parser"));
    }
}
