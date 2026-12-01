mod gpu;
mod pdh;
mod process;
mod report;
mod session;
mod system;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tauri::{AppHandle, Manager, State};
use tauri_plugin_opener::OpenerExt;

use process::{ProcessEntry, Tracker};
use session::{Running, SessionConfig, SessionMeta};
use system::SystemInfo;

struct AppState {
    base: PathBuf,
    system: SystemInfo,
    running: Mutex<Option<Running>>,
    picker: Mutex<Option<Tracker>>,
}

#[tauri::command]
fn system_info(state: State<AppState>) -> SystemInfo {
    state.system.clone()
}

#[tauri::command]
fn data_dir(state: State<AppState>) -> String {
    state.base.display().to_string()
}

#[tauri::command(async)]
fn list_processes(state: State<AppState>) -> Vec<ProcessEntry> {
    let mut picker = state.picker.lock().unwrap();
    let tracker = picker.get_or_insert_with(Tracker::new);
    tracker.refresh();
    tracker.list()
}

#[tauri::command(async)]
fn start_session(app: AppHandle, state: State<AppState>, config: SessionConfig) -> Result<SessionMeta, String> {
    let mut running = state.running.lock().unwrap();
    // A session that ended by itself (its process exited) is collected here.
    if running.as_ref().is_some_and(Running::is_finished) {
        let _ = running.take().map(Running::stop);
    }
    if running.is_some() {
        return Err("A session is already running".into());
    }
    let r = session::start(app, &state.base, state.system.clone(), config)?;
    let meta = r.meta.clone();
    *running = Some(r);
    Ok(meta)
}

#[tauri::command(async)]
fn stop_session(state: State<AppState>) -> Result<SessionMeta, String> {
    let r = state.running.lock().unwrap().take().ok_or("No session is running")?;
    r.stop()
}

#[tauri::command]
fn current_session(state: State<AppState>) -> Option<SessionMeta> {
    let running = state.running.lock().unwrap();
    running.as_ref().filter(|r| !r.is_finished()).map(|r| r.meta.clone())
}

#[tauri::command(async)]
fn list_sessions(state: State<AppState>) -> Vec<SessionMeta> {
    session::list(&state.base)
}

/// Opens a report or folder inside the app's data folder.
#[tauri::command]
fn open_path(app: AppHandle, state: State<AppState>, path: String) -> Result<(), String> {
    let p = Path::new(&path);
    if !p.starts_with(&state.base) {
        return Err("Path is outside the Resource Monitor folder".into());
    }
    app.opener().open_path(path, None::<&str>).map_err(|e| e.to_string())
}

fn data_folder(app: &AppHandle) -> PathBuf {
    app.path()
        .document_dir()
        .map(|d| d.join("ResourceMonitor"))
        .or_else(|_| {
            std::env::current_exe().map(|e| e.parent().unwrap_or(Path::new(".")).join("ResourceMonitor"))
        })
        .unwrap_or_else(|_| PathBuf::from("ResourceMonitor"))
}

pub fn run() {
    if !webview::available() {
        webview::show_missing_message();
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let base = data_folder(app.handle());
            std::fs::create_dir_all(base.join("sessions"))?;
            app.manage(AppState {
                base,
                system: SystemInfo::detect(),
                running: Mutex::new(None),
                picker: Mutex::new(None),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            system_info,
            data_dir,
            list_processes,
            start_session,
            stop_session,
            current_session,
            list_sessions,
            open_path,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Resource Monitor");
}

mod webview {
    //! The window is drawn by Microsoft Edge WebView2. It ships with Windows 11
    //! and current Windows 10; if it is missing, explain how to get it.
    use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    pub fn available() -> bool {
        let mut version = PWSTR::null();
        let ok = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) }.is_ok();
        ok && !version.is_null()
    }

    pub fn show_missing_message() {
        unsafe {
            MessageBoxW(
                None,
                w!("Resource Monitor needs the Microsoft Edge WebView2 Runtime, which is not installed on this computer.\n\nDownload the \"Evergreen Bootstrapper\" from:\nhttps://developer.microsoft.com/microsoft-edge/webview2/\n\nThen start Resource Monitor again. (The installer version of Resource Monitor installs it automatically.)"),
                w!("Resource Monitor"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}
