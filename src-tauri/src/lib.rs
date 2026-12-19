use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use free_worker_core::services::attachment_inbox::{import_files, DropTokenStore, ImportBatchResult};
use free_worker_core::services::pending_deletions::commit_due;
use free_worker_core::util::dates::today_iso;

use free_worker_core::db::{acquire_data_dir_lock, bootstrap, DataDirLock};
use free_worker_core::services::backup::{restore_with_ticket, RestoreTicket, RestoreTicketStore};
use free_worker_core::router::{dispatch_ipc, ApiResponse, RouterContext};
use free_worker_core::rules::loader::{import_pack_file, PackMeta};
use free_worker_core::seed::seed_checklist;
use free_worker_core::services::agenda::{today_agenda, TodayAgendaOptions};
use free_worker_core::services::attachments::{ingest_attachment_file, verified_attachment_path, Attachment, AttachmentInput};
use free_worker_core::settings::{claim_startup_notification, get_startup_notification_settings};
use rusqlite::Connection;
use serde_json::Value;
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;

pub struct AppState {
    _instance: DataDirLock,
    restore_tickets: RestoreTicketStore,
    drops: DropTokenStore,
    conn: Arc<Mutex<Connection>>,
    ctx: RouterContext,
}

#[tauri::command]
async fn pick_restore_file(app: tauri::AppHandle) -> Result<Option<RestoreTicket>, String> {
    let picked = app
        .dialog()
        .file()
        .add_filter("free-worker Backup", &["fwbak"])
        .blocking_pick_file();
    let Some(file) = picked else { return Ok(None) };
    let path = file
        .into_path()
        .map_err(|_| "restore_file_invalid".to_string())?;
    app.state::<AppState>()
        .restore_tickets
        .issue(&path, now_ms())
        .map(Some)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn restore_backup(app: tauri::AppHandle, request: Value) -> Result<ApiResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut conn = state
            .conn
            .lock()
            .map_err(|_| "database lock poisoned".to_string())?;
        Ok(restore_with_ticket(
            &mut conn,
            &state.ctx,
            &state.restore_tickets,
            Some(request),
            now_ms(),
        ))
    })
    .await
    .map_err(|_| "restore task failed".to_string())?
}

#[tauri::command]
fn api_request(
    state: State<'_, AppState>,
    method: String,
    path: String,
    body: Option<Value>,
) -> Result<ApiResponse, String> {
    let mut conn = state
        .conn
        .lock()
        .map_err(|_| "database lock poisoned".to_string())?;
    Ok(dispatch_ipc(&mut conn, &state.ctx, &method, &path, body))
}

#[tauri::command]
fn get_data_dir(state: State<'_, AppState>) -> String {
    state.ctx.data_dir.to_string_lossy().to_string()
}

