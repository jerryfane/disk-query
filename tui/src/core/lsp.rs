//! Minimal LSP client: stdio JSON-RPC with `Content-Length` framing, one process per
//! configured server, document sync, diagnostics, hover, definition, completion.
//! Best-effort: a missing server binary is a status, never an error dialog.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::types::{
    AppEvent, BgMessage, CompletionItem, CursorPos, Diagnostic, LanguageServerContribution, LspEvent,
    LspServerStatus, SearchMatch, Severity,
};

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);
const LOG_LINES: usize = 200;

// ═══════════════════════════════════════════════════════════════════════════
// Framing
// ═══════════════════════════════════════════════════════════════════════════

/// `Content-Length: N\r\n\r\n<json>`; the length is bytes, not characters.
pub fn encode_message(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Incremental decoder: feed it whatever `read` returned, get whole messages back.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffered: Vec<u8>,
    /// Body bytes owed; None while reading headers.
    expected: Option<usize>,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every complete message in the stream so far. A malformed body is dropped, not fatal.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Value> {
        self.buffered.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            let expected = match self.expected {
                Some(n) => n,
                None => {
                    let Some(end) = find(&self.buffered, b"\r\n\r\n") else {
                        return out;
                    };
                    let headers = String::from_utf8_lossy(&self.buffered[..end]).into_owned();
                    self.buffered.drain(..end + 4);
                    match content_length(&headers) {
                        Some(n) => {
                            self.expected = Some(n);
                            n
                        }
                        None => continue,
                    }
                }
            };
            if self.buffered.len() < expected {
                return out;
            }
            let body: Vec<u8> = self.buffered.drain(..expected).collect();
            self.expected = None;
            if let Ok(message) = serde_json::from_slice::<Value>(&body) {
                out.push(message);
            }
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn content_length(headers: &str) -> Option<usize> {
    headers.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse().ok())?
    })
}

// ═══════════════════════════════════════════════════════════════════════════
// URIs
// ═══════════════════════════════════════════════════════════════════════════

/// Bytes a `file:` URI path keeps raw: unreserved plus the sub-delims Node's
/// `pathToFileURL` leaves alone (WHATWG path percent-encode set, plus `%` and `\`).
fn keep_raw(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~/!$&'()*+,;=:@[]|^".contains(&b)
}

/// `file:///…` URI for a path (percent-encoded).
pub fn path_to_uri(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    let mut raw = absolute.to_string_lossy().into_owned();
    if cfg!(windows) {
        raw = raw.replace('\\', "/");
    }
    if !raw.starts_with('/') {
        raw.insert(0, '/');
    }
    let mut out = String::from("file://");
    for b in raw.bytes() {
        if keep_raw(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.get(..7).filter(|s| s.eq_ignore_ascii_case("file://")).map(|_| &uri[7..])?;
    // `file://localhost/x` is `/x`; any other host is not a local path.
    let rest = match rest.find('/') {
        Some(0) => rest,
        Some(i) if rest[..i].eq_ignore_ascii_case("localhost") => &rest[i..],
        _ => return None,
    };
    // A raw `?`/`#` starts a query/fragment: a path's own are percent-encoded.
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|s| std::str::from_utf8(s).ok())?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let mut path = String::from_utf8(decoded).ok()?;
    if cfg!(windows) {
        // `/C:/x` → `C:/x`.
        let b = path.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            path.remove(0);
        }
    }
    Some(PathBuf::from(path))
}

// ═══════════════════════════════════════════════════════════════════════════
// Positions
// ═══════════════════════════════════════════════════════════════════════════

/// What `character` counts, as negotiated in `initialize` (UTF-16 unless the server picks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Utf8,
    Utf16,
    Utf32,
}

impl Encoding {
    fn units(self, c: char) -> usize {
        match self {
            Encoding::Utf8 => c.len_utf8(),
            Encoding::Utf16 => c.len_utf16(),
            Encoding::Utf32 => 1,
        }
    }

    /// Char column → protocol `character`.
    fn to_lsp(self, line: &str, col: usize) -> usize {
        let mut units = 0;
        let mut chars = line.chars();
        for _ in 0..col {
            match chars.next() {
                Some(c) => units += self.units(c),
                None => return units + (col - line.chars().count()),
            }
        }
        units
    }

    /// Protocol `character` → char column (clamped to the line).
    fn decode_lsp(self, line: &str, character: usize) -> usize {
        let mut units = 0;
        for (col, c) in line.chars().enumerate() {
            if units >= character {
                return col;
            }
            units += self.units(c);
        }
        line.chars().count()
    }
}

fn line_of(text: &str, line: usize) -> &str {
    let raw = text.split('\n').nth(line).unwrap_or("");
    raw.strip_suffix('\r').unwrap_or(raw)
}

// ═══════════════════════════════════════════════════════════════════════════
// Per-server shared state
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Stopped,
    Starting,
    Running,
    NotInstalled,
    Crashed,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            State::Stopped => "stopped",
            State::Starting => "starting",
            State::Running => "running",
            State::NotInstalled => "not installed",
            State::Crashed => "crashed",
        }
    }
}

/// What an outstanding request was for, so its reply becomes the right event.
#[derive(Debug, Clone)]
enum Pending {
    Initialize,
    Shutdown,
    Hover { request: u64 },
    Locations { request: u64, title: String },
    Completion { request: u64 },
    Pull { path: PathBuf },
}

/// An open document's latest text; positions are converted against it.
#[derive(Debug, Clone)]
struct Doc {
    language_id: String,
    text: String,
}

type Docs = Arc<Mutex<HashMap<PathBuf, Doc>>>;

struct Shared {
    state: State,
    log: VecDeque<String>,
    next_id: i64,
    pending: HashMap<i64, Pending>,
    /// Sent once `initialize` is answered.
    queued: Vec<Value>,
    /// uri → version, for every document open in this server.
    versions: HashMap<String, i64>,
    encoding: Encoding,
    pull_provider: bool,
    /// Set by `shutdown`/`restart`: the exit that follows is not a crash, and not news.
    stopping: bool,
}

impl Shared {
    fn new(log: VecDeque<String>) -> Self {
        Shared {
            state: State::Stopped,
            log,
            next_id: 1,
            pending: HashMap::new(),
            queued: Vec::new(),
            versions: HashMap::new(),
            encoding: Encoding::Utf16,
            pull_provider: false,
            stopping: false,
        }
    }

