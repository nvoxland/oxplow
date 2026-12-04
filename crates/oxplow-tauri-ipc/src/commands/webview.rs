//! The OS clipboard, read for the person's paste.

use crate::error::IpcError;

/// Read clipboard text via the OS. Routed through Rust so we don't
/// have to grant the renderer the broader Tauri clipboard plugin permission.
#[tauri::command]
#[specta::specta]
pub async fn clipboard_read_text(app: tauri::AppHandle) -> Result<String, IpcError> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    app.clipboard()
        .read_text()
        .map_err(|e| IpcError::internal(format!("clipboard read: {e}")))
}
