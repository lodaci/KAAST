//! App desktop di KAAST: ospitare un film o entrare in una stanza senza terminale.
//!
//! La riproduzione resta negli strumenti `kaast-host` e `kaast-viewer`, che l'app avvia
//! come processi accanto a sé (stessa cartella dell'eseguibile, altrimenti dal PATH) con
//! `--json`: le righe `@kaast {...}` diventano eventi per l'interfaccia, il resto finisce
//! nel registro. I comandi di pausa e salto passano dallo standard input di `kaast-host`;
//! le finestre del film li accettano anche da tastiera.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;

use kaast_core::SessionCode;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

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

/// Il processo in corso (host o spettatore): uno alla volta.
#[derive(Default)]
struct Running(Mutex<Option<(Child, Option<ChildStdin>)>>);

/// Dove si trova uno strumento di KAAST: `KAAST_BIN_DIR`, la cartella dell'app, poi il PATH.
fn tool_path(name: &str) -> PathBuf {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let dirs = std::env::var_os("KAAST_BIN_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(PathBuf::from)),
        );
    for dir in dirs {
        let p = dir.join(&file);
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from(file)
}

#[derive(Clone, Serialize)]
struct Exit {
    code: Option<i32>,
}

fn start(app: &AppHandle, running: &Running, tool: &str, args: Vec<String>) -> Result<(), String> {
    let mut slot = running.0.lock().expect("processo");
    if let Some((child, _)) = slot.as_mut() {
        if matches!(child.try_wait(), Ok(None)) {
            return Err("c'è già una sessione in corso: chiudila prima".into());
        }
    }
    let path = tool_path(tool);
    let mut cmd = Command::new(&path);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Nessuna finestra di console accanto a quella del film.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("impossibile avviare {}: {e}", path.display()))?;
    let stdin = child.stdin.take();
    if let Some(out) = child.stdout.take() {
        let app = app.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                match line.strip_prefix("@kaast ") {
                    Some(json) => match serde_json::from_str::<serde_json::Value>(json) {
                        Ok(v) => {
                            let _ = app.emit("kaast-event", v);
                        }
                        Err(_) => {
                            let _ = app.emit("kaast-log", line);
                        }
                    },
                    None => {
                        let _ = app.emit("kaast-log", line);
                    }
                }
            }
            // Fine dello standard output: il processo è terminato (o sta terminando).
            let mut code = None;
            for _ in 0..40 {
                let status = app
                    .state::<Running>()
                    .0
                    .lock()
                    .expect("processo")
                    .as_mut()
                    .and_then(|(c, _)| c.try_wait().ok().flatten());
                if let Some(s) = status {
                    code = s.code();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let _ = app.emit("kaast-exit", Exit { code });
        });
    }
    if let Some(err) = child.stderr.take() {
        let app = app.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = app.emit("kaast-log", line);
            }
        });
    }
    *slot = Some((child, stdin));
    Ok(())
}

fn network_args(server: &str, lan: bool) -> Vec<String> {
    let mut args = Vec::new();
    if !server.trim().is_empty() {
        args.extend(["--server".into(), server.trim().into()]);
    }
    if lan {
        args.push("--lan".into());
    }
    args
}

/// Apre una stanza per il file scelto e la finestra del film sul computer di chi ospita.
#[tauri::command]
fn start_host(
    app: AppHandle,
    running: State<'_, Running>,
    file: String,
    server: String,
    lan: bool,
) -> Result<(), String> {
    if file.trim().is_empty() {
        return Err("scegli prima un video".into());
    }
    let mut args = vec![file, "--json".into()];
    args.extend(network_args(&server, lan));
    start(&app, &running, "kaast-host", args)
}

/// Entra in una stanza con il codice ricevuto.
#[tauri::command]
fn join_room(
    app: AppHandle,
    running: State<'_, Running>,
    code: String,
    server: String,
    lan: bool,
) -> Result<(), String> {
    let code: SessionCode = code
        .trim()
        .to_uppercase()
        .parse()
        .map_err(|e| format!("codice non valido: {e}"))?;
    let mut args = vec![code.to_string(), "--json".into()];
    args.extend(network_args(&server, lan));
    start(&app, &running, "kaast-viewer", args)
}

/// Comando per `kaast-host`, come scritto nel suo terminale: `p`, `+10`, `-10`, `vai 1:23`.
#[tauri::command]
fn host_command(running: State<'_, Running>, command: String) -> Result<(), String> {
    let mut slot = running.0.lock().expect("processo");
    let stdin = slot
        .as_mut()
        .and_then(|(_, s)| s.as_mut())
        .ok_or("nessuna stanza aperta")?;
    writeln!(stdin, "{}", command.trim())
        .and_then(|()| stdin.flush())
        .map_err(|e| format!("comando non inviato: {e}"))
}

/// Chiude la sessione in corso.
#[tauri::command]
fn stop(running: State<'_, Running>) {
    let mut slot = running.0.lock().expect("processo");
    if let Some((child, stdin)) = slot.as_mut() {
        // Prima con garbo (kaast-host chiude le connessioni), poi d'autorità.
        if let Some(s) = stdin.as_mut() {
            let _ = writeln!(s, "q");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while matches!(child.try_wait(), Ok(None)) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = child.kill();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Running::default())
        .invoke_handler(tauri::generate_handler![
            system_info,
            start_host,
            join_room,
            host_command,
            stop
        ])
        .build(tauri::generate_context!())
        .expect("errore all'avvio di KAAST")
        .run(|app, event| {
            // Chiudendo l'app si chiude anche la sessione.
            if let tauri::RunEvent::Exit = event {
                stop(app.state::<Running>());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_arguments() {
        assert!(network_args("  ", false).is_empty());
        assert_eq!(
            network_args("wss://esempio/ws", true),
            ["--server", "wss://esempio/ws", "--lan"]
        );
    }
}
