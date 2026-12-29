//! Feature #7: one-call file upload (`press_control(files)`) and tracked
//! persistent browser downloads (`downloads`).
#![forbid(unsafe_code)]

#[path = "../spec26/mod.rs"]
mod spec26;

use std::fs::{self, FileTimes};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use domain::limits::{Action as LimitAction, Refusal as LimitRefusal};
use ports::{
    Action, AppCommand, BoxFuture, ControlTarget, DownloadInfo, DownloadState, Launched, Png,
    PressedControl, Screen, ScreenError,
};
use serde_json::{Map, Value, json};
use spec26::{Agent, TIMEOUT, wait_until};
use tools::{Admit, Call, CallError, Content, Registry};

fn object(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("JSON object")
}

fn joined_text(out: &tools::ToolOutput) -> String {
    out.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.as_str()),
            Content::Image(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

type UploadCall = (ControlTarget, Vec<String>);
type LoggedCall = (String, Option<Map<String, Value>>);

#[derive(Default)]
struct FakeScreen {
    uploads: Mutex<Vec<UploadCall>>,
    downloads_reply: Mutex<Vec<DownloadInfo>>,
    downloads_waits: Mutex<Vec<Duration>>,
}

impl Screen for FakeScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(Vec::new())) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Ok(Launched::Window { pid: 1 }) })
    }

    fn upload_files(
        &self,
        target: ControlTarget,
        files: Vec<String>,
    ) -> BoxFuture<'_, Result<PressedControl, ScreenError>> {
        let count = files.len();
        self.uploads.lock().unwrap().push((target, files));
        Box::pin(async move {
            Ok(PressedControl {
                summary: format!("Uploaded {count} file(s)."),
                canonical_name: None,
            })
        })
    }

    fn downloads(&self, wait: Duration) -> BoxFuture<'_, Result<Vec<DownloadInfo>, ScreenError>> {
        self.downloads_waits.lock().unwrap().push(wait);
        let list = self.downloads_reply.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
}

struct FakeSession {
    screen: Arc<FakeScreen>,
    read_only: bool,
    logged: Mutex<Vec<LoggedCall>>,
}

impl FakeSession {
    fn new(screen: Arc<FakeScreen>, read_only: bool) -> Self {
        Self {
            screen,
            read_only,
            logged: Mutex::new(Vec::new()),
        }
    }
}

impl Admit for FakeSession {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        let screen = self.screen.clone() as Arc<dyn Screen>;
        Box::pin(async move { Ok(screen) })
    }

    fn allows(&self, action: LimitAction<'_>) -> Result<(), LimitRefusal> {
        if self.read_only && !matches!(action, LimitAction::Look) {
            return Err(LimitRefusal::ReadOnly);
        }
        Ok(())
    }

    fn log(&self, call: &Call<'_>) {
        self.logged
            .lock()
            .unwrap()
            .push((call.tool.to_owned(), call.arguments.clone()));
    }
}

#[test]
fn downloads_tool_is_listed_read_only_and_before_batch() {
    let reg = Registry::builtin();
    let specs = reg.list();
    let names: Vec<&str> = specs.iter().map(|s| s.name).collect();
    let dl_pos = names
        .iter()
        .position(|&n| n == "downloads")
        .expect("downloads tool registered");
    let batch_pos = names
        .iter()
        .position(|&n| n == "batch")
        .expect("batch tool registered");
    assert!(dl_pos < batch_pos, "downloads must come before batch");
    assert_eq!(names.last().copied(), Some("batch"), "batch must stay last");
    assert!(reg.only_reads("downloads"), "downloads must be read-only");

    let press = specs
        .iter()
        .find(|s| s.name == "press_control")
        .expect("press_control");
    assert_eq!(press.input_schema["properties"]["files"]["type"], "array");

    let dl = &specs[dl_pos];
    let wait_prop = &dl.input_schema["properties"]["wait_ms"];
    assert_eq!(wait_prop["type"], "integer");
    assert_eq!(wait_prop["minimum"], 0);
    assert_eq!(wait_prop["maximum"], 30000);
    assert_eq!(wait_prop["default"], 0);
}

