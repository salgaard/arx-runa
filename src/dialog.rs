//! Thin wasm-bindgen extern for the `tauri-plugin-dialog` JS surface.
//!
//! In Tauri 2.x, plugins are dynamically loaded and expose `window.__TAURI_PLUGIN_DIALOG__`.
//! This module wraps those async functions for use in WASM.
//!
//! Note: These APIs are only available in the Tauri desktop app context. In browser
//! development, the Tauri plugin bridge is unavailable, and these functions return None.

use serde_json::json;
use wasm_bindgen::prelude::*;

/// Checks if the Tauri dialog plugin is available (i.e., we're in a Tauri context, not browser dev).
fn is_tauri_context() -> bool {
    use wasm_bindgen::JsValue;
    match web_sys::window() {
        Some(window) => {
            let dialog_plugin =
                js_sys::Reflect::get(&window, &JsValue::from_str("__TAURI_PLUGIN_DIALOG__"));
            if let Ok(plugin_obj) = dialog_plugin
                && !plugin_obj.is_undefined()
                && !plugin_obj.is_null()
            {
                return true;
            }
            web_sys::console::warn_1(&JsValue::from_str(
                "Tauri dialog plugin not available — running in browser or plugin not initialized",
            ));
            false
        }
        None => false,
    }
}

/// Opens a native directory picker dialog.
///
/// Returns `Some(path)` when the user selects a directory, `None` when cancelled.
/// Returns `None` if running in browser dev mode (Tauri plugin unavailable).
pub async fn open_file_dialog() -> Option<String> {
    if !is_tauri_context() {
        return None;
    }

    let window = web_sys::window()?;
    let dialog_plugin =
        js_sys::Reflect::get(&window, &JsValue::from_str("__TAURI_PLUGIN_DIALOG__")).ok()?;
    let open_fn = js_sys::Reflect::get(&dialog_plugin, &JsValue::from_str("open")).ok()?;

    let opts = serde_wasm_bindgen::to_value(&json!({
        "multiple": false,
        "directory": false,
    }))
    .ok()?;

    let promise = open_fn
        .dyn_into::<js_sys::Function>()
        .ok()?
        .call1(&dialog_plugin, &opts)
        .ok()?;
    let result = js_sys::Promise::resolve(&promise);
    let result_val = wasm_bindgen_futures::JsFuture::from(result).await.ok()?;

    if result_val.is_null() || result_val.is_undefined() {
        return None;
    }
    result_val.as_string()
}

/// Opens a native file picker dialog filtered to `.arxshare` files.
///
/// Returns `Some(path)` when the user selects a file, `None` when cancelled.
/// Returns `None` if running in browser dev mode (Tauri plugin unavailable).
pub async fn open_file_dialog_arxshare() -> Option<String> {
    if !is_tauri_context() {
        return None;
    }

    let window = web_sys::window()?;
    let dialog_plugin =
        js_sys::Reflect::get(&window, &JsValue::from_str("__TAURI_PLUGIN_DIALOG__")).ok()?;
    let open_fn = js_sys::Reflect::get(&dialog_plugin, &JsValue::from_str("open")).ok()?;

    let opts = serde_wasm_bindgen::to_value(&json!({
        "multiple": false,
        "directory": false,
        "filters": [{ "name": "Arx Runa Share", "extensions": ["arxshare"] }],
    }))
    .ok()?;

    let promise = open_fn
        .dyn_into::<js_sys::Function>()
        .ok()?
        .call1(&dialog_plugin, &opts)
        .ok()?;
    let result = js_sys::Promise::resolve(&promise);
    let result_val = wasm_bindgen_futures::JsFuture::from(result).await.ok()?;

    if result_val.is_null() || result_val.is_undefined() {
        return None;
    }
    result_val.as_string()
}

/// Opens a native directory picker dialog.
///
/// Returns `Some(path)` when the user selects a directory, `None` when cancelled.
/// Returns `None` if running in browser dev mode (Tauri plugin unavailable).
pub async fn open_directory_dialog() -> Option<String> {
    if !is_tauri_context() {
        return None;
    }

    let window = web_sys::window()?;
    let dialog_plugin =
        js_sys::Reflect::get(&window, &JsValue::from_str("__TAURI_PLUGIN_DIALOG__")).ok()?;
    let open_fn = js_sys::Reflect::get(&dialog_plugin, &JsValue::from_str("open")).ok()?;

    let opts = serde_wasm_bindgen::to_value(&json!({
        "multiple": false,
        "directory": true,
    }))
    .ok()?;

    let promise = open_fn
        .dyn_into::<js_sys::Function>()
        .ok()?
        .call1(&dialog_plugin, &opts)
        .ok()?;
    let result = js_sys::Promise::resolve(&promise);
    let result_val = wasm_bindgen_futures::JsFuture::from(result).await.ok()?;

    if result_val.is_null() || result_val.is_undefined() {
        return None;
    }
    result_val.as_string()
}

