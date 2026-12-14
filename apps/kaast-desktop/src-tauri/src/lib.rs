use kaast_core::{Mode, Resolution, SessionCode, StreamConfig};
use serde::Serialize;

#[derive(Serialize)]
struct SystemInfo {
    os: &'static str,
    arch: &'static str,
    version: &'static str,
}

#[tauri::command]
fn system_info() -> SystemInfo {
    SystemInfo {
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        version: env!("CARGO_PKG_VERSION"),
    }
}

/// Codice di prova: nel flusso reale lo assegna il server di segnalazione.
#[tauri::command]
fn preview_session_code() -> String {
    SessionCode::generate().to_string()
}

#[tauri::command]
fn recommended_config(width: u32, height: u32, fps: u32, fedele: bool) -> StreamConfig {
    let mode = if fedele { Mode::Fedele } else { Mode::Fluida };
    StreamConfig::recommended(Resolution::new(width, height), fps, mode)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            system_info,
            preview_session_code,
            recommended_config
        ])
        .run(tauri::generate_context!())
        .expect("errore all'avvio di KAAST");
}
