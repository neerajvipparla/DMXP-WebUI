//! The web server, over real sockets, with a source that makes things up.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dmxp_webui::api::*;
use dmxp_webui::http::Server;
use serde_json::{json, Value};

/// Channel 1 works, 2 to 6 are refused and 7 panics.
#[derive(Default)]
struct Fake {
    grown: AtomicUsize,
}

fn refusal(channel: u32) -> Result<(), Refusal> {
    let why = format!("channel {channel} says \"no\"");
    match channel {
        1 => Ok(()),
        2 => Err(Refusal::NotFound(why)),
        3 => Err(Refusal::NotAllowed(why)),
        4 => Err(Refusal::Invalid(why)),
        5 => Err(Refusal::Conflict(why)),
        7 => panic!("a panic that the test expects"),
        _ => Err(Refusal::Unavailable(why)),
    }
}

impl Source for Fake {
    /// The example of `docs/API.md`.
    fn state(&self) -> Arc<State> {
        Arc::new(State {
            region: "trio-test".into(),
            status: Status::Ok,
            problem: None,
            read_at_ms: Some(1798650117000),
            interval_s: 15,
            changes: false,
            contents: false,
            size: 134217728,
            used: 10276044,
            channels: vec![Channel {
                id: 20,
                name: Some("metrics".into()),
                capacity: 1024,
                in_old_ring: 0,
                head: 4354,
                tail: 5205,
                sent_rate: Some(0.8),
                received_rate: Some(0.0),
                net_rate: 0.86,
                grew_by: 103,
                quiet: false,
                lost: 0,
                repaired: 0,
                corrupt: 0,
            }],
            programs: vec![Program {
                pid: 4108,
                name: Some("metrics-agent".into()),
                state: Life::Alive,
                started_ms: 1798646917000,
                sends: vec![20],
                receives: vec![],
            }],
            store: Store {
                chunk: 33554432,
                max: Some(32),
                live: 9,
                sealed: 8,
                used: 253755392,
                unread: 1,
            },
            events: vec![Event {
                at_ms: 1798649212000,
                kind: EventKind::Left,
                text: "metrics-reader left (pid 4110)".into(),
                channel: None,
            }],
        })
    }

    fn history(&self, channel: u32) -> Result<History, Refusal> {
        refusal(channel)?;
        Ok(History {
            readings: vec![(1000, 5, None, None), (16000, 7, Some(1.5), Some(0.0))],
        })
    }

    fn next_message(&self, channel: u32) -> Result<NextMessage, Refusal> {
        refusal(channel)?;
        Ok(NextMessage {
            message: Some(Peeked {
                size: 2,
                message_type: 3,
                sender_pid: 4,
                text: "hi".into(),
                is_hex: false,
                is_escaped: false,
                is_cut: false,
            }),
        })
    }

    fn grow(&self, channel: u32, capacity: u64) -> Result<Grown, Refusal> {
        refusal(channel)?;
        self.grown.fetch_add(1, Ordering::SeqCst);
        Ok(Grown { capacity })
    }
}

fn start() -> (SocketAddr, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), fake.clone()).unwrap();
    let address = server.address();
    thread::spawn(move || server.run());
    (address, fake)
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(field, _)| field.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
}

fn read_answer(reader: &mut impl BufRead, head_only: bool) -> Answer {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let status = line.split(' ').nth(1).expect("no answer").parse().unwrap();
    let mut headers = Vec::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim_end().split_once(": ") else {
            break;
        };
        headers.push((name.to_owned(), value.to_owned()));
    }
    let mut answer = Answer {
        status,
        headers,
        body: Vec::new(),
    };
    if !head_only {
        let length = answer.header("Content-Length").map_or("0", |v| v);
        answer.body = vec![0; length.parse().unwrap()];
        reader.read_exact(&mut answer.body).unwrap();
    }
    answer
}