/// Returns a name for a new file that is certainly not a path. The dialog would open the folder in it, and the
/// name of a shared file comes from somebody else.
///
/// Characters that a file name can't have become `_`. Windows has more of them than macOS and Linux. So do the
/// invisible ones that turn the direction of the text around: with them, a program can look like a picture.
fn as_file_name(name: &str, is_windows: bool) -> String {
    let is_allowed = |character: char| {
        !character.is_control()
            && !matches!(character, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
            && character != '/'
            && !(is_windows && r#"\:*?"<>|"#.contains(character))
    };
    // `.` and `..` are folders.
    if name.chars().all(|character| ". ".contains(character)) {
        return "file".to_owned();
    }
    name.chars()
        .map(|character| {
            if is_allowed(character) {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// Returns whether the app runs on Windows, also if that can't be found out: it has the strictest names.
fn is_windows() -> bool {
    web_sys::window()
        .and_then(|window| window.navigator().user_agent().ok())
        .is_none_or(|user_agent| user_agent.contains("Windows"))
}

/// Opens a native single-file save dialog.
///
/// `default_name` is only used as a name, also if it is a path.
///
/// Returns `Some(path)` when the user selects a destination, `None` when cancelled.
/// Returns `None` if running in browser dev mode (Tauri plugin unavailable).
pub async fn open_save_dialog(default_name: Option<&str>) -> Option<String> {
    if !is_tauri_context() {
        return None;
    }

    let window = web_sys::window()?;
    let dialog_plugin =
        js_sys::Reflect::get(&window, &JsValue::from_str("__TAURI_PLUGIN_DIALOG__")).ok()?;
    let save_fn = js_sys::Reflect::get(&dialog_plugin, &JsValue::from_str("save")).ok()?;

    let mut opts_obj = json!({
        "directory": false,
    });
    if let Some(name) = default_name {
        opts_obj["defaultPath"] = json!(as_file_name(name, is_windows()));
    }
    let opts = serde_wasm_bindgen::to_value(&opts_obj).ok()?;

    let promise = save_fn
        .dyn_into::<js_sys::Function>()
        .ok()?
        .call1(&dialog_plugin, &opts)
        .ok()?;
    let result = js_sys::Promise::resolve(&promise);
    let result_val = wasm_bindgen_futures::JsFuture::from(result).await.ok()?;

    if result_val.is_null() || result_val.is_undefined() {
        return None;
    }
    result_val.as_string()
}

#[cfg(test)]
mod tests {
    use super::as_file_name;

    #[test]
    fn test_as_file_name_never_returns_a_path() {
        for (name, on_windows, elsewhere) in [
            ("photo.jpg", "photo.jpg", "photo.jpg"),
            (".gitignore", ".gitignore", ".gitignore"),
            ("../photo.jpg", ".._photo.jpg", ".._photo.jpg"),
            ("/etc/photo.jpg", "_etc_photo.jpg", "_etc_photo.jpg"),
            (
                r"C:\folder\photo.jpg",
                "C__folder_photo.jpg",
                r"C:\folder\photo.jpg",
            ),
            ("C:photo.jpg", "C_photo.jpg", "C:photo.jpg"),
            // An ordinary name on macOS and Linux.
            (
                "Meeting 10:30.txt",
                "Meeting 10_30.txt",
                "Meeting 10:30.txt",
            ),
            ("two\nlines.txt", "two_lines.txt", "two_lines.txt"),
            // Shown as `photoexe.jpg`.
            ("photo\u{202E}gpj.exe", "photo_gpj.exe", "photo_gpj.exe"),
            ("..", "file", "file"),
            ("", "file", "file"),
        ] {
            assert_eq!(as_file_name(name, true), on_windows, "{name:?}");
            assert_eq!(as_file_name(name, false), elsewhere, "{name:?}");
        }
    }
}