#[tokio::test]
async fn press_control_files_validation_limits_and_log_redaction() {
    let reg = Registry::builtin();
    let tmp = tempfile::tempdir().unwrap();
    let secret_dir = tmp.path().join("private-client-vault");
    fs::create_dir_all(&secret_dir).unwrap();
    let file_path = secret_dir.join("invoice.csv");
    fs::write(&file_path, b"a,b\n1,2\n").unwrap();
    let missing = secret_dir.join("does-not-exist.csv");

    let screen = Arc::new(FakeScreen::default());
    let session = FakeSession::new(screen.clone(), false);

    // Schema / argument rejections -> CallError::InvalidArguments.
    for bad_args in [
        json!({"name": "Upload", "files": []}),
        json!({"name": "Upload", "files": "not-an-array"}),
        json!({"name": "Upload", "files": [123]}),
        json!({"name": "Upload", "files": [""]}),
        json!({"name": "Upload", "files": ["relative/invoice.csv"]}),
        json!({"name": "Upload", "text": "hello", "files": [file_path.display().to_string()]}),
        json!({"name": "Upload", "enter": true, "files": [file_path.display().to_string()]}),
    ] {
        let err = reg
            .call(&session, "press_control", object(bad_args.clone()))
            .await
            .expect_err(&format!("expected InvalidArguments for {bad_args}"));
        assert!(
            matches!(err, CallError::InvalidArguments(_)),
            "unexpected error for {bad_args}: {err}"
        );
    }

    // Missing file and directory -> clean tool errors; never forwarded to screen.
    let miss_out = reg
        .call(
            &session,
            "press_control",
            object(json!({"name": "Upload", "files": [missing.display().to_string()]})),
        )
        .await
        .unwrap();
    assert!(miss_out.is_error, "missing path must fail: {miss_out:?}");

    let dir_out = reg
        .call(
            &session,
            "press_control",
            object(json!({"name": "Upload", "files": [secret_dir.display().to_string()]})),
        )
        .await
        .unwrap();
    assert!(dir_out.is_error, "directory path must fail: {dir_out:?}");
    assert!(
        screen.uploads.lock().unwrap().is_empty(),
        "invalid paths must not reach Screen::upload_files"
    );

    // Valid file -> forwarded with canonical path; action log keeps count + basenames only.
    let ok_out = reg
        .call(
            &session,
            "press_control",
            object(json!({"name": "Upload", "files": [file_path.display().to_string()]})),
        )
        .await
        .unwrap();
    assert!(!ok_out.is_error, "valid file upload failed: {ok_out:?}");
    let uploads = screen.uploads.lock().unwrap().clone();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, ControlTarget::Name("Upload".to_owned()));
    assert_eq!(
        uploads[0].1,
        vec![fs::canonicalize(&file_path).unwrap().display().to_string()]
    );

    {
        let logged = session.logged.lock().unwrap();
        let (_, last_args) = logged.last().expect("logged upload call");
        let logged_json = serde_json::to_string(last_args).unwrap();
        assert!(
            !logged_json.contains("private-client-vault"),
            "action log must not leak full directory path: {logged_json}"
        );
        let logged_files = last_args.as_ref().unwrap().get("files").unwrap();
        assert_eq!(logged_files["count"], 1);
        assert_eq!(logged_files["names"], json!(["invoice.csv"]));
    }

    // Read-only limit refuses `press_control(files)` as Effect::Input.
    let ro_screen = Arc::new(FakeScreen::default());
    let ro_session = FakeSession::new(ro_screen.clone(), true);
    let ro_out = reg
        .call(
            &ro_session,
            "press_control",
            object(json!({"name": "Upload", "files": [file_path.display().to_string()]})),
        )
        .await
        .unwrap();
    assert!(ro_out.is_error, "read-only must refuse file upload");
    assert!(
        joined_text(&ro_out).to_lowercase().contains("read-only"),
        "{ro_out:?}"
    );
    assert!(ro_screen.uploads.lock().unwrap().is_empty());
}

#[tokio::test]
async fn downloads_tool_validates_wait_ms_and_formats_entries() {
    let reg = Registry::builtin();
    let screen = Arc::new(FakeScreen::default());
    let session = FakeSession::new(screen.clone(), true);

    // Empty downloads works even in read-only mode.
    let empty = reg.call(&session, "downloads", Map::new()).await.unwrap();
    assert!(!empty.is_error, "{empty:?}");
    assert_eq!(joined_text(&empty), "No browser downloads in this session.");

    for bad in [
        json!({"wait_ms": -1}),
        json!({"wait_ms": 30001}),
        json!({"wait_ms": "500"}),
        json!({"wait_ms": 1.5}),
    ] {
        let err = reg
            .call(&session, "downloads", object(bad.clone()))
            .await
            .expect_err(&format!("expected InvalidArguments for {bad}"));
        assert!(matches!(err, CallError::InvalidArguments(_)), "{err}");
    }

    *screen.downloads_reply.lock().unwrap() = vec![
        DownloadInfo {
            filename: "report.csv".to_owned(),
            state: DownloadState::Completed,
            received_bytes: 42,
            total_bytes: Some(42),
            path: Some("/tmp/downloads/report.csv".to_owned()),
            url: Some("http://127.0.0.1:8080/report.csv".to_owned()),
        },
        DownloadInfo {
            filename: "archive.tar.gz".to_owned(),
            state: DownloadState::InProgress,
            received_bytes: 1024,
            total_bytes: Some(4096),
            path: None,
            url: None,
        },
        DownloadInfo {
            filename: "aborted.bin".to_owned(),
            state: DownloadState::Canceled,
            received_bytes: 12,
            total_bytes: None,
            path: None,
            url: None,
        },
    ];

    let listed = reg
        .call(&session, "downloads", object(json!({"wait_ms": 250})))
        .await
        .unwrap();
    assert!(!listed.is_error, "{listed:?}");
    let text = joined_text(&listed);
    assert!(text.contains("report.csv"), "{text}");
    assert!(text.contains("completed"), "{text}");
    assert!(text.contains("42 bytes"), "{text}");
    assert!(text.contains("/tmp/downloads/report.csv"), "{text}");
    assert!(text.contains("in_progress"), "{text}");
    assert!(text.contains("1024/4096 bytes"), "{text}");
    assert!(text.contains("canceled"), "{text}");
    assert_eq!(
        *screen.downloads_waits.lock().unwrap().last().unwrap(),
        Duration::from_millis(250)
    );
}