    fn push_log(&mut self, line: String) {
        if self.log.len() >= LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Everything a server's threads need to report and answer.
#[derive(Clone)]
struct Ctx {
    id: String,
    shared: Arc<Mutex<Shared>>,
    out: Sender<Vec<u8>>,
    tx: Sender<AppEvent>,
    docs: Docs,
    settings: Option<Value>,
}

impl Ctx {
    fn emit(&self, event: LspEvent) {
        let _ = self.tx.send(AppEvent::Bg(Box::new(BgMessage::Lsp(event))));
    }

    fn send(&self, message: &Value) {
        let _ = self.out.send(encode_message(message));
    }

    fn log(&self, line: String) {
        lock(&self.shared).push_log(line.clone());
        self.emit(LspEvent::Log { server: self.id.clone(), line });
    }

    fn set_state(&self, state: State) {
        let quiet = {
            let mut shared = lock(&self.shared);
            shared.state = state;
            shared.stopping
        };
        if !quiet {
            self.emit(LspEvent::ServerState { server: self.id.clone(), state: state.label().into() });
        }
    }

    /// Queued while starting, sent when running, dropped otherwise.
    fn notify(&self, method: &str, params: Value) {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let mut shared = lock(&self.shared);
        match shared.state {
            State::Starting => shared.queued.push(message),
            State::Running => self.send(&message),
            _ => {}
        }
    }

    /// False when the server is not (about to be) running.
    fn request(&self, method: &str, params: Value, pending: Pending) -> bool {
        let mut shared = lock(&self.shared);
        if !matches!(shared.state, State::Starting | State::Running) {
            return false;
        }
        let id = shared.next_id;
        shared.next_id += 1;
        shared.pending.insert(id, pending);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if shared.state == State::Running {
            self.send(&message);
        } else {
            shared.queued.push(message);
        }
        true
    }

    /// The server is gone: fail its waiters (empty replies, so no feature waits for ever).
    fn die(&self, reason: &str, state: State) {
        let (pending, stopping) = {
            let mut shared = lock(&self.shared);
            if matches!(shared.state, State::Crashed | State::NotInstalled | State::Stopped) {
                return;
            }
            shared.queued.clear();
            shared.versions.clear();
            (std::mem::take(&mut shared.pending), shared.stopping)
        };
        if !stopping {
            self.log(reason.to_string());
        }
        for (_, waiter) in pending {
            self.reply_empty(waiter);
        }
        self.set_state(if stopping { State::Stopped } else { state });
    }

    fn reply_empty(&self, waiter: Pending) {
        if lock(&self.shared).stopping {
            return;
        }
        match waiter {
            Pending::Hover { request } => self.emit(LspEvent::Hover { request, lines: Vec::new() }),
            Pending::Locations { request, title } => {
                self.emit(LspEvent::Locations { request, title, hits: Vec::new() })
            }
            Pending::Completion { request } => self.emit(LspEvent::Completion { request, items: Vec::new() }),
            Pending::Initialize | Pending::Shutdown | Pending::Pull { .. } => {}
        }
    }

    fn encoding(&self) -> Encoding {
        lock(&self.shared).encoding
    }

    /// Text of `path`: the open document, else the file on disk.
    fn text_of(&self, path: &Path) -> Option<String> {
        if let Some(doc) = lock(&self.docs).get(path) {
            return Some(doc.text.clone());
        }
        std::fs::read_to_string(path).ok()
    }

    // ─── incoming ──────────────────────────────────────────────────────────

    fn handle(&self, message: Value) {
        let method = message.get("method").and_then(Value::as_str).map(str::to_string);
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        match (method, id) {
            (Some(method), Some(id)) => self.answer_server_request(&method, id, message.get("params")),
            (Some(method), None) => self.handle_notification(&method, message.get("params")),
            (None, Some(id)) => {
                // A server may echo the id as a string; the waiter is keyed by the number sent.
                let key = id.as_i64().or_else(|| id.as_str().and_then(|s| s.parse().ok()));
                let Some(key) = key else { return };
                let Some(waiter) = lock(&self.shared).pending.remove(&key) else { return };
                match message.get("error") {
                    Some(error) if !error.is_null() => {
                        let text = error.get("message").and_then(Value::as_str).unwrap_or("error").to_string();
                        self.handle_error(waiter, &text);
                    }
                    _ => self.handle_result(waiter, message.get("result").cloned().unwrap_or(Value::Null)),
                }
            }
            (None, None) => {}
        }
    }

    /// A server → client request left unanswered stalls some servers.
    fn answer_server_request(&self, method: &str, id: Value, params: Option<&Value>) {
        let reply = match method {
            "workspace/configuration" => {
                let count = params.and_then(|p| p.get("items")).and_then(Value::as_array).map_or(0, Vec::len);
                let settings = self.settings.clone().unwrap_or(Value::Null);
                json!({ "jsonrpc": "2.0", "id": id, "result": vec![settings; count] })
            }
            "workspace/diagnostic/refresh" => {
                self.repull_all();
                json!({ "jsonrpc": "2.0", "id": id, "result": null })
            }
            "client/registerCapability" | "client/unregisterCapability" | "window/workDoneProgress/create" => {
                json!({ "jsonrpc": "2.0", "id": id, "result": null })
            }
            "window/showMessageRequest" => json!({ "jsonrpc": "2.0", "id": id, "result": null }),
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {method}") },
            }),
        };
        self.send(&reply);
    }

    fn handle_notification(&self, method: &str, params: Option<&Value>) {
        match method {
            "textDocument/publishDiagnostics" => {
                let Some(params) = params else { return };
                let Some(uri) = params.get("uri").and_then(Value::as_str) else { return };
                // A report for text already edited past would put back stale marks.
                if let Some(version) = params.get("version").and_then(Value::as_i64) {
                    let current = lock(&self.shared).versions.get(uri).copied().unwrap_or(0);
                    if version < current {
                        return;
                    }
                }
                let Some(path) = uri_to_path(uri) else { return };
                let raw = params.get("diagnostics").and_then(Value::as_array).cloned().unwrap_or_default();
                self.publish(path, &raw);
            }
            "window/logMessage" | "window/showMessage" => {
                let level = match params.and_then(|p| p.get("type")).and_then(Value::as_i64).unwrap_or(4) {
                    1 => "error",
                    2 => "warning",
                    3 => "info",
                    5 => "debug",
                    _ => "log",
                };
                let text = params.and_then(|p| p.get("message")).and_then(Value::as_str).unwrap_or("");
                self.log(format!("{level}: {text}"));
            }
            _ => {}
        }
    }

    fn publish(&self, path: PathBuf, raw: &[Value]) {
        let text = self.text_of(&path).unwrap_or_default();
        let encoding = self.encoding();
        let items = raw.iter().filter_map(|d| convert_diagnostic(d, &path, &text, encoding, &self.id)).collect();
        self.emit(LspEvent::Diagnostics { path, server: self.id.clone(), items });
    }

    fn handle_error(&self, waiter: Pending, message: &str) {
        match waiter {
            // An error *response* to initialize would otherwise leave it starting for ever.
            Pending::Initialize => self.die(&format!("initialize failed: {message}"), State::Crashed),
            other => self.reply_empty(other),
        }
    }

    fn handle_result(&self, waiter: Pending, result: Value) {
        match waiter {
            Pending::Initialize => self.initialized(&result),
            Pending::Shutdown => {}
            Pending::Hover { request } => self.emit(LspEvent::Hover { request, lines: hover_lines(&result) }),
            Pending::Locations { request, title } => {
                let hits = self.location_hits(&result);
                self.emit(LspEvent::Locations { request, title, hits });
            }
            Pending::Completion { request } => {
                self.emit(LspEvent::Completion { request, items: completion_items(&result) })
            }
            Pending::Pull { path } => {
                // `unchanged` means the last report still holds — not an empty list.
                if result.get("kind").and_then(Value::as_str) == Some("full") {
                    let raw = result.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
                    self.publish(path, &raw);
                }
            }
        }
    }

