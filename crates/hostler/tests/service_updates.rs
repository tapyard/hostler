//! The service's update check against the real binary (P7d T5, spec §6.7): a debug service reads
//! only a `file://` or `http://127.0.0.1:` test index, never the network. A release build runs
//! only the test that makes no check (the others' imports are unused there).
#![cfg_attr(not(debug_assertions), allow(unused_imports))]

mod common;
#[path = "common/raw.rs"]
mod raw;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::Duration;

use common::{Home, stderr, stdout};
use hostler::contract::updates::{UpdateCheckRequest, UpdateStatus};
use hostler::contract::wire::{Event, Request};
use raw::{Raw, blocking, runtime};

#[cfg(debug_assertions)]
fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/crates-index/hostler-0.0.99")
}

/// `file:///…` for a local path on every system (`file:///C:/…` on Windows).
#[cfg(debug_assertions)]
fn file_url(path: &std::path::Path) -> String {
    let path = path.display().to_string().replace('\\', "/");
    format!(
        "file://{}{path}",
        if path.starts_with('/') { "" } else { "/" }
    )
}

#[cfg(debug_assertions)]
fn start_with_index(home: &Home, url: &str) {
    let out = home
        .hostler()
        .env("HOSTLER_TEST_UPDATE_INDEX_URL", url)
        .args(["service", "start"])
        .output()
        .unwrap();
    assert!(out.status.success(), "service start: {}", stderr(&out));
}

fn hostler(home: &Home, args: &[&str]) -> String {
    let out = home.hostler().args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", stderr(&out));
    stdout(&out)
}

#[cfg(debug_assertions)]
fn check_now(home: &Home) -> UpdateStatus {
    let value = blocking(|| {
        home.call(Request::ServiceUpdateCheck(UpdateCheckRequest {
            enabled: None,
            now: true,
        }))
    })
    .expect("service.update_check");
    serde_json::from_value(value).unwrap()
}

/// A check finds 0.0.99 in the file index (yanked, pre-release and broken lines skipped), sends
/// one `service.update_changed`, and `service status` names the update. A second "now" within
/// the minute sends nothing. Debug builds only: a release build ignores the test URL and would
/// read the real index.
#[cfg(debug_assertions)]
#[test]
fn a_file_index_check_reports_the_update_once() {
    let home = Home::new();
    start_with_index(&home, &file_url(&fixture()));
    runtime().block_on(async {
        let mut raw = Raw::connect(&home).await;
        let status = check_now(&home);
        assert_eq!(status.latest.as_deref(), Some("0.0.99"), "{status:?}");
        assert!(status.available && status.enabled && status.error.is_none());
        let updates = |events: Vec<(u64, Event)>| {
            events
                .into_iter()
                .filter_map(|(_, e)| match e {
                    Event::ServiceUpdateChanged(s) => Some(s),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let got = updates(raw.events_within(Duration::from_secs(1)).await);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].latest.as_deref(), Some("0.0.99"));
        assert!(got[0].revision <= status.revision);

        let again = check_now(&home);
        assert_eq!(again, status, "at most one check a minute");
        assert!(updates(raw.events_within(Duration::from_secs(1)).await).is_empty());
    });
    let text = hostler(&home, &["service", "status"]);
    assert!(text.contains("  update: 0.0.99 available"), "{text}");
}

/// `--off` is kept in the home's store across a restart; `--on` turns it back.
#[test]
fn off_survives_a_restart() {
    let home = Home::new();
    home.start_service();
    let text = hostler(&home, &["service", "updates", "--off"]);
    assert!(
        text.starts_with("updates: off · not checked yet · you have "),
        "{text}"
    );
    hostler(&home, &["service", "restart"]);
    let text = hostler(&home, &["service", "updates"]);
    assert!(text.starts_with("updates: off"), "{text}");
    let out = home
        .hostler()
        .args(["service", "updates", "--check-now"])
        .output()
        .unwrap();
    assert!(
        stderr(&out).contains("hostler service updates --on"),
        "{}",
        stderr(&out)
    );
    let text = hostler(&home, &["service", "updates", "--on"]);
    assert!(text.starts_with("updates: on"), "{text}");
}

/// A 127.0.0.1 index that answers one request with the fixture after `delay`; the thread
/// returns the request's head.
#[cfg(debug_assertions)]
fn index_server(delay: Duration) -> (u16, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = std::fs::read(fixture()).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut request = Vec::new();
        let mut byte = [0u8; 1];
        while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
            request.push(byte[0]);
        }
        std::thread::sleep(delay);
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
        String::from_utf8(request).unwrap()
    });
    (port, server)
}

