//! Windows of the Mac app on projects of another machine's host: what
//! closing one and quitting do there, and which come back.

use oxplow_ai::secrets::{MemorySecrets, SecretStore};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use oxplow_tauri_ipc::windows::ShellWindows;

/// A host on another machine that only says what it was asked: each
/// request's line and body.
fn other_host() -> (String, mpsc::Receiver<(String, String)>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (tx, asked) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim().to_ascii_lowercase();
                if header.is_empty() {
                    break;
                }
                if let Some(n) = header.strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")
                .unwrap();
            let line = first.trim().trim_end_matches(" HTTP/1.1").to_string();
            let _ = tx.send((line, String::from_utf8(body).unwrap()));
        }
    });
    (origin, asked)
}

/// A shell with two windows on `origin`'s projects `prj-1` and `prj-2`.
#[expect(
    clippy::disallowed_methods,
    reason = "a test seeds the paired host's token"
)]
fn shell(home: &Path, origin: &str) -> ShellWindows {
    let secrets = MemorySecrets::default();
    secrets
        .set(&oxplow_host::remote::account(origin), "t")
        .unwrap();
    let shell = ShellWindows::new(Some(home.to_path_buf()), Arc::new(secrets));
    shell.registry.insert_remote("project-1", origin, "prj-1");
    shell.registry.insert_remote("project-2", origin, "prj-2");
    // Writes the session: the windows open now.
    shell.forget_unrestored("https://another");
    shell
}

/// Closing a window on another machine's project lets go of it there,
/// and it doesn't come back at the next start; the other one does.
#[test]
fn closing_a_remote_window_lets_go_there() {
    let home = tempfile::tempdir().unwrap();
    let (origin, asked) = other_host();
    let shell = shell(home.path(), &origin);
    assert!(shell.on_window_closed("project-1"));
    let (line, body) = asked.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(line, "DELETE /host/holds");
    assert!(body.contains("\"prj-1\""), "{body}");
    assert_eq!(
        ShellWindows::remote_restorable(&shell.session_entries()),
        vec![(origin, "prj-2".to_string())]
    );
}

/// A quit closes every window and lets go of nothing on another
/// machine: the work goes on there, and both windows come back.
#[test]
fn quitting_lets_go_of_nothing_there_and_keeps_both_windows() {
    let home = tempfile::tempdir().unwrap();
    let (origin, asked) = other_host();
    let shell = shell(home.path(), &origin);
    shell.begin_quit();
    assert!(shell.on_window_closed("project-1"));
    assert!(shell.on_window_closed("project-2"));
    assert!(
        asked.recv_timeout(Duration::from_millis(300)).is_err(),
        "nothing is asked there"
    );
    let again = ShellWindows::new(
        Some(home.path().to_path_buf()),
        Arc::new(MemorySecrets::default()),
    );
    assert_eq!(
        ShellWindows::remote_restorable(&again.session_entries()),
        vec![
            (origin.clone(), "prj-1".to_string()),
            (origin, "prj-2".to_string())
        ]
    );
}