    fn initialized(&self, result: &Value) {
        let capabilities = result.get("capabilities").cloned().unwrap_or(Value::Null);
        let encoding = match capabilities.get("positionEncoding").and_then(Value::as_str) {
            Some("utf-32") => Encoding::Utf32,
            Some("utf-8") => Encoding::Utf8,
            _ => Encoding::Utf16,
        };
        let pull = capabilities.get("diagnosticProvider").is_some_and(|p| !p.is_null());
        self.send(&json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
        // After `initialized` (the protocol) and before the queued didOpens (the settings).
        if let Some(settings) = &self.settings {
            self.send(&json!({
                "jsonrpc": "2.0",
                "method": "workspace/didChangeConfiguration",
                "params": { "settings": settings },
            }));
        }
        let opened: Vec<String> = {
            let mut shared = lock(&self.shared);
            if shared.state != State::Starting {
                return;
            }
            shared.encoding = encoding;
            shared.pull_provider = pull;
            shared.state = State::Running;
            for message in std::mem::take(&mut shared.queued) {
                self.send(&message);
            }
            shared.versions.keys().cloned().collect()
        };
        self.log(format!("initialized — diagnostics {}", if pull { "pulled" } else { "published" }));
        self.set_state(State::Running);
        for uri in opened {
            if let Some(path) = uri_to_path(&uri) {
                self.pull(&path);
            }
        }
    }

    /// `textDocument/diagnostic` for a server that only answers pulls (typescript-go).
    fn pull(&self, path: &Path) {
        let wants = {
            let shared = lock(&self.shared);
            shared.state == State::Running && shared.pull_provider
        };
        if wants {
            let params = json!({ "textDocument": { "uri": path_to_uri(path) } });
            self.request("textDocument/diagnostic", params, Pending::Pull { path: path.to_path_buf() });
        }
    }

    fn repull_all(&self) {
        let uris: Vec<String> = lock(&self.shared).versions.keys().cloned().collect();
        for uri in uris {
            if let Some(path) = uri_to_path(&uri) {
                self.pull(&path);
            }
        }
    }

    fn location_hits(&self, result: &Value) -> Vec<SearchMatch> {
        let encoding = self.encoding();
        let mut texts: HashMap<PathBuf, String> = HashMap::new();
        let list = match result {
            Value::Array(items) => items.clone(),
            Value::Null => Vec::new(),
            other => vec![other.clone()],
        };
        let mut hits = Vec::new();
        for entry in &list {
            // The selection range is the name; the target range starts at the doc comment.
            let range = entry
                .get("targetSelectionRange")
                .or_else(|| entry.get("targetRange"))
                .or_else(|| entry.get("range"));
            let uri = entry.get("targetUri").or_else(|| entry.get("uri")).and_then(Value::as_str);
            let (Some(range), Some(path)) = (range, uri.and_then(uri_to_path)) else { continue };
            let text = texts.entry(path.clone()).or_insert_with(|| self.text_of(&path).unwrap_or_default());
            let (line, character) = position(range.get("start"));
            let (end_line, end_character) = position(range.get("end"));
            let preview = line_of(text, line).to_string();
            let col = encoding.decode_lsp(&preview, character);
            let end_col =
                if end_line == line { encoding.decode_lsp(&preview, end_character).max(col) } else { preview.chars().count() };
            hits.push(SearchMatch { path: Some(path), line, col, end_col, preview });
        }
        hits
    }
}

fn position(raw: Option<&Value>) -> (usize, usize) {
    let field = |key: &str| raw.and_then(|p| p.get(key)).and_then(Value::as_u64).unwrap_or(0) as usize;
    (field("line"), field("character"))
}

fn convert_diagnostic(raw: &Value, path: &Path, text: &str, encoding: Encoding, server: &str) -> Option<Diagnostic> {
    let range = raw.get("range")?;
    let (line, character) = position(range.get("start"));
    let (end_line, end_character) = position(range.get("end"));
    let severity = match raw.get("severity").and_then(Value::as_i64).unwrap_or(1) {
        2 => Severity::Warning,
        3 => Severity::Info,
        4 => Severity::Hint,
        _ => Severity::Error,
    };
    let code = match raw.get("code") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    Some(Diagnostic {
        path: path.to_path_buf(),
        line,
        col: encoding.decode_lsp(line_of(text, line), character),
        end_line,
        end_col: encoding.decode_lsp(line_of(text, end_line), end_character),
        severity,
        message: raw.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
        source: Some(raw.get("source").and_then(Value::as_str).unwrap_or(server).to_string()),
        code,
    })
}

// ═══════════════════════════════════════════════════════════════════════════
// Reply shaping
// ═══════════════════════════════════════════════════════════════════════════

/// Markdown down to plain text: fences, headings, bullets, emphasis, code spans, links.
pub fn plain_markup(raw: &str) -> String {
    use std::sync::OnceLock;
    static RULES: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        [
            (r"(?m)^[ \t]*```[^\n]*$", ""),
            (r"(?m)^[ \t]{0,3}#{1,6}[ \t]*", ""),
            (r"(?m)^[ \t]*[-*+][ \t]+", "• "),
            (r"`([^`]+)`", "$1"),
            (r"\*\*([^*]+)\*\*", "$1"),
            // JS has `(?<![*\w])`; the preceding character is captured and put back instead.
            (r"(^|[^*\w])\*([^*\n]+)\*", "$1$2"),
            (r"\[([^\]]+)\]\([^)]*\)", "$1"),
            (r"\n{3,}", "\n\n"),
        ]
        .into_iter()
        .filter_map(|(re, with)| regex::Regex::new(re).ok().map(|re| (re, with)))
        .collect()
    });
    let mut text = raw.replace("\r\n", "\n");
    for (re, with) in rules {
        text = re.replace_all(&text, *with).into_owned();
    }
    text.trim().to_string()
}

fn markup_text(part: &Value) -> String {
    match part {
        Value::String(s) => plain_markup(s),
        Value::Object(obj) => obj.get("value").and_then(Value::as_str).map(plain_markup).unwrap_or_default(),
        _ => String::new(),
    }
}

/// MarkupContent, a MarkedString, or a list of them → display lines.
fn hover_lines(result: &Value) -> Vec<String> {
    let parts = match result.get("contents") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Null) | None => return Vec::new(),
        Some(one) => vec![one.clone()],
    };
    let text = parts.iter().map(markup_text).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
    if text.is_empty() { Vec::new() } else { text.split('\n').map(str::to_string).collect() }
}

fn kind_name(kind: Option<i64>) -> Option<String> {
    let name = match kind? {
        1 => "text",
        2 => "method",
        3 => "function",
        4 => "constructor",
        5 => "field",
        6 => "variable",
        7 => "class",
        8 => "interface",
        9 => "module",
        10 => "property",
        11 => "unit",
        12 => "value",
        13 => "enum",
        14 => "keyword",
        15 => "snippet",
        16 => "color",
        17 => "file",
        18 => "reference",
        19 => "folder",
        20 => "enum member",
        21 => "constant",
        22 => "struct",
        23 => "event",
        24 => "operator",
        25 => "type parameter",
        _ => return None,
    };
    Some(name.to_string())
}