/// T6-1: a slow index never holds the connection. "Check now" answers within its bound,
/// another request on the same connection is answered while the check runs, and the result
/// arrives afterwards as `service.update_changed`.
#[cfg(debug_assertions)]
#[test]
fn a_slow_check_does_not_hold_the_connection() {
    let (port, server) = index_server(Duration::from_secs(5));
    let home = Home::new();
    start_with_index(&home, &format!("http://127.0.0.1:{port}/ho/st/hostler"));
    runtime().block_on(async {
        let mut raw = Raw::connect(&home).await;
        let started = std::time::Instant::now();
        let answer = raw
            .call(2, "service.update_check", Some(r#"{"now":true}"#))
            .await;
        assert!(
            started.elapsed() < Duration::from_millis(2750),
            "{:?}",
            started.elapsed()
        );
        let update: UpdateStatus = serde_json::from_value(answer["result"].clone()).unwrap();
        assert_eq!(update.latest, None, "{answer}");
        let status = raw.call(3, "service.status", None).await;
        assert!(status["result"]["pid"].is_u64(), "{status}");
        assert!(
            started.elapsed() < Duration::from_millis(2750),
            "{:?}",
            started.elapsed()
        );
        let update = loop {
            if let (_, Event::ServiceUpdateChanged(update)) = raw.event().await {
                break update;
            }
        };
        assert!(started.elapsed() >= Duration::from_secs(4));
        assert_eq!(update.latest.as_deref(), Some("0.0.99"));
        assert!(update.available);
    });
    server.join().unwrap();
}

/// The fetch finishes just before the reply deadline. Its save and an opt-out are
/// blocked on the same writer, but neither can block events or subsequent requests.
#[cfg(debug_assertions)]
#[test]
fn sqlite_contention_does_not_hold_replies_or_events() {
    let (port, server) = index_server(Duration::from_millis(1800));
    let home = Home::new();
    start_with_index(&home, &format!("http://127.0.0.1:{port}/ho/st/hostler"));
    let paths = home.paths();
    let writer = rusqlite::Connection::open(&paths.db).unwrap();
    // Fail an out-of-order opt-out instead of letting the final rows hide the race.
    writer
        .execute_batch(
            "CREATE TRIGGER check_save_order BEFORE INSERT ON settings
         WHEN NEW.key='updates.check' AND NOT EXISTS
             (SELECT 1 FROM settings WHERE key='updates.last_check')
         BEGIN SELECT RAISE(FAIL, 'setting overtook result'); END;
         BEGIN IMMEDIATE",
        )
        .unwrap();
    runtime().block_on(async {
        let mut client = hostler::client::Client::connect(&paths).await.unwrap();
        tokio::time::timeout(Duration::from_millis(2750), async {
            let reply = client
                .call(Request::ServiceUpdateCheck(UpdateCheckRequest {
                    enabled: None,
                    now: true,
                }))
                .await
                .unwrap();
            let reply: UpdateStatus = serde_json::from_value(reply).unwrap();
            assert!(reply.enabled);
            let status = client.call(Request::ServiceStatus).await.unwrap();
            let update: UpdateStatus = serde_json::from_value(status["update"].clone()).unwrap();
            assert!(update.revision >= reply.revision);
            loop {
                if let Event::ServiceUpdateChanged(event) = client.next_event().await.unwrap() {
                    assert_eq!(event.latest.as_deref(), Some("0.0.99"));
                    break;
                }
            }
            let off = client
                .call(Request::ServiceUpdateCheck(UpdateCheckRequest {
                    enabled: Some(false),
                    now: false,
                }))
                .await
                .unwrap();
            let off: UpdateStatus = serde_json::from_value(off).unwrap();
            assert!(!off.enabled && !off.available);
            assert_eq!(off.latest.as_deref(), Some("0.0.99"));
        })
        .await
        .expect("a request or update event waited for SQLite");
        writer.execute_batch("ROLLBACK").unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let saved: i64 = writer
                    .query_row(
                        "SELECT count(*) FROM settings WHERE (key='updates.check' AND value='off')
                         OR (key='updates.last_check' AND value LIKE '%0.0.99%')",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                if saved == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the queued writes did not land");
    });
    server.join().unwrap();
}

/// The CLI waits for a slow check's result before it prints.
#[cfg(debug_assertions)]
#[test]
fn check_now_in_the_cli_prints_a_slow_result() {
    let (port, server) = index_server(Duration::from_secs(5));
    let home = Home::new();
    start_with_index(&home, &format!("http://127.0.0.1:{port}/ho/st/hostler"));
    let text = hostler(&home, &["service", "updates", "--check-now"]);
    assert!(text.contains("latest 0.0.99 (checked just now)"), "{text}");
    server.join().unwrap();
}

/// Over HTTP the request is the GET of the index path with `Host`, `User-Agent: hostler` and
/// `Accept: */*`, and nothing else.
#[cfg(debug_assertions)]
#[test]
fn an_http_check_sends_only_the_three_headers() {
    let (port, server) = index_server(Duration::ZERO);
    let home = Home::new();
    start_with_index(&home, &format!("http://127.0.0.1:{port}/ho/st/hostler"));
    let text = hostler(&home, &["service", "updates", "--check-now"]);
    assert!(text.contains("latest 0.0.99 (checked just now)"), "{text}");
    assert!(
        text.contains("update: cargo install hostler --locked"),
        "{text}"
    );

    let request = server.join().unwrap();
    let mut lines: Vec<&str> = request.trim_end().split("\r\n").collect();
    assert_eq!(lines.remove(0), "GET /ho/st/hostler HTTP/1.1");
    lines.sort_unstable();
    let host = format!("Host: 127.0.0.1:{port}");
    assert_eq!(
        lines,
        ["Accept: */*", host.as_str(), "User-Agent: hostler"],
        "{request:?}"
    );
}

/// Any other test URL is refused with no request.
#[cfg(debug_assertions)]
#[test]
fn another_test_url_is_refused() {
    let home = Home::new();
    start_with_index(&home, "https://index.crates.io/ho/st/hostler");
    let status = check_now(&home);
    assert_eq!(
        status.error.as_deref(),
        Some("HOSTLER_TEST_UPDATE_INDEX_URL must be file:// or http://127.0.0.1:")
    );
    assert_eq!(status.latest, None);
}