// ---------------------------------------------------------------------------
// Tiny HTTP server supporting both POST uploads and attachment downloads
// ---------------------------------------------------------------------------

struct UploadDownloadServer {
    port: u16,
    uploaded: Arc<Mutex<Option<Vec<u8>>>>,
}

const DOWNLOAD_BODY: &[u8] = b"quarter,revenue\nQ1,12345\nQ2,67890\n";

impl UploadDownloadServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let uploaded = Arc::new(Mutex::new(None));
        let shared = uploaded.clone();
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let uploaded = shared.clone();
                thread::spawn(move || handle_http(conn, &uploaded));
            }
        });
        Self { port, uploaded }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn uploaded_bytes(&self) -> Option<Vec<u8>> {
        self.uploaded.lock().unwrap().clone()
    }
}

fn handle_http(mut conn: TcpStream, uploaded: &Mutex<Option<Vec<u8>>>) {
    let Ok(read_half) = conn.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or(raw_path);

    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = val.trim().parse().unwrap_or(0);
        }
    }

    if method == "POST" && path == "/upload" {
        let mut body = vec![0u8; content_length];
        if reader.read_exact(&mut body).is_ok() {
            *uploaded.lock().unwrap() = Some(body);
        }
        let resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let _ = conn.write_all(resp);
        let _ = conn.flush();
        return;
    }

    if path == "/report.csv" {
        thread::sleep(Duration::from_millis(150));
        let head = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/csv; charset=utf-8\r\n\
             Content-Disposition: attachment; filename=\"quarterly-report.csv\"\r\n\
             Content-Length: {}\r\n\
             Cache-Control: no-store\r\n\
             Connection: close\r\n\r\n",
            DOWNLOAD_BODY.len()
        );
        let _ = conn.write_all(head.as_bytes());
        let _ = conn.write_all(DOWNLOAD_BODY);
        let _ = conn.flush();
        return;
    }

    let html = r#"<!doctype html>
<html><head><title>Files & Downloads Test</title></head>
<body style="font-family:sans-serif;padding:24px;background:#fff;color:#111">
  <h1>Files and Downloads</h1>
  <p id="status">Waiting</p>
  <label for="note">Note Field</label>
  <input id="note" aria-label="Note Field" type="text" />
  <label for="doc">Upload Document</label>
  <input id="doc" aria-label="Upload Document" type="file" />
  <a id="dl" href="/report.csv?token=supersecretquerytoken">Download Report</a>
  <script>
    const doc = document.getElementById('doc');
    const status = document.getElementById('status');
    doc.addEventListener('change', async () => {
      const f = doc.files && doc.files[0];
      if (!f) return;
      const buf = await f.arrayBuffer();
      const res = await fetch('/upload', { method: 'POST', body: buf });
      if (res.ok) {
        status.textContent = 'Uploaded: ' + f.name + ' (' + buf.byteLength + ' bytes)';
      }
    });
  </script>
</body></html>"#;
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        html.len()
    );
    let _ = conn.write_all(head.as_bytes());
    let _ = conn.write_all(html.as_bytes());
    let _ = conn.flush();
}

fn collect_tree(p: &Path, out: &mut Vec<PathBuf>) {
    out.push(p.to_path_buf());
    if let Ok(entries) = fs::read_dir(p) {
        for e in entries.flatten() {
            collect_tree(&e.path(), out);
        }
    }
}