/// Snippet syntax (`${1:x}`, `$0`) down to its plain text; servers send it regardless.
pub fn strip_snippet(text: &str) -> String {
    use std::sync::OnceLock;
    static SNIPPET: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let Some(re) = SNIPPET
        .get_or_init(|| regex::Regex::new(r"\$(?:(\d+)|\{(\d+)(?::((?:[^{}]|\{[^}]*\})*))?(?:\|([^,|]*)[^}]*)?\})").ok())
    else {
        return text.to_string();
    };
    re.replace_all(text, |caps: &regex::Captures| {
        caps.get(3).or_else(|| caps.get(4)).map_or(String::new(), |m| m.as_str().to_string())
    })
    .into_owned()
}

fn completion_items(result: &Value) -> Vec<CompletionItem> {
    let items = match result {
        Value::Array(items) => items.as_slice(),
        Value::Object(list) => list.get("items").and_then(Value::as_array).map_or(&[][..], Vec::as_slice),
        _ => &[],
    };
    items
        .iter()
        .filter_map(|item| {
            let label = item.get("label").and_then(Value::as_str)?.to_string();
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .or_else(|| item.get("labelDetails").and_then(|d| d.get("detail")).and_then(Value::as_str))
                .filter(|d| !d.is_empty())
                .map(str::to_string);
            let raw_insert = item
                .get("textEdit")
                .and_then(|e| e.get("newText"))
                .and_then(Value::as_str)
                .or_else(|| item.get("insertText").and_then(Value::as_str))
                .unwrap_or(&label);
            let insert_text = strip_snippet(raw_insert);
            Some(CompletionItem { label, detail, insert_text, kind: kind_name(item.get("kind").and_then(Value::as_i64)) })
        })
        .collect()
}

fn location_title(kind: &str) -> String {
    match kind {
        "definition" => "Definitions",
        "references" => "References",
        "implementation" => "Implementations",
        "typeDefinition" => "Type definitions",
        other => other,
    }
    .to_string()
}

// ═══════════════════════════════════════════════════════════════════════════
// Spawning
// ═══════════════════════════════════════════════════════════════════════════

/// Where druk installs language servers: `$XDG_DATA_HOME/druk/lsp` (`~/.local/share/druk/lsp`).
pub fn server_root() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".local").join("share")
    });
    data.join("dq-tui").join("lsp")
}

/// The project's `node_modules/.bin`, then druk's own installs, then `PATH`.
fn resolve_executable(root: &Path, executable: &str) -> PathBuf {
    if executable.contains('/') || executable.contains('\\') {
        return PathBuf::from(executable);
    }
    let names: Vec<String> =
        if cfg!(windows) { vec![format!("{executable}.cmd"), executable.to_string()] } else { vec![executable.to_string()] };
    let installs = server_root();
    for dir in [root.join("node_modules").join(".bin"), installs.join("node_modules").join(".bin")] {
        for name in &names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    let downloaded = installs.join("bin").join(if cfg!(windows) { format!("{executable}.exe") } else { executable.into() });
    if downloaded.is_file() {
        return downloaded;
    }
    PathBuf::from(executable)
}

fn install_hint(install: &Value) -> Option<String> {
    match install.get("kind").and_then(Value::as_str)? {
        "npm" => {
            let packages: Vec<&str> = install.get("packages")?.as_array()?.iter().filter_map(Value::as_str).collect();
            Some(format!("npm i -g {}", packages.join(" ")))
        }
        "download" => Some(format!("Download it from {}", install.get("url")?.as_str()?)),
        _ => install.get("command")?.as_str().map(str::to_string),
    }
}

struct Process {
    child: Arc<Mutex<Child>>,
}

struct Server {
    spec: LanguageServerContribution,
    ctx: Ctx,
    process: Option<Process>,
}

impl Server {
    fn state(&self) -> State {
        lock(&self.ctx.shared).state
    }

    fn serves(&self, language_id: &str) -> bool {
        self.spec.filetypes.iter().any(|f| f == language_id)
    }

    fn is_open(&self, uri: &str) -> bool {
        lock(&self.ctx.shared).versions.contains_key(uri)
    }

    /// A fresh connection (keeping the log), ready to spawn.
    fn reset(&mut self, tx: &Sender<AppEvent>, docs: &Docs) {
        let log = std::mem::take(&mut lock(&self.ctx.shared).log);
        let (out, _) = mpsc::channel();
        self.ctx = Ctx {
            id: self.spec.id.clone(),
            shared: Arc::new(Mutex::new(Shared::new(log))),
            out,
            tx: tx.clone(),
            docs: docs.clone(),
            settings: self.spec.settings.clone(),
        };
        self.process = None;
    }

    fn spawn(&mut self, root: &Path) {
        let Some((executable, args)) = self.spec.command.split_first() else {
            self.ctx.set_state(State::NotInstalled);
            return;
        };
        let program = resolve_executable(root, executable);
        let child = Command::new(&program)
            .args(args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                let missing = error.kind() == std::io::ErrorKind::NotFound;
                let mut line = if missing {
                    format!("{executable} is not installed, or not on PATH")
                } else {
                    format!("{executable}: {error}")
                };
                if let Some(hint) = missing.then(|| self.spec.install.as_ref().and_then(install_hint)).flatten() {
                    line.push_str(&format!(" — {hint}"));
                }
                self.ctx.log(line);
                self.ctx.set_state(if missing { State::NotInstalled } else { State::Crashed });
                return;
            }
        };
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            self.ctx.set_state(State::Crashed);
            return;
        };

        let (out, rx) = mpsc::channel::<Vec<u8>>();
        self.ctx.out = out;
        let child = Arc::new(Mutex::new(child));
        self.process = Some(Process { child: child.clone() });
        self.ctx.log(format!("spawned {}", self.spec.command.join(" ")));
        self.ctx.set_state(State::Starting);

        // Writer: the UI thread never blocks on a server that stopped reading.
        spawn_named(format!("lsp-{}-in", self.spec.id), move || write_loop(stdin, rx));

        let ctx = self.ctx.clone();
        let reader_child = child.clone();
        spawn_named(format!("lsp-{}-out", self.spec.id), move || {
            let mut stdout = stdout;
            let mut decoder = FrameDecoder::new();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        for message in decoder.push(&buf[..n]) {
                            ctx.handle(message);
                        }
                    }
                }
            }
            let status = reap(&reader_child, Duration::from_secs(2));
            let reason = match status {
                Some(code) => format!("exited ({code})"),
                None => "exited".to_string(),
            };
            ctx.die(&reason, State::Crashed);
        });

        // stderr must be drained whether or not anyone reads it, or a chatty server blocks.
        let ctx = self.ctx.clone();
        spawn_named(format!("lsp-{}-err", self.spec.id), move || {
            let mut stderr = stderr;
            let mut tail = Vec::new();
            let mut buf = [0u8; 8192];
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&buf[..n]);
                while let Some(at) = tail.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = tail.drain(..=at).collect();
                    let line = String::from_utf8_lossy(&line).trim_end().to_string();
                    if !line.trim().is_empty() {
                        ctx.log(format!("stderr: {line}"));
                    }
                }
            }
        });

        // A server that never answers `initialize` would sit at "starting" for ever.
        let ctx = self.ctx.clone();
        let timeout_child = child;
        spawn_named(format!("lsp-{}-init", self.spec.id), move || {
            let started = Instant::now();
            while started.elapsed() < INITIALIZE_TIMEOUT {
                thread::sleep(Duration::from_millis(250));
                if lock(&ctx.shared).state != State::Starting {
                    return;
                }
            }
            ctx.die("did not answer initialize", State::Crashed);
            let _ = lock(&timeout_child).kill();
        });

        let root_uri = path_to_uri(root);
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "dq-tui" },
            "rootUri": root_uri,
            "rootPath": root.to_string_lossy(),
            "workspaceFolders": [{ "name": "workspace", "uri": root_uri }],
            "initializationOptions": self.spec.settings.clone().unwrap_or(Value::Null),
            "capabilities": {
                "general": { "positionEncodings": ["utf-32", "utf-16"] },
                "textDocument": {
                    "completion": {
                        "completionItem": {
                            "deprecatedSupport": true,
                            "documentationFormat": ["markdown", "plaintext"],
                            "insertReplaceSupport": true,
                            "labelDetailsSupport": true,
                            "snippetSupport": false,
                            "tagSupport": { "valueSet": [1] },
                        },
                    },
                    "definition": { "linkSupport": true },
                    "diagnostic": { "dynamicRegistration": false, "relatedDocumentSupport": false },
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "implementation": { "linkSupport": true },
                    "publishDiagnostics": { "versionSupport": true },
                    "references": {},
                    "synchronization": { "didSave": true },
                    "typeDefinition": { "linkSupport": true },
                },
                "window": { "workDoneProgress": true },
                // Without `configuration` a server never asks, and eslint then lints nothing.
                "workspace": {
                    "configuration": true,
                    "diagnostics": { "refreshSupport": true },
                    "didChangeConfiguration": { "dynamicRegistration": true },
                    "workspaceFolders": true,
                },
            },
        });
        // Sent straight away: the queue holds everything else until this is answered.
        let id = {
            let mut shared = lock(&self.ctx.shared);
            let id = shared.next_id;
            shared.next_id += 1;
            shared.pending.insert(id, Pending::Initialize);
            id
        };
        self.ctx.send(&json!({ "jsonrpc": "2.0", "id": id, "method": "initialize", "params": params }));
    }

    /// `shutdown` + `exit`; the caller kills after the grace period.
    fn begin_stop(&mut self) {
        let state = {
            let mut shared = lock(&self.ctx.shared);
            shared.stopping = true;
            shared.state
        };
        if matches!(state, State::Starting | State::Running) {
            // Straight to the pipe: a starting server's queue is never flushed now.
            let id = {
                let mut shared = lock(&self.ctx.shared);
                let id = shared.next_id;
                shared.next_id += 1;
                shared.pending.insert(id, Pending::Shutdown);
                id
            };
            self.ctx.send(&json!({ "jsonrpc": "2.0", "id": id, "method": "shutdown", "params": null }));
            self.ctx.send(&json!({ "jsonrpc": "2.0", "method": "exit", "params": null }));
        }
    }
}