#[tauri::command]
async fn save_text_file(
    app: tauri::AppHandle,
    default_name: String,
    content: String,
) -> Result<Option<String>, String> {
    export_text_file(app, default_name, content, TextExportEncoding::Utf8).await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum TextExportEncoding {
    Utf8,
    Utf8Bom,
}

fn encode_text(content: &str, encoding: TextExportEncoding) -> Vec<u8> {
    let mut bytes = Vec::new();
    if matches!(encoding, TextExportEncoding::Utf8Bom) {
        bytes.extend_from_slice(b"\xEF\xBB\xBF");
    }
    bytes.extend_from_slice(content.as_bytes());
    bytes
}

fn write_text_export(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().ok_or_else(|| io::Error::new(
        io::ErrorKind::InvalidInput, "保存先のフォルダーを確認できません",
    ))?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let (staged, mut file) = loop {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let staged = parent.join(format!(".free-worker-export-{}-{sequence}.tmp", std::process::id()));
        match options.open(&staged) {
            Ok(file) => break (staged, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| fs::rename(&staged, path));
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

#[tauri::command]
async fn export_text_file(
    app: tauri::AppHandle,
    default_name: String,
    content: String,
    encoding: TextExportEncoding,
) -> Result<Option<String>, String> {
    let picked = app.dialog().file().set_file_name(&default_name).blocking_save_file();
    let Some(file) = picked else {
        return Ok(None);
    };
    let path = file.into_path().map_err(|error| error.to_string())?;
    write_text_export(&path, &encode_text(&content, encoding)).map_err(|error| error.to_string())?;
    Ok(Some(path.to_string_lossy().to_string()))
}

#[tauri::command]
async fn generate_accountant_pack(
    app: tauri::AppHandle,
    request: free_worker_core::services::accountant_pack::PackRequest,
) -> Result<Value, ApiResponse> {
    use free_worker_core::services::accountant_pack;
    let today = today_iso();
    request.validate(&today).map_err(ApiResponse::from_error)?;
    let Some(folder) = app.dialog().file().blocking_pick_folder() else {
        return Ok(serde_json::json!({"cancelled": true}));
    };
    let parent = folder.into_path().map_err(|_| ApiResponse::err(400, "pack_output_invalid", None))?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut conn = state.conn.lock().map_err(|_| ApiResponse::err(500, "database_lock", None))?;
        let utc = free_worker_core::util::dates::now_iso_utc();
        let generated_at = format!("{}Z", &utc[..19]);
        let pack = accountant_pack::generate(
            &mut conn, &state.ctx, request, &parent, &today, &generated_at, "local_user",
        ).map_err(ApiResponse::from_error)?;
        Ok(serde_json::json!({
            "cancelled": false, "dirName": pack.dir_name, "path": pack.dir,
            "packDigest": pack.pack_digest, "manifestSha256": pack.manifest_sha256,
            "fileCount": pack.file_count, "isProvisionalDraft": pack.is_provisional_draft
        }))
    }).await.map_err(|_| ApiResponse::err(500, "pack_generation_failed", None))?
}

#[tauri::command]
fn export_pdf_print(window: tauri::WebviewWindow) -> Result<(), String> {
    window.eval("window.print()").map_err(|error| error.to_string())
}

#[tauri::command]
async fn import_rule_pack_file(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<PackMeta>, String> {
    let selected = app.dialog().file().add_filter("JSON", &["json"]).blocking_pick_file();
    let Some(file) = selected else {
        return Ok(None);
    };
    let path = file.into_path().map_err(|e| e.to_string())?;
    let mut conn = state.conn.lock().map_err(|_| "database lock poisoned".to_string())?;
    let (pack, _) = import_pack_file(&mut conn, &path, "local_user").map_err(|e| e.to_string())?;
    Ok(Some(pack))
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

fn import_inbox(state: &AppState, paths: &[PathBuf]) -> Result<ImportBatchResult, ApiResponse> {
    let mut conn = state.conn.lock().map_err(|_| ApiResponse::err(500, "database_lock", None))?;
    import_files(&mut conn, &state.ctx.data_dir, paths, "local_user", &today_iso())
        .map_err(ApiResponse::from_error)
}

#[tauri::command]
async fn attachment_inbox_pick(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<ImportBatchResult, ApiResponse> {
    let picked = app.dialog().file()
        .add_filter("証憑ファイル", &["pdf", "png", "jpg", "jpeg", "webp", "csv", "txt"])
        .blocking_pick_files();
    let Some(files) = picked else { return Ok(ImportBatchResult::default()) };
    let paths = files.into_iter().map(|file| file.into_path())
        .collect::<Result<Vec<_>, _>>().map_err(|_| ApiResponse::err(400, "unreadable", None))?;
    import_inbox(&state, &paths)
}

#[tauri::command]
async fn attachment_inbox_drop(
    state: State<'_, AppState>,
    drop_token: String,
) -> Result<ImportBatchResult, ApiResponse> {
    let paths = state.drops.take(&drop_token, now_ms()).map_err(ApiResponse::from_error)?;
    import_inbox(&state, &paths)
}

#[tauri::command]
async fn import_attachment_file(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    input: AttachmentInput,
) -> Result<Option<Attachment>, String> {
    let picked = app.dialog().file()
        .add_filter("証憑ファイル", &["pdf", "png", "jpg", "jpeg", "webp", "csv", "txt"])
        .blocking_pick_file();
    let Some(file) = picked else {
        return Ok(None);
    };
    let path = file.into_path().map_err(|error| error.to_string())?;
    let mut conn = state.conn.lock().map_err(|_| "database lock poisoned".to_string())?;
    ingest_attachment_file(&mut conn, &state.ctx.data_dir, &path, input, "local_user")
        .map(Some)
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn open_attachment_file(state: State<'_, AppState>, id: i64) -> Result<(), String> {
    let path = {
        let conn = state.conn.lock().map_err(|_| "database lock poisoned".to_string())?;
        verified_attachment_path(&conn, &state.ctx.data_dir, id).map_err(|error| error.to_string())?
    };
    tauri::async_runtime::spawn_blocking(move || open_attachment_viewer(&path))
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(windows)]
fn open_attachment_viewer(path: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    #[link(name = "shell32")]
    extern "system" {
        #[link_name = "ShellExecuteW"]
        fn shell_execute_w(window: *mut c_void, operation: *const u16, file: *const u16,
            parameters: *const u16, directory: *const u16, show_mode: i32) -> *mut c_void;
    }
    #[link(name = "ole32")]
    extern "system" {
        #[link_name = "CoInitializeEx"]
        fn co_initialize_ex(reserved: *mut c_void, flags: u32) -> i32;
        #[link_name = "CoUninitialize"]
        fn co_uninitialize();
    }
    let verb = [u16::from(b'o'), u16::from(b'p'), u16::from(b'e'), u16::from(b'n'), 0];
    let path_chars: Vec<u16> = path.as_os_str().encode_wide().collect();
    let drive_path = path_chars.strip_prefix(&[92, 92, 63, 92]).filter(|s| {
        s.len() < 260 && s.get(1) == Some(&u16::from(b':'))
    }).unwrap_or(&path_chars);
    let name: Vec<u16> = drive_path.iter().copied().chain(std::iter::once(0)).collect();
    // SAFETY: STA の COM をこのワーカースレッドで初期化する。
    if unsafe { co_initialize_ex(ptr::null_mut(), 2 | 4) } < 0 {
        return Err("標準ビューアの起動環境を初期化できませんでした。".into());
    }
    // SAFETY: verb と name は終端 NUL 付きの検証済みローカルパス。COM は上で初期化済み。
    let result = unsafe {
        let result = shell_execute_w(ptr::null_mut(), verb.as_ptr(), name.as_ptr(), ptr::null(), ptr::null(), 1);
        co_uninitialize();
        result
    };
    if result as isize <= 32 {
        return Err("証憑を開けませんでした。対応するビューアを確認してください。".into());
    }
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn open_attachment_viewer(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let opener = ("open", Some("--"));
    #[cfg(target_os = "linux")]
    let opener = ("xdg-open", None::<&str>);
    let mut child = std::process::Command::new(opener.0)
        .args(opener.1)
        .arg(path)
        .spawn()
        .map_err(|error| error.to_string())?;
    std::thread::spawn(move || { let _ = child.wait(); });
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn open_attachment_viewer(_path: &Path) -> Result<(), String> {
    Err("この環境では標準ビューアを起動できません。".into())
}

#[tauri::command]
fn pick_backup_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let picked = app
        .dialog()
        .file()
        .add_filter("free-worker Backup", &["fwbak"])
        .blocking_pick_file();
    let Some(file_path) = picked else {
        return Ok(None);
    };
    let path = file_path
        .into_path()
        .map_err(|e| format!("invalid path: {e}"))?;
    Ok(Some(path.to_string_lossy().to_string()))
}

#[tauri::command]
fn notify_overdue_agenda(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<usize, String> {
    let conn = state
        .conn
        .lock()
        .map_err(|_| "database lock poisoned".to_string())?;
    let agenda = today_agenda(&conn, None, TodayAgendaOptions::default())
        .map_err(|e| e.to_string())?;
    send_agenda_notice(&app, &agenda);
    Ok(agenda.alerts.len())
}

fn agenda_notice_counts(agenda: &free_worker_core::services::agenda::TodayAgenda) -> (usize, usize) {
    let overdue_count = agenda
        .alerts
        .iter()
        .filter(|a| a.severity == "overdue")
        .count();
    let due_soon_count = agenda
        .alerts
        .iter()
        .filter(|a| a.severity == "due_soon")
        .count();

    (overdue_count, due_soon_count)
}

fn send_agenda_notice(app: &tauri::AppHandle, agenda: &free_worker_core::services::agenda::TodayAgenda) {
    let (overdue_count, due_soon_count) = agenda_notice_counts(agenda);
    if overdue_count > 0 || due_soon_count > 0 {
        let body = format!(
            "期限超過: {overdue_count}件 / 期限間近: {due_soon_count}件 があります。"
        );
        let _ = app
            .notification()
            .builder()
            .title("free-worker — 期限アラート")
            .body(body)
            .show();
    }
}

fn notify_startup(app: &tauri::AppHandle, conn: &mut Connection) -> free_worker_core::error::CoreResult<()> {
    if !get_startup_notification_settings(conn)?.enabled {
        return Ok(());
    }
    let agenda = today_agenda(conn, None, TodayAgendaOptions::default())?;
    let (overdue, due_soon) = agenda_notice_counts(&agenda);
    if claim_startup_notification(conn, &agenda.today, overdue > 0 || due_soon > 0)? {
        send_agenda_notice(app, &agenda);
    }
    Ok(())
}

fn resolve_data_dir(app: &tauri::App) -> PathBuf {
    if let Ok(env_dir) = std::env::var("FREE_WORKER_DATA_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("./data"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event {
                if let Some(state) = window.try_state::<AppState>() {
                    let token = state.drops.issue(paths, now_ms());
                    let _ = window.emit("attachment-inbox-drop",
                        serde_json::json!({"dropToken":token, "count":paths.len()}));
                }
            }
        })
        .setup(|app| {
            let data_dir = resolve_data_dir(app);
            fs::create_dir_all(&data_dir)?;
            let instance = match acquire_data_dir_lock(&data_dir) {
                Ok(lock) => lock,
                Err(error) => {
                    let message = match error {
                        free_worker_core::error::CoreError::Conflict { message, .. } => message,
                        other => other.to_string(),
                    };
                    // setup runs on the UI thread. Let the native dialog finish before exiting.
                    let handle = app.handle().clone();
                    for window in app.webview_windows().values() {
                        let _ = window.hide();
                    }
                    app.dialog()
                        .message(message)
                        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
                        .show(move |_| handle.exit(1));
                    return Ok(());
                }
            };
            let db_file = data_dir.join("free-worker.sqlite");
            let mut conn = bootstrap(&db_file, true)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;

            // 初回起動時、obligations が空なら標準チェックリストを自動投入する
            let ob_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM obligations", [], |r| r.get(0))
                .unwrap_or(0);
            if ob_count == 0 {
                let _ = seed_checklist(&mut conn, None);
            }

            let _ = commit_due(&mut conn, "local_user", now_ms());
            if let Err(error) = notify_startup(app.handle(), &mut conn) {
                eprintln!("起動時通知を確認できませんでした: {error}");
            }

            let ctx = RouterContext { data_dir, db_file };
            let conn = Arc::new(Mutex::new(conn));
            let weak = Arc::downgrade(&conn);
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(1));
                let Some(db) = weak.upgrade() else { break };
                if let Ok(mut guard) = db.try_lock() {
                    let _ = commit_due(&mut guard, "local_user", now_ms());
                };
            });
            app.manage(AppState {
                conn,
                _instance: instance,
                restore_tickets: RestoreTicketStore::default(),
                drops: DropTokenStore::new(),
                ctx,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            api_request,
            restore_backup,
            get_data_dir,
            save_text_file,
            export_text_file,
            generate_accountant_pack,
            export_pdf_print,
            pick_backup_file,
            pick_restore_file,
            import_rule_pack_file,
            import_attachment_file,
            attachment_inbox_pick,
            attachment_inbox_drop,
            open_attachment_file,
            notify_overdue_agenda,
        ])
        .run(tauri::generate_context!())
        .expect("error while running free-worker desktop application");
}

#[cfg(test)]
mod text_export_tests {
    use super::{encode_text, TextExportEncoding};

    #[test]
    fn print_views_text_export_encoding_bytes() {
        let text = "領収書\r\n";
        assert_eq!(encode_text(text, TextExportEncoding::Utf8), text.as_bytes());
        assert_eq!(
            encode_text(text, TextExportEncoding::Utf8Bom),
            [b"\xEF\xBB\xBF".as_slice(), text.as_bytes()].concat()
        );
    }
}