/// Send `request` as it is.
fn send(address: SocketAddr, request: &str) -> Answer {
    let mut stream = connect(address);
    stream.write_all(request.as_bytes()).unwrap();
    read_answer(&mut BufReader::new(stream), request.starts_with("HEAD "))
}

/// A request with a good `Host`. `headers` end with CRLF each.
fn request(address: SocketAddr, method: &str, path: &str, headers: &str, body: &str) -> Answer {
    send(
        address,
        &format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n{headers}\r\n{body}"
        ),
    )
}

fn get(address: SocketAddr, path: &str) -> Answer {
    request(address, "GET", path, "", "")
}

const PAGE_HEADERS: &str = "Content-Type: application/json\r\nX-DMXP-WebUI: 1\r\n";

fn post(address: SocketAddr, path: &str, headers: &str, body: &str) -> Answer {
    let headers = format!("{headers}Content-Length: {}\r\n", body.len());
    request(address, "POST", path, &headers, body)
}

fn assert_guarded(answer: &Answer) {
    assert_eq!(answer.header("Cache-Control"), Some("no-store"));
    assert_eq!(
        answer.header("Content-Security-Policy"),
        Some(
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; \
             frame-ancestors 'none'"
        )
    );
    assert_eq!(answer.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(answer.header("Referrer-Policy"), Some("no-referrer"));
    assert_eq!(answer.header("X-Frame-Options"), Some("DENY"));
    assert_eq!(
        answer.header("Cross-Origin-Resource-Policy"),
        Some("same-origin")
    );
    assert!(answer
        .headers
        .iter()
        .all(|(name, _)| !name.to_ascii_lowercase().starts_with("access-control")));
}

fn assert_error(answer: &Answer, status: u16) {
    assert_eq!(
        answer.status,
        status,
        "{}",
        String::from_utf8_lossy(&answer.body)
    );
    assert_eq!(answer.header("Content-Type"), Some("application/json"));
    let body = answer.json();
    assert_eq!(body.as_object().unwrap().len(), 1);
    assert!(!body["error"].as_str().unwrap().is_empty());
    assert_guarded(answer);
}

#[test]
fn files() {
    let (address, _) = start();
    for (path, kind, text) in [
        (
            "/",
            "text/html; charset=utf-8",
            include_str!("../web/index.html"),
        ),
        (
            "/app.css",
            "text/css; charset=utf-8",
            include_str!("../web/app.css"),
        ),
        (
            "/app.js",
            "text/javascript; charset=utf-8",
            include_str!("../web/app.js"),
        ),
    ] {
        let answer = get(address, path);
        assert_eq!(answer.status, 200, "{path}");
        assert_eq!(answer.header("Content-Type"), Some(kind));
        assert_eq!(answer.body, text.as_bytes());
        assert_guarded(&answer);
    }
}

#[test]
fn state_is_what_the_document_shows() {
    let (address, _) = start();
    let document = include_str!("../docs/API.md");
    let example = document.split("```json").nth(1).unwrap();
    let example: Value = serde_json::from_str(example.split("```").next().unwrap()).unwrap();

    let answer = get(address, "/api/state");
    assert_eq!(answer.status, 200);
    assert_eq!(answer.header("Content-Type"), Some("application/json"));
    assert_eq!(answer.json(), example);
    assert_guarded(&answer);
}

#[test]
fn channel_routes() {
    let (address, fake) = start();
    let history = get(address, "/api/channels/1/history");
    assert_eq!(history.status, 200);
    assert_eq!(
        history.json(),
        json!({"readings": [[1000, 5, null, null], [16000, 7, 1.5, 0.0]]})
    );
    let next = get(address, "/api/channels/1/next");
    assert_eq!(next.status, 200);
    assert_eq!(
        next.json(),
        json!({"message": {"size": 2, "message_type": 3, "sender_pid": 4, "text": "hi",
                           "is_hex": false, "is_escaped": false, "is_cut": false}})
    );
    let grown = post(
        address,
        "/api/channels/1/grow",
        PAGE_HEADERS,
        r#"{"capacity": 4096}"#,
    );
    assert_eq!(grown.status, 200);
    assert_eq!(grown.json(), json!({"capacity": 4096}));
    assert_guarded(&grown);
    assert_eq!(fake.grown.load(Ordering::SeqCst), 1);
}

#[test]
fn refusals_and_panics() {
    let (address, _) = start();
    // More panics than a pool would have workers, then everything still works.
    for _ in 0..3 {
        for (channel, status) in [(2, 404), (3, 403), (4, 400), (5, 409), (6, 503), (7, 500)] {
            let path = |what| format!("/api/channels/{channel}/{what}");
            let answers = [
                get(address, &path("history")),
                get(address, &path("next")),
                post(address, &path("grow"), PAGE_HEADERS, r#"{"capacity": 8}"#),
            ];
            for answer in answers {
                assert_error(&answer, status);
                if status != 500 {
                    let why = format!("channel {channel} says \"no\"");
                    assert_eq!(answer.json()["error"], why.as_str());
                }
            }
        }
    }
    assert_eq!(get(address, "/api/state").status, 200);
}

#[test]
fn unknown_paths_ids_and_methods() {
    let (address, _) = start();
    let long = format!("/{}", "a".repeat(20_000));
    for path in [
        "/nope",
        "/index.html",
        "/api",
        "/api/state/",
        "/api/state?x=1",
        "//api/state",
        "/api/channels",
        "/api/channels/1",
        "/api/channels/1/drop",
        "/api/channels/1/history/",
        "/../Cargo.toml",
        "/%2e%2e/Cargo.toml",
        "http://evil.com/api/state",
        "*",
        long.as_str(),
    ] {
        assert_error(&get(address, path), 404);
    }
    for id in ["", "+1", "-1", "01", "x", "1.0", "%31", "4294967296"] {
        assert_error(&get(address, &format!("/api/channels/{id}/history")), 400);
    }
    for (method, path, allow) in [
        ("HEAD", "/", "GET"),
        ("HEAD", "/api/state", "GET"),
        ("POST", "/api/state", "GET"),
        ("PUT", "/app.js", "GET"),
        ("DELETE", "/api/channels/1/next", "GET"),
        ("OPTIONS", "/api/channels/1/grow", "POST"),
        ("GET", "/api/channels/1/grow", "POST"),
        ("BREW", "/", "GET"),
    ] {
        let answer = request(address, method, path, "", "");
        assert_eq!(answer.status, 405, "{method} {path}");
        assert_eq!(answer.header("Allow"), Some(allow));
        assert_guarded(&answer);
    }
}

#[test]
fn host_must_name_this_machine() {
    let (address, fake) = start();
    let with = |hosts: &str| {
        send(
            address,
            &format!("GET /api/state HTTP/1.1\r\n{hosts}Connection: close\r\n\r\n"),
        )
    };
    for host in [
        "localhost",
        "LocalHost",
        "localhost:7780",
        "127.0.0.1",
        "127.0.0.1:1",
        "[::1]",
        "[::1]:65535",
    ] {
        assert_eq!(with(&format!("Host: {host}\r\n")).status, 200, "{host}");
    }
    for host in [
        "",
        "evil.com",
        "evil.com:7780",
        "localhost.evil.com",
        "localhost.evil.com:7780",
        "127.0.0.1.evil.com",
        "evil.localhost",
        "localhost.",
        "localhost:80@evil",
        "localhost@evil.com",
        "evil.com@localhost",
        "localhost:",
        "localhost:+80",
        "localhost:65536",
        "localhost:80:80",
        "localhost, evil.com",
        "localhost evil.com",
        "127.0.0.2",
        "127.1",
        "0.0.0.0",
        "::1",
        "[::1].evil.com",
        "[::1]evil",
        "[::2]",
    ] {
        assert_error(&with(&format!("Host: {host}\r\n")), 403);
    }
    assert_error(&with(""), 403);
    assert_error(&with("Host: localhost\r\nHost: localhost\r\n"), 403);
    assert_error(&with("Host: localhost\r\nhost: evil.com\r\n"), 403);

    // It is checked before anything else.
    let elsewhere = send(address, "DELETE /nope HTTP/1.1\r\nHost: evil.com\r\n\r\n");
    assert_error(&elsewhere, 403);
    let grow = send(
        address,
        &format!(
            "POST /api/channels/1/grow HTTP/1.1\r\nHost: evil.com\r\n{PAGE_HEADERS}\
             Content-Length: 14\r\n\r\n{{\"capacity\":8}}"
        ),
    );
    assert_error(&grow, 403);
    assert_eq!(fake.grown.load(Ordering::SeqCst), 0);
}

#[test]
fn posts_must_come_from_the_page() {
    let (address, fake) = start();
    let path = "/api/channels/1/grow";
    let body = r#"{"capacity": 8}"#;
    let json = "Content-Type: application/json\r\n";
    let ours = "X-DMXP-WebUI: 1\r\n";

    let forbidden = [
        json.to_owned(),
        format!("{json}X-DMXP-WebUI: 2\r\n"),
        format!("{json}{ours}{ours}"),
        format!("{PAGE_HEADERS}Origin: null\r\n"),
        format!("{PAGE_HEADERS}Origin: http://evil.com\r\n"),
        format!("{PAGE_HEADERS}Origin: https://{address}\r\n"),
        format!("{PAGE_HEADERS}Origin: http://{address}.evil.com\r\n"),
        // Another program on this machine is another origin.
        format!("{PAGE_HEADERS}Origin: http://127.0.0.1:1\r\n"),
        format!("{PAGE_HEADERS}Origin: http://{address}\r\nOrigin: http://{address}\r\n"),
    ];
    for headers in forbidden {
        assert_error(&post(address, path, &headers, body), 403);
    }
    for kind in [
        "",
        "text/plain",
        "application/x-www-form-urlencoded",
        "application/jsonp",
    ] {
        let headers = format!("{ours}Content-Type: {kind}\r\n");
        assert_error(&post(address, path, &headers, body), 400);
    }
    assert_error(&post(address, path, ours, body), 400);
    assert_eq!(fake.grown.load(Ordering::SeqCst), 0);

    for headers in [
        format!("{PAGE_HEADERS}Origin: http://{address}\r\n"),
        format!("{ours}Content-Type: Application/JSON; charset=utf-8\r\n"),
    ] {
        assert_eq!(post(address, path, &headers, body).status, 200, "{headers}");
    }
    assert_eq!(fake.grown.load(Ordering::SeqCst), 2);
}

#[test]
fn bodies() {
    let (address, fake) = start();
    let path = "/api/channels/1/grow";
    for body in [
        "",
        "{}",
        "4096",
        "{\"capacity\": -1}",
        "{\"capacity\": \"8\"}",
        "{\"capacity\": 1.5}",
        "{\"capacity\": 8, \"more\": 1}",
        "{\"capacity\": 8, \"capacity\": 9}",
        "{\"capacity\": 8} {}",
        "{\"capacity\": 99999999999999999999}",
    ] {
        assert_error(&post(address, path, PAGE_HEADERS, body), 400);
    }
    assert_eq!(fake.grown.load(Ordering::SeqCst), 0);

    let largest = format!("{:<1024}", r#"{"capacity": 8}"#);
    assert_eq!(post(address, path, PAGE_HEADERS, &largest).status, 200);
    let larger = format!("{largest} ");
    assert_error(&post(address, path, PAGE_HEADERS, &larger), 413);

    // Refused by the declared length alone: nothing of the body is ever sent.
    let headers = format!("{PAGE_HEADERS}Content-Length: 1000000000000\r\n");
    assert_error(&request(address, "POST", path, &headers, ""), 413);

    let chunked = format!("{PAGE_HEADERS}Transfer-Encoding: chunked\r\n");
    let body = "f\r\n{\"capacity\": 8}\r\n0\r\n\r\n";
    assert_error(&request(address, "POST", path, &chunked, body), 400);
    assert_eq!(fake.grown.load(Ordering::SeqCst), 1);
}

#[test]
fn several_clients_at_once() {
    let (address, _) = start();
    let clients: Vec<_> = (0..16)
        .map(|_| {
            thread::spawn(move || {
                for _ in 0..10 {
                    assert_eq!(get(address, "/api/state").status, 200);
                }
            })
        })
        .collect();
    for client in clients {
        client.join().unwrap();
    }
}

#[test]
fn slow_clients_do_not_hold_up_others() {
    let (address, _) = start();
    let host = format!("Host: {address}\r\n");
    let stuck = [
        // Says nothing.
        String::new(),
        // Stops in the headers.
        format!("GET /api/state HTTP/1.1\r\n{host}"),
        // Stops before a small body, which tiny_http reads itself.
        format!("POST /api/channels/1/grow HTTP/1.1\r\n{host}{PAGE_HEADERS}Content-Length: 20\r\n\r\n{{"),
        // Stops before a body that we read, or that is thrown away.
        format!(
            "POST /api/channels/1/grow HTTP/1.1\r\n{host}{PAGE_HEADERS}Expect: 100-continue\r\n\
             Content-Length: 20\r\n\r\n"
        ),
        format!("GET /api/state HTTP/1.1\r\n{host}Content-Length: 100000\r\n\r\n"),
        format!(
            "POST /api/channels/1/grow HTTP/1.1\r\n{host}{PAGE_HEADERS}\
             Transfer-Encoding: chunked\r\n\r\n"
        ),
    ];
    // Several of each, so that a pool of workers would run out.
    let held: Vec<TcpStream> = stuck
        .iter()
        .cycle()
        .take(stuck.len() * 8)
        .map(|request| {
            let mut stream = connect(address);
            stream.write_all(request.as_bytes()).unwrap();
            stream
        })
        .collect();

    let started = Instant::now();
    for _ in 0..20 {
        assert_eq!(get(address, "/api/state").status, 200);
    }
    assert!(started.elapsed() < Duration::from_secs(4));
    drop(held);
}

#[test]
fn requests_on_one_connection_are_answered_in_order() {
    let (address, _) = start();
    let mut stream = connect(address);
    let one = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: {address}\r\n\r\n");
    let both = format!("{}{}", one("/api/channels/1/history"), one("/nope"));
    stream.write_all(both.as_bytes()).unwrap();
    let mut reader = BufReader::new(stream);
    assert_eq!(read_answer(&mut reader, false).status, 200);
    assert_eq!(read_answer(&mut reader, false).status, 404);
}

#[test]
fn only_loopback() {
    for address in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0", "127.0.0.2:0"] {
        let error = Server::bind(address.parse().unwrap(), Arc::new(Fake::default()))
            .err()
            .expect(address);
        assert!(error.to_string().contains("ssh -L"), "{error}");
    }
    // Not every system has IPv6.
    if std::net::TcpListener::bind("[::1]:0").is_ok() {
        let server = Server::bind("[::1]:0".parse().unwrap(), Arc::new(Fake::default())).unwrap();
        assert_ne!(server.address().port(), 0);
    }
}

#[test]
fn command_line() {
    let run = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_dmxp-webui"))
            .args(arguments)
            .output()
            .unwrap()
    };
    let help = run(&["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("--allow-contents"));
    let version = run(&["--version"]);
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("dmxp-webui "));
    let unknown = run(&["--nope"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("--nope"));
    // Fails before the region is touched.
    let names = run(&["--names", "/no/such/file"]);
    assert_eq!(names.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&names.stderr).contains("/no/such/file"));
}
