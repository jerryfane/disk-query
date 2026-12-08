use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use dq_tui::core::lsp::{FrameDecoder, LspManager, encode_message, path_to_uri, uri_to_path};
use dq_tui::types::{AppEvent, BgMessage, CursorPos, LanguageServerContribution, LspEvent, Severity};
use serde_json::json;

fn python() -> Option<&'static str> {
    ["python3", "python"].into_iter().find(|bin| {
        Command::new(bin).arg("-c").arg("import json").output().is_ok_and(|o| o.status.success())
    })
}

fn wait_for(rx: &Receiver<AppEvent>, until: impl Fn(&[LspEvent]) -> bool) -> Vec<LspEvent> {
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !until(&got) {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(AppEvent::Bg(msg)) => {
                if let BgMessage::Lsp(ev) = *msg {
                    got.push(ev);
                }
            }
            Ok(_) => {}
            Err(_) => panic!("timed out waiting for LSP events; got: {got:#?}"),
        }
    }
    got
}

#[test]
fn framing_and_uri_public_api() {
    let msg = json!({"jsonrpc": "2.0", "id": 42, "method": "ping", "params": {"s": "café"}});
    let encoded = encode_message(&msg);
    let mut dec = FrameDecoder::new();
    assert_eq!(dec.push(&encoded[..10]), Vec::<serde_json::Value>::new());
    assert_eq!(dec.push(&encoded[10..]), vec![msg]);

    let p = Path::new("/tmp/dir with spaces/file#1.rs");
    let uri = path_to_uri(p);
    assert_eq!(uri, "file:///tmp/dir%20with%20spaces/file%231.rs");
    assert_eq!(uri_to_path(&uri).as_deref(), Some(p));
}

/// Fake server supporting pull diagnostics, stale version publishing, implementation/typeDefinition,
/// and intentional crash on a special hover position.
const PULL_AND_CRASH_SERVER: &str = r#"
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

pull_count = 0
while True:
    m = read()
    if m is None:
        break
    meth = m.get('method')
    if meth == 'initialize':
        send({'jsonrpc': '2.0', 'id': m['id'], 'result': {
            'capabilities': {
                'positionEncoding': 'utf-32',
                'diagnosticProvider': {'interFileDependencies': False, 'workspaceDiagnostics': False}
            }
        }})
    elif meth == 'textDocument/diagnostic':
        pull_count += 1
        send({'jsonrpc': '2.0', 'id': m['id'], 'result': {
            'kind': 'full',
            'items': [{
                'range': {'start': {'line': 0, 'character': 0}, 'end': {'line': 0, 'character': 3}},
                'severity': 3,
                'message': f'pull #{pull_count}',
                'code': 'P1'
            }]
        }})
    elif meth == 'textDocument/didChange':
        uri = m['params']['textDocument']['uri']
        # Send a stale version=1 diagnostic (current is 2) — client must ignore it!
        send({'jsonrpc': '2.0', 'method': 'textDocument/publishDiagnostics', 'params': {
            'uri': uri,
            'version': 1,
            'diagnostics': [{
                'range': {'start': {'line': 0, 'character': 0}, 'end': {'line': 0, 'character': 1}},
                'severity': 1,
                'message': 'STALE'
            }]
        }})
    elif meth in ('textDocument/implementation', 'textDocument/typeDefinition'):
        send({'jsonrpc': '2.0', 'id': m['id'], 'result': {
            'uri': m['params']['textDocument']['uri'],
            'range': {'start': {'line': 0, 'character': 1}, 'end': {'line': 0, 'character': 4}}
        }})
    elif meth == 'textDocument/hover':
        # Crash without replying to test crash recovery
        sys.exit(2)
    elif meth == 'shutdown':
        send({'jsonrpc': '2.0', 'id': m['id'], 'result': None})
    elif meth == 'exit':
        break
"#;

#[test]
fn pull_diagnostics_stale_drop_and_crash_handling() {
    let Some(python) = python() else {
        eprintln!("skipping: no python3");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("pull_ls.py");
    std::fs::write(&script, PULL_AND_CRASH_SERVER).unwrap();

    let (tx, rx) = mpsc::channel();
    let spec = LanguageServerContribution {
        id: "pull-srv".into(),
        command: vec![python.into(), script.to_string_lossy().into_owned()],
        filetypes: vec!["pulltest".into()],
        settings: None,
        install: None,
    };
    let mut mgr = LspManager::new(dir.path(), vec![spec], tx);
    let file = dir.path().join("demo.pt");
    mgr.open(&file, "pulltest", "let x = 1;");

    // Should pull diagnostics automatically after initialize
    let got = wait_for(&rx, |ev| ev.iter().any(|e| matches!(e, LspEvent::Diagnostics { .. })));
    let diags = got
        .iter()
        .find_map(|e| match e {
            LspEvent::Diagnostics { items, .. } => Some(items),
            _ => None,
        })
        .unwrap();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].message, "pull #1");
    assert_eq!(diags[0].severity, Severity::Info);
    assert_eq!(diags[0].code.as_deref(), Some("P1"));

    // Change triggers stale publish (version 1 < 2, ignored) and pull #2
    mgr.change(&file, "let x = 2;");
    let got = wait_for(&rx, |ev| {
        ev.iter().any(|e| matches!(e, LspEvent::Diagnostics { items, .. } if items.iter().any(|d| d.message == "pull #2")))
    });
    assert!(
        !got.iter().any(|e| matches!(e, LspEvent::Diagnostics { items, .. } if items.iter().any(|d| d.message == "STALE"))),
        "stale diagnostics must be dropped: {got:#?}"
    );

    // implementation and typeDefinition
    mgr.locations(10, "implementation", &file, CursorPos::new(0, 1));
    let got = wait_for(&rx, |ev| ev.iter().any(|e| matches!(e, LspEvent::Locations { request: 10, .. })));
    assert!(got.iter().any(|e| matches!(
        e,
        LspEvent::Locations { request: 10, title, hits } if title == "Implementations" && hits.len() == 1
    )));

    mgr.locations(11, "typeDefinition", &file, CursorPos::new(0, 1));
    let got = wait_for(&rx, |ev| ev.iter().any(|e| matches!(e, LspEvent::Locations { request: 11, .. })));
    assert!(got.iter().any(|e| matches!(
        e,
        LspEvent::Locations { request: 11, title, hits } if title == "Type definitions" && hits.len() == 1
    )));

    // Hover crashes server -> pending hover gets empty reply, server transitions to "crashed"
    mgr.hover(12, &file, CursorPos::new(0, 0));
    let got = wait_for(&rx, |ev| {
        ev.iter().any(|e| matches!(e, LspEvent::Hover { request: 12, .. }))
            && ev.iter().any(|e| matches!(e, LspEvent::ServerState { state, .. } if state == "crashed"))
    });
    assert!(got.contains(&LspEvent::Hover { request: 12, lines: Vec::new() }));
    assert_eq!(mgr.status()[0].state, "crashed");

    mgr.shutdown();
}