fn backdate_tree(path: &Path, age: Duration) {
    let when = SystemTime::now() - age;
    let mut dirs_and_files = Vec::new();
    collect_tree(path, &mut dirs_and_files);
    for p in dirs_and_files.iter().rev() {
        let is_file = fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
        let file = fs::File::options()
            .write(is_file)
            .read(true)
            .open(p)
            .unwrap();
        file.set_times(FileTimes::new().set_accessed(when).set_modified(when))
            .unwrap();
    }
}

#[test]
fn browser_file_upload_sends_exact_bytes_and_refuses_non_file_input() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    let server = UploadDownloadServer::start();
    let payload = b"hypr-computer-upload-payload-2026\nutf8-check: \xc3\xa9\xf0\x9f\x9a\x80\n";
    let sample = a.env.path("sample-upload.txt");
    fs::write(&sample, payload).unwrap();

    a.shim.open(&server.url("/"));

    // Refuses setting files on a regular text input.
    let bad = a.shim.call(
        "press_control",
        json!({"name": "Note Field", "files": [sample.display().to_string()]}),
    );
    assert!(
        bad.is_error(),
        "press_control(files) must refuse non-file inputs: {}",
        bad.raw
    );
    assert!(
        bad.text().to_lowercase().contains("file"),
        "error should explain target is not a file input: {}",
        bad.text()
    );

    // One-call upload to `<input type="file">` delivers exact bytes to the server.
    let uploaded = a.shim.call(
        "press_control",
        json!({"name": "Upload Document", "files": [sample.display().to_string()]}),
    );
    assert!(
        !uploaded.is_error(),
        "press_control(files) failed on <input type=file>: {}",
        uploaded.raw
    );

    assert!(
        wait_until(TIMEOUT, || server.uploaded_bytes().is_some()),
        "server never received uploaded file bytes"
    );
    assert_eq!(
        server.uploaded_bytes().unwrap(),
        payload,
        "server received mismatched file bytes"
    );
}

#[test]
fn browser_download_is_tracked_readable_and_survives_session_teardown() {
    let mut a = Agent::start();
    if !a.has_browser() {
        return;
    }
    let server = UploadDownloadServer::start();

    let before = a.shim.ok("downloads", json!({}));
    assert!(
        before.text().contains("No browser downloads"),
        "expected empty downloads message before any download: {}",
        before.text()
    );

    a.shim.open(&server.url("/"));
    a.shim
        .ok("press_control", json!({"name": "Download Report"}));

    let dl = a.shim.ok("downloads", json!({"wait_ms": 5000}));
    let text = dl.text();
    assert!(
        text.contains("quarterly-report.csv"),
        "missing filename in downloads reply: {text}"
    );
    assert!(
        text.contains("completed"),
        "expected completed download state: {text}"
    );
    assert!(
        !text.contains("supersecretquerytoken"),
        "downloads URL must strip query string secrets: {text}"
    );

    let path_str = text
        .lines()
        .find_map(|line| line.split_once("path: ").map(|(_, p)| p.trim().to_owned()))
        .unwrap_or_else(|| panic!("no `path: ` line in downloads reply: {text}"));
    let saved_path = PathBuf::from(&path_str);
    assert!(
        saved_path.is_file(),
        "downloaded file does not exist on disk at {}",
        saved_path.display()
    );
    assert_eq!(
        fs::read(&saved_path).unwrap(),
        DOWNLOAD_BODY,
        "downloaded file contents mismatch"
    );

    // Must live under persistent state downloads dir with 0700 permissions.
    let state_downloads = a.env.home().join(".local/state/hypr-computer/downloads");
    assert!(
        saved_path.starts_with(&state_downloads),
        "download path {} must live under {}",
        saved_path.display(),
        state_downloads.display()
    );
    let session_dl_dir = saved_path.parent().unwrap().to_path_buf();
    let mode = fs::metadata(&session_dl_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o700,
        "session download dir must be 0700, got {mode:o}"
    );

    // End the agent session and verify the downloaded file survives teardown.
    let screen_dir = a.env.runtime_dir().join("hypr-computer/screen-1");
    a.shim.close_stdin();
    assert!(
        wait_until(TIMEOUT, || {
            a.daemon.log().contains("session 1 ended") && !screen_dir.exists()
        }),
        "session 1 did not finish tearing down:\n{}",
        a.daemon.log()
    );
    assert!(
        saved_path.is_file(),
        "downloaded file must survive session teardown: {}",
        saved_path.display()
    );
    assert_eq!(fs::read(&saved_path).unwrap(), DOWNLOAD_BODY);

    // Backdate past default 3-day retention and connect another agent to trigger sweep.
    backdate_tree(&session_dl_dir, Duration::from_secs(4 * 24 * 60 * 60));
    let _next = a.another();
    assert!(
        wait_until(TIMEOUT, || !session_dl_dir.exists()),
        "expired download dir {} should be swept alongside log retention",
        session_dl_dir.display()
    );
}