fn spawn_named(name: String, f: impl FnOnce() + Send + 'static) {
    let _ = thread::Builder::new().name(name).spawn(f);
}

fn write_loop(mut stdin: ChildStdin, rx: mpsc::Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        if stdin.write_all(&bytes).and_then(|()| stdin.flush()).is_err() {
            break;
        }
    }
}

/// Waits (polling, so `kill` can still take the lock) up to `limit` for the exit code.
fn reap(child: &Mutex<Child>, limit: Duration) -> Option<i32> {
    let started = Instant::now();
    loop {
        if let Ok(Some(status)) = lock(child).try_wait() {
            return status.code();
        }
        if started.elapsed() >= limit {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Manager
// ═══════════════════════════════════════════════════════════════════════════

/// Owns every running server for one workspace; results arrive as `BgMessage::Lsp`.
pub struct LspManager {
    root: PathBuf,
    tx: Sender<AppEvent>,
    docs: Docs,
    servers: Vec<Server>,
}

impl LspManager {
    pub fn new(root: &Path, servers: Vec<LanguageServerContribution>, tx: Sender<AppEvent>) -> Self {
        let docs: Docs = Arc::new(Mutex::new(HashMap::new()));
        // A later contribution claiming an id replaces the earlier spec.
        let mut specs: Vec<LanguageServerContribution> = Vec::new();
        for spec in servers {
            match specs.iter_mut().find(|s| s.id == spec.id) {
                Some(slot) => *slot = spec,
                None => specs.push(spec),
            }
        }
        let servers = specs
            .into_iter()
            .map(|spec| {
                let (out, _) = mpsc::channel();
                let ctx = Ctx {
                    id: spec.id.clone(),
                    shared: Arc::new(Mutex::new(Shared::new(VecDeque::new()))),
                    out,
                    tx: tx.clone(),
                    docs: docs.clone(),
                    settings: spec.settings.clone(),
                };
                Server { spec, ctx, process: None }
            })
            .collect();
        LspManager { root: root.to_path_buf(), tx, docs, servers }
    }

    fn language_of(&self, path: &Path) -> Option<String> {
        lock(&self.docs).get(path).map(|d| d.language_id.clone())
    }

    /// `didOpen` to every server serving `language_id` (spawning on first use).
    pub fn open(&mut self, path: &Path, language_id: &str, text: &str) {
        lock(&self.docs)
            .insert(path.to_path_buf(), Doc { language_id: language_id.to_string(), text: text.to_string() });
        let uri = path_to_uri(path);
        let root = self.root.clone();
        for server in self.servers.iter_mut().filter(|s| s.serves(language_id)) {
            if server.state() == State::Stopped && server.process.is_none() {
                server.spawn(&root);
            }
            if !matches!(server.state(), State::Starting | State::Running) {
                continue;
            }
            if server.is_open(&uri) {
                let version = bump(&server.ctx, &uri);
                server.ctx.notify(
                    "textDocument/didChange",
                    json!({ "textDocument": { "uri": uri, "version": version }, "contentChanges": [{ "text": text }] }),
                );
            } else {
                lock(&server.ctx.shared).versions.insert(uri.clone(), 1);
                server.ctx.log(format!("opened {}", relative(&root, path)));
                server.ctx.notify(
                    "textDocument/didOpen",
                    json!({ "textDocument": { "uri": uri, "languageId": language_id, "version": 1, "text": text } }),
                );
            }
            server.ctx.pull(path);
        }
    }

    /// Full-text `didChange` (debounced by the caller).
    pub fn change(&mut self, path: &Path, text: &str) {
        if let Some(doc) = lock(&self.docs).get_mut(path) {
            doc.text = text.to_string();
        }
        let uri = path_to_uri(path);
        for server in self.servers.iter().filter(|s| s.is_open(&uri)) {
            let version = bump(&server.ctx, &uri);
            server.ctx.notify(
                "textDocument/didChange",
                json!({ "textDocument": { "uri": uri, "version": version }, "contentChanges": [{ "text": text }] }),
            );
            server.ctx.pull(path);
        }
    }

    pub fn save(&mut self, path: &Path) {
        let uri = path_to_uri(path);
        for server in self.servers.iter().filter(|s| s.is_open(&uri)) {
            server.ctx.notify("textDocument/didSave", json!({ "textDocument": { "uri": uri } }));
            server.ctx.pull(path);
        }
    }

    pub fn close(&mut self, path: &Path) {
        lock(&self.docs).remove(path);
        let uri = path_to_uri(path);
        for server in self.servers.iter().filter(|s| s.is_open(&uri)) {
            server.ctx.notify("textDocument/didClose", json!({ "textDocument": { "uri": uri } }));
            lock(&server.ctx.shared).versions.remove(&uri);
            server.ctx.log(format!("closed {}", relative(&self.root, path)));
        }
    }

    /// The first live server holding `path` open (or serving its language).
    fn target(&self, path: &Path) -> Option<&Server> {
        let uri = path_to_uri(path);
        let language = self.language_of(path);
        let live = |s: &&Server| matches!(s.state(), State::Starting | State::Running);
        self.servers
            .iter()
            .filter(live)
            .find(|s| s.is_open(&uri))
            .or_else(|| self.servers.iter().filter(live).find(|s| language.as_deref().is_some_and(|l| s.serves(l))))
    }

    fn text_document_position(&self, server: &Server, path: &Path, pos: CursorPos) -> Value {
        let line_text = lock(&self.docs).get(path).map(|d| line_of(&d.text, pos.line).to_string()).unwrap_or_default();
        let character = server.ctx.encoding().to_lsp(&line_text, pos.col);
        json!({
            "textDocument": { "uri": path_to_uri(path) },
            "position": { "line": pos.line, "character": character },
        })
    }

    /// Sends `method` to the target server, or answers empty at once when none can.
    fn ask(&self, method: &str, path: &Path, pos: CursorPos, mut params_extra: Value, pending: Pending) {
        let sent = self.target(path).is_some_and(|server| {
            let mut params = self.text_document_position(server, path, pos);
            if let (Some(params), Some(extra)) = (params.as_object_mut(), params_extra.as_object_mut()) {
                params.append(extra);
            }
            server.ctx.request(method, params, pending.clone())
        });
        if !sent {
            let event = match pending {
                Pending::Hover { request } => LspEvent::Hover { request, lines: Vec::new() },
                Pending::Locations { request, title } => LspEvent::Locations { request, title, hits: Vec::new() },
                Pending::Completion { request } => LspEvent::Completion { request, items: Vec::new() },
                _ => return,
            };
            let _ = self.tx.send(AppEvent::Bg(Box::new(BgMessage::Lsp(event))));
        }
    }

    /// Replies arrive as `LspEvent::Hover { request, .. }`.
    pub fn hover(&mut self, request: u64, path: &Path, pos: CursorPos) {
        self.ask("textDocument/hover", path, pos, json!({}), Pending::Hover { request });
    }

    /// kind: "definition" | "references" | "implementation" | "typeDefinition".
    pub fn locations(&mut self, request: u64, kind: &str, path: &Path, pos: CursorPos) {
        let extra = if kind == "references" { json!({ "context": { "includeDeclaration": true } }) } else { json!({}) };
        let pending = Pending::Locations { request, title: location_title(kind) };
        self.ask(&format!("textDocument/{kind}"), path, pos, extra, pending);
    }

    pub fn completion(&mut self, request: u64, path: &Path, pos: CursorPos) {
        self.ask("textDocument/completion", path, pos, json!({}), Pending::Completion { request });
    }

    pub fn status(&self) -> Vec<LspServerStatus> {
        self.servers
            .iter()
            .map(|server| {
                let shared = lock(&server.ctx.shared);
                let executable = server.spec.command.first().cloned().unwrap_or_default();
                let name = Path::new(&executable)
                    .file_name()
                    .map_or_else(|| executable.clone(), |n| n.to_string_lossy().into_owned());
                LspServerStatus {
                    id: server.spec.id.clone(),
                    name,
                    state: shared.state.label().to_string(),
                    filetypes: server.spec.filetypes.clone(),
                    command: server.spec.command.join(" "),
                    log: shared.log.iter().cloned().collect(),
                }
            })
            .collect()
    }

    pub fn restart(&mut self) {
        self.stop_all();
        let tx = self.tx.clone();
        let docs = self.docs.clone();
        for server in &mut self.servers {
            server.reset(&tx, &docs);
            server.ctx.set_state(State::Stopped);
        }
        let open: Vec<(PathBuf, Doc)> = lock(&self.docs).iter().map(|(p, d)| (p.clone(), d.clone())).collect();
        for (path, doc) in open {
            self.open(&path, &doc.language_id, &doc.text);
        }
    }

    /// `shutdown` + `exit`, then kill after a short grace period.
    pub fn shutdown(&mut self) {
        self.stop_all();
        for server in &self.servers {
            lock(&server.ctx.shared).state = State::Stopped;
        }
    }

    fn stop_all(&mut self) {
        for server in &mut self.servers {
            server.begin_stop();
        }
        let started = Instant::now();
        let children: Vec<Arc<Mutex<Child>>> =
            self.servers.iter_mut().filter_map(|s| s.process.take()).map(|p| p.child).collect();
        let mut alive = children;
        while !alive.is_empty() && started.elapsed() < SHUTDOWN_GRACE {
            alive.retain(|child| !matches!(lock(child).try_wait(), Ok(Some(_))));
            if !alive.is_empty() {
                thread::sleep(Duration::from_millis(20));
            }
        }
        for child in alive {
            let mut child = lock(&child);
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for LspManager {
    fn drop(&mut self) {
        // Never leave a server behind; `shutdown` already emptied this when it ran.
        for server in &mut self.servers {
            if let Some(process) = server.process.take() {
                lock(&server.ctx.shared).stopping = true;
                let mut child = lock(&process.child);
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn bump(ctx: &Ctx, uri: &str) -> i64 {
    let mut shared = lock(&ctx.shared);
    let version = shared.versions.get(uri).copied().unwrap_or(1) + 1;
    shared.versions.insert(uri.to_string(), version);
    version
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    #[test]
    fn framing_round_trip() {
        let a = json!({ "jsonrpc": "2.0", "id": 1, "result": { "text": "héllo ✓" } });
        let b = json!({ "jsonrpc": "2.0", "method": "x", "params": [1, 2] });
        let mut stream = encode_message(&a);
        assert!(stream.starts_with(b"Content-Length: "));
        stream.extend(encode_message(&b));
        // Byte-at-a-time: lengths are bytes, and a frame may split anywhere.
        let mut decoder = FrameDecoder::new();
        let mut got = Vec::new();
        for byte in &stream {
            got.extend(decoder.push(std::slice::from_ref(byte)));
        }
        assert_eq!(got, vec![a.clone(), b.clone()]);
        // All at once.
        assert_eq!(FrameDecoder::new().push(&stream), vec![a, b]);
    }

    #[test]
    fn framing_tolerates_junk() {
        let mut decoder = FrameDecoder::new();
        let mut stream = b"Content-Type: x\r\ncontent-length:  4\r\n\r\nnope".to_vec();
        stream.extend(b"X-Other: 1\r\n\r\n");
        stream.extend(encode_message(&json!(7)));
        assert_eq!(decoder.push(&stream), vec![json!(7)]);
    }

    #[test]
    fn uri_round_trip() {
        for raw in ["/tmp/a b/c#d?.rs", "/home/ü/naïve file%.txt", "/x/[y]/z@1:2", "/plain/path.ts"] {
            let path = Path::new(raw);
            let uri = path_to_uri(path);
            assert!(uri.starts_with("file:///"), "{uri}");
            assert!(!uri[7..].contains(' ') && !uri[7..].contains('#') && !uri[7..].contains('?'), "{uri}");
            assert_eq!(uri_to_path(&uri).as_deref(), Some(path), "{uri}");
        }
        assert_eq!(path_to_uri(Path::new("/a b")), "file:///a%20b");
        assert_eq!(uri_to_path("file:///a%20b").unwrap(), PathBuf::from("/a b"));
        assert_eq!(uri_to_path("file://localhost/a").unwrap(), PathBuf::from("/a"));
        assert_eq!(uri_to_path("FILE:///a#frag").unwrap(), PathBuf::from("/a"));
        assert_eq!(uri_to_path("https://x/a"), None);
        assert_eq!(uri_to_path("file://server/share"), None);
        assert_eq!(uri_to_path("file:///bad%zz"), None);
        assert_eq!(uri_to_path("file:///trunc%2"), None);
    }

    #[test]
    fn position_encodings() {
        let line = "a😀bé";
        assert_eq!(Encoding::Utf16.to_lsp(line, 2), 3);
        assert_eq!(Encoding::Utf16.decode_lsp(line, 3), 2);
        assert_eq!(Encoding::Utf32.to_lsp(line, 2), 2);
        assert_eq!(Encoding::Utf8.to_lsp(line, 4), 1 + 4 + 1 + 2);
        assert_eq!(Encoding::Utf16.decode_lsp(line, 99), 4);
        assert_eq!(Encoding::Utf16.to_lsp(line, 6), 7);
        assert_eq!(line_of("x\r\ny\n", 0), "x");
        assert_eq!(line_of("x\r\ny\n", 5), "");
    }

    #[test]
    fn reply_shaping() {
        let hover = json!({ "contents": { "kind": "markdown", "value": "```rust\nfn x()\n```\n\n**Bold** and `code` [link](http://e)" } });
        assert_eq!(hover_lines(&hover), vec!["fn x()", "", "Bold and code link"]);
        let marked = json!({ "contents": ["plain", { "language": "ts", "value": "let a" }] });
        assert_eq!(hover_lines(&marked), vec!["plain", "", "let a"]);
        assert!(hover_lines(&Value::Null).is_empty());
        assert_eq!(plain_markup("a *em* b\n- item"), "a em b\n• item");

        assert_eq!(strip_snippet("foo(${1:a}, ${2:b})$0"), "foo(a, b)");
        assert_eq!(strip_snippet("x${1|one,two|}"), "xone");
        let list = json!({ "isIncomplete": false, "items": [
            { "label": "push", "kind": 2, "detail": "fn(&mut self)", "insertText": "push(${1:v})", "insertTextFormat": 2 },
            { "label": "len", "labelDetails": { "detail": "()" }, "textEdit": { "newText": "len()", "range": {} } },
            { "label": "x", "kind": 99 },
            { "nolabel": true },
        ]});
        let items = completion_items(&list);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0], CompletionItem {
            label: "push".into(),
            detail: Some("fn(&mut self)".into()),
            insert_text: "push(v)".into(),
            kind: Some("method".into()),
        });
        assert_eq!(items[1].insert_text, "len()");
        assert_eq!(items[1].detail.as_deref(), Some("()"));
        assert_eq!(items[2].insert_text, "x");
        assert_eq!(items[2].kind, None);
    }

    #[test]
    fn diagnostics_convert() {
        let raw = json!({
            "range": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 5 } },
            "severity": 2, "message": "unused", "code": 6133,
        });
        let d = convert_diagnostic(&raw, Path::new("/a.ts"), "😀x yz", Encoding::Utf16, "typescript").unwrap();
        assert_eq!((d.line, d.col, d.end_line, d.end_col), (0, 2, 0, 4));
        assert_eq!(d.severity, Severity::Warning);
        assert_eq!(d.code.as_deref(), Some("6133"));
        assert_eq!(d.source.as_deref(), Some("typescript"));
    }

    fn events(rx: &Receiver<AppEvent>, until: impl Fn(&[LspEvent]) -> bool) -> Vec<LspEvent> {
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while !until(&got) {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(AppEvent::Bg(message)) => {
                    if let BgMessage::Lsp(event) = *message {
                        got.push(event);
                    }
                }
                Ok(_) => {}
                Err(_) => panic!("timed out; got {got:#?}"),
            }
        }
        got
    }

    #[test]
    fn missing_binary_is_not_installed() {
        let (tx, rx) = mpsc::channel();
        let spec = LanguageServerContribution {
            id: "ghost".into(),
            command: vec!["druk-no-such-language-server-xyz".into()],
            filetypes: vec!["ghostlang".into()],
            install: Some(json!({ "kind": "npm", "packages": ["ghost-ls"] })),
            settings: None,
        };
        let mut manager = LspManager::new(Path::new("/"), vec![spec], tx);
        assert_eq!(manager.status()[0].state, "stopped");
        manager.open(Path::new("/x.ghost"), "other", "");
        assert!(rx.try_recv().is_err(), "a non-matching language spawns nothing");
        manager.open(Path::new("/x.ghost"), "ghostlang", "text");
        let got = events(&rx, |e| e.iter().any(|e| matches!(e, LspEvent::ServerState { .. })));
        assert!(got.contains(&LspEvent::ServerState { server: "ghost".into(), state: "not installed".into() }));
        let status = manager.status();
        assert_eq!(status[0].state, "not installed");
        assert_eq!(status[0].name, "druk-no-such-language-server-xyz");
        assert!(status[0].log.iter().any(|l| l.contains("npm i -g ghost-ls")), "{:?}", status[0].log);
        // Requests against it answer empty instead of hanging.
        manager.hover(9, Path::new("/x.ghost"), CursorPos::new(0, 0));
        let got = events(&rx, |e| e.iter().any(|e| matches!(e, LspEvent::Hover { .. })));
        assert!(got.contains(&LspEvent::Hover { request: 9, lines: vec![] }));
        manager.change(Path::new("/x.ghost"), "more");
        manager.save(Path::new("/x.ghost"));
        manager.close(Path::new("/x.ghost"));
        manager.shutdown();
    }

    const FAKE_SERVER: &str = r#"
import sys, json
def read():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.decode().strip()
        if not line:
            break
        k, v = line.split(':', 1)
        headers[k.strip().lower()] = v.strip()
    return json.loads(sys.stdin.buffer.read(int(headers['content-length'])))
def send(msg):
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    sys.stdout.buffer.flush()
sys.stderr.write('fake server up\n'); sys.stderr.flush()
while True:
    m = read()
    if m is None:
        break
    meth = m.get('method')
    if meth == 'initialize':
        send({'jsonrpc': '2.0', 'id': m['id'], 'result': {'capabilities': {'positionEncoding': 'utf-16'}}})
        send({'jsonrpc': '2.0', 'id': 99, 'method': 'workspace/configuration', 'params': {'items': [{}]}})
    elif meth in ('textDocument/didOpen', 'textDocument/didChange'):
        uri = m['params']['textDocument']['uri']
        text = m['params']['textDocument'].get('text') or m['params']['contentChanges'][0]['text']
        send({'jsonrpc': '2.0', 'method': 'textDocument/publishDiagnostics', 'params': {'uri': uri,
              'version': m['params']['textDocument']['version'],
              'diagnostics': [{'range': {'start': {'line': 0, 'character': 2}, 'end': {'line': 0, 'character': 3}},
                               'message': 'len %d' % len(text), 'severity': 1, 'source': 'fake'}]}})
    elif meth == 'textDocument/hover':
        p = m['params']['position']
        send({'jsonrpc': '2.0', 'id': m['id'], 'result': {'contents': {'kind': 'markdown',
              'value': 'at %d:%d' % (p['line'], p['character'])}}})
    elif meth == 'textDocument/definition':
        send({'jsonrpc': '2.0', 'id': str(m['id']), 'result': [{'targetUri': m['params']['textDocument']['uri'],
              'targetRange': {'start': {'line': 0, 'character': 0}, 'end': {'line': 0, 'character': 9}},
              'targetSelectionRange': {'start': {'line': 0, 'character': 2}, 'end': {'line': 0, 'character': 3}}}]})
    elif meth == 'textDocument/completion':
        send({'jsonrpc': '2.0', 'id': m['id'], 'result': {'isIncomplete': False, 'items': [{'label': 'hello', 'kind': 3}]}})
    elif meth == 'textDocument/references':
        send({'jsonrpc': '2.0', 'id': m['id'], 'error': {'code': -32603, 'message': 'nope'}})
    elif meth == 'shutdown':
        send({'jsonrpc': '2.0', 'id': m['id'], 'result': None})
    elif meth == 'exit':
        break
    elif 'id' in m and meth is None and m['id'] == 99:
        sys.stderr.write('config %s\n' % json.dumps(m.get('result'))); sys.stderr.flush()
"#;

    fn python() -> Option<&'static str> {
        ["python3", "python"].into_iter().find(|bin| {
            Command::new(bin).arg("-c").arg("import json").output().is_ok_and(|o| o.status.success())
        })
    }

    #[test]
    fn talks_to_a_fake_server() {
        let Some(python) = python() else {
            eprintln!("skipping: no python3");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake_ls.py");
        std::fs::write(&script, FAKE_SERVER).unwrap();
        let (tx, rx) = mpsc::channel();
        let spec = LanguageServerContribution {
            id: "fake".into(),
            command: vec![python.into(), script.to_string_lossy().into_owned()],
            filetypes: vec!["fakelang".into()],
            settings: Some(json!({ "fake": { "on": true } })),
            install: None,
        };
        let mut manager = LspManager::new(dir.path(), vec![spec], tx);
        let file = dir.path().join("my file.fk");
        manager.open(&file, "fakelang", "😀abc\nline two");
        let got = events(&rx, |e| e.iter().any(|e| matches!(e, LspEvent::Diagnostics { .. })));
        assert!(got.contains(&LspEvent::ServerState { server: "fake".into(), state: "starting".into() }));
        assert!(got.contains(&LspEvent::ServerState { server: "fake".into(), state: "running".into() }));
        let Some(LspEvent::Diagnostics { path, server, items }) =
            got.iter().find(|e| matches!(e, LspEvent::Diagnostics { .. }))
        else {
            unreachable!()
        };
        assert_eq!(path, &file);
        assert_eq!(server, "fake");
        assert_eq!(items[0].message, "len 13");
        // UTF-16 character 2 is after the emoji: char column 1.
        assert_eq!((items[0].col, items[0].end_col), (1, 2));
        assert_eq!(items[0].source.as_deref(), Some("fake"));

        manager.change(&file, "😀abcd");
        let got = events(&rx, |e| e.iter().any(|e| matches!(e, LspEvent::Diagnostics { .. })));
        assert!(got.iter().any(|e| matches!(e, LspEvent::Diagnostics { items, .. } if items[0].message == "len 5")));

        manager.hover(1, &file, CursorPos::new(0, 2));
        let got = events(&rx, |e| e.iter().any(|e| matches!(e, LspEvent::Hover { .. })));
        assert!(got.contains(&LspEvent::Hover { request: 1, lines: vec!["at 0:3".into()] }), "{got:?}");

        manager.locations(2, "definition", &file, CursorPos::new(0, 1));
        let got = events(&rx, |e| e.iter().any(|e| matches!(e, LspEvent::Locations { .. })));
        let hit = SearchMatch { path: Some(file.clone()), line: 0, col: 1, end_col: 2, preview: "😀abcd".into() };
        assert!(got.contains(&LspEvent::Locations { request: 2, title: "Definitions".into(), hits: vec![hit] }));

        manager.locations(3, "references", &file, CursorPos::new(0, 1));
        let got = events(&rx, |e| e.iter().any(|e| matches!(e, LspEvent::Locations { .. })));
        assert!(got.contains(&LspEvent::Locations { request: 3, title: "References".into(), hits: vec![] }));

        manager.completion(4, &file, CursorPos::new(0, 0));
        let got = events(&rx, |e| e.iter().any(|e| matches!(e, LspEvent::Completion { .. })));
        let item = CompletionItem { label: "hello".into(), detail: None, insert_text: "hello".into(), kind: Some("function".into()) };
        assert!(got.contains(&LspEvent::Completion { request: 4, items: vec![item] }));

        let status = manager.status();
        assert_eq!(status[0].state, "running");
        assert!(status[0].log.iter().any(|l| l.contains("fake server up")), "{:?}", status[0].log);
        // workspace/configuration was answered with the settings.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !manager.status()[0].log.iter().any(|l| l.contains(r#"config [{"fake": {"on": true}}]"#)) {
            assert!(Instant::now() < deadline, "{:?}", manager.status()[0].log);
            thread::sleep(Duration::from_millis(20));
        }

        manager.restart();
        let got = events(&rx, |e| {
            e.iter().any(|e| matches!(e, LspEvent::ServerState { state, .. } if state == "running"))
                && e.iter().any(|e| matches!(e, LspEvent::Diagnostics { .. }))
        });
        assert!(!got.iter().any(|e| matches!(e, LspEvent::ServerState { state, .. } if state == "crashed")), "{got:?}");

        manager.close(&file);
        manager.shutdown();
        assert_eq!(manager.status()[0].state, "stopped");
    }
}
