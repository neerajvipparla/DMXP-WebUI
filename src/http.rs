//! The web server.
//!
//! Any website open in the user's browser can send requests to localhost, so every request is
//! checked before it is answered. There is no login.

use std::io::{self, Read};
use std::net::{SocketAddr, TcpListener};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tiny_http::{Header, Method, Request, Response};

use crate::api::{Refusal, Source};

/// Largest body of a `POST`.
const MAX_BODY: usize = 1024;

const INDEX_HTML: &str = include_str!("../web/index.html");
const APP_CSS: &str = include_str!("../web/app.css");
const APP_JS: &str = include_str!("../web/app.js");

const JSON: &str = "application/json";

/// Sent with every answer. There are deliberately no CORS headers.
const HEADERS: [(&str, &str); 6] = [
    // The files change with the binary, so they aren't to be kept either.
    ("Cache-Control", "no-store"),
    (
        "Content-Security-Policy",
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'",
    ),
    ("X-Content-Type-Options", "nosniff"),
    ("Referrer-Policy", "no-referrer"),
    ("X-Frame-Options", "DENY"),
    ("Cross-Origin-Resource-Policy", "same-origin"),
];

pub struct Server {
    listener: TcpListener,
    http: tiny_http::Server,
    address: SocketAddr,
    source: Arc<dyn Source>,
}

impl Server {
    /// Port 0 picks a free port.
    pub fn bind(address: SocketAddr, source: Arc<dyn Source>) -> io::Result<Self> {
        // Only the two addresses that the `Host` check accepts.
        let ip = address.ip();
        if ip != std::net::Ipv4Addr::LOCALHOST && ip != std::net::Ipv6Addr::LOCALHOST {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "won't listen on {address}: there is no login, and a DMXP region is only \
                     readable by its own user. Use 127.0.0.1 or [::1]; from another machine, run \
                     `ssh -L 7780:localhost:7780 host`"
                ),
            ));
        }
        let listener = TcpListener::bind(address)?;
        let address = listener.local_addr()?;
        let http = accept_from(&listener)?;
        Ok(Self {
            listener,
            http,
            address,
            source,
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Serves until the process ends.
    pub fn run(mut self) -> io::Result<()> {
        loop {
            let request = match self.http.recv() {
                Ok(request) => request,
                // tiny_http stops accepting for good after an error, such as too many open files,
                // which any client can cause. Start again on the same socket.
                Err(error) => {
                    eprintln!("dmxp-webui: couldn't accept a connection: {error}");
                    thread::sleep(Duration::from_secs(1));
                    if let Ok(http) = accept_from(&self.listener) {
                        self.http = http;
                    }
                    continue;
                }
            };
            let source = self.source.clone();
            // One thread each, not a pool: tiny_http reads and writes the socket on the thread
            // that answers, so a slow client would hold a pool's worker and soon all of them.
            let spawned = thread::Builder::new().spawn(move || serve(request, &*source));
            if let Err(error) = spawned {
                eprintln!("dmxp-webui: couldn't answer a request: {error}");
            }
        }
    }
}

fn accept_from(listener: &TcpListener) -> io::Result<tiny_http::Server> {
    tiny_http::Server::from_listener(listener.try_clone()?, None).map_err(io::Error::other)
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    /// For a 405: the method that would work.
    allow: Option<&'static str>,
}

impl Reply {
    fn file(content_type: &'static str, text: &str) -> Self {
        Self {
            status: 200,
            content_type,
            body: text.into(),
            allow: None,
        }
    }

    fn json(value: &impl Serialize) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => Self {
                status: 200,
                content_type: JSON,
                body,
                allow: None,
            },
            Err(_) => Self::error(500, "couldn't write the answer"),
        }
    }

    fn error(status: u16, message: &str) -> Self {
        Self {
            status,
            content_type: JSON,
            body: serde_json::json!({ "error": message })
                .to_string()
                .into_bytes(),
            allow: None,
        }
    }
}

impl From<Refusal> for Reply {
    fn from(refusal: Refusal) -> Self {
        let (status, message) = match refusal {
            Refusal::NotFound(message) => (404, message),
            Refusal::NotAllowed(message) => (403, message),
            Refusal::Invalid(message) => (400, message),
            Refusal::Conflict(message) => (409, message),
            Refusal::Unavailable(message) => (503, message),
        };
        Self::error(status, &message)
    }
}

fn answered<T: Serialize>(result: Result<T, Refusal>) -> Reply {
    match result {
        Ok(value) => Reply::json(&value),
        Err(refusal) => refusal.into(),
    }
}

fn serve(mut request: Request, source: &dyn Source) {
    let reply = panic::catch_unwind(AssertUnwindSafe(|| route(&mut request, source)))
        .unwrap_or_else(|_| Reply::error(500, "something went wrong in the WebUI"));

    let mut response = Response::from_data(reply.body)
        .with_status_code(reply.status)
        // Always send a length rather than chunks.
        .with_chunked_threshold(usize::MAX);
    let headers = HEADERS
        .into_iter()
        .chain([("Content-Type", reply.content_type)])
        .chain(reply.allow.map(|method| ("Allow", method)));
    for (name, value) in headers {
        // Both are constants of ours, so this can't fail.
        if let Ok(header) = Header::from_bytes(name, value) {
            response.add_header(header);
        }
    }
    // An error here means that the client has gone.
    let _ = request.respond(response);
}

#[derive(Clone, Copy)]
enum Route {
    File(&'static str, &'static str),
    State,
    History(u32),
    Next(u32),
    Grow(u32),
}

fn route(request: &mut Request, source: &dyn Source) -> Reply {
    // First of all: a website that points its own name at 127.0.0.1 (DNS rebinding) still sends
    // that name as `Host`.
    let host = match header(request, "Host") {
        Ok(Some(host)) if is_local_host(host) => host.to_owned(),
        _ => return Reply::error(403, "the Host header doesn't name this machine"),
    };

    let route = match find(request.url()) {
        Ok(route) => route,
        Err(reply) => return reply,
    };
    let (method, allowed) = match route {
        Route::Grow(_) => (Method::Post, "POST"),
        _ => (Method::Get, "GET"),
    };
    if *request.method() != method {
        let mut reply = Reply::error(405, "that method doesn't work here");
        reply.allow = Some(allowed);
        return reply;
    }

    match route {
        Route::File(content_type, text) => Reply::file(content_type, text),
        Route::State => Reply::json(&*source.state()),
        Route::History(channel) => answered(source.history(channel)),
        Route::Next(channel) => answered(source.next_message(channel)),
        Route::Grow(channel) => match read_capacity(request, &host) {
            Ok(capacity) => answered(source.grow(channel, capacity)),
            Err(reply) => reply,
        },
    }
}

fn find(path: &str) -> Result<Route, Reply> {
    let route = match path {
        "/" => Route::File("text/html; charset=utf-8", INDEX_HTML),
        "/app.css" => Route::File("text/css; charset=utf-8", APP_CSS),
        "/app.js" => Route::File("text/javascript; charset=utf-8", APP_JS),
        "/api/state" => Route::State,
        _ => {
            let unknown = || Reply::error(404, "there is nothing here");
            let (id, what) = path
                .strip_prefix("/api/channels/")
                .and_then(|rest| rest.split_once('/'))
                .ok_or_else(unknown)?;
            let route: fn(u32) -> Route = match what {
                "history" => Route::History,
                "next" => Route::Next,
                "grow" => Route::Grow,
                _ => return Err(unknown()),
            };
            route(channel_id(id).ok_or_else(|| Reply::error(400, "that isn't a channel number"))?)
        }
    };
    Ok(route)
}

/// Digits only, with one way to write each number: no sign and no leading zero.
fn channel_id(text: &str) -> Option<u32> {
    let id: u32 = text.parse().ok()?;
    (id.to_string() == text).then_some(id)
}

/// The value of a header that may be there once. `Err` if it is repeated.
fn header<'a>(request: &'a Request, name: &'static str) -> Result<Option<&'a str>, ()> {
    let mut values = request
        .headers()
        .iter()
        .filter(|header| header.field.equiv(name))
        .map(|header| header.value.as_str());
    let first = values.next();
    match values.next() {
        None => Ok(first),
        Some(_) => Err(()),
    }
}

/// `localhost`, `127.0.0.1` or `[::1]`, with or without a port. The whole value has to match.
fn is_local_host(host: &str) -> bool {
    let (name_is_local, port) = if let Some(rest) = host.strip_prefix("[::1]") {
        (true, rest)
    } else {
        let (name, port) = host.split_at(host.find(':').unwrap_or(host.len()));
        let local = name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1";
        (local, port)
    };
    name_is_local
        && (port.is_empty()
            || port.strip_prefix(':').is_some_and(|digits| {
                digits.bytes().all(|b| b.is_ascii_digit()) && digits.parse::<u16>().is_ok()
            }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Growth {
    capacity: u64,
}

/// Check that a `POST` comes from our own page, then read it.
fn read_capacity(request: &mut Request, host: &str) -> Result<u64, Reply> {
    // A page of another origin can't add a header of its own without asking first (CORS), and
    // nothing here says yes.
    if header(request, "X-DMXP-WebUI") != Ok(Some("1")) {
        return Err(Reply::error(403, "the header X-DMXP-WebUI: 1 is missing"));
    }
    let own = format!("http://{host}");
    match header(request, "Origin") {
        Ok(None) => {}
        Ok(Some(origin)) if origin.eq_ignore_ascii_case(&own) => {}
        _ => return Err(Reply::error(403, "the request comes from another site")),
    }
    let is_json = matches!(header(request, "Content-Type"), Ok(Some(value))
        if value.split(';').next().is_some_and(|kind| kind.trim().eq_ignore_ascii_case(JSON)));
    if !is_json {
        return Err(Reply::error(400, "the body has to be application/json"));
    }

    // Without a length we'd have to read an unknown amount, so chunks aren't taken.
    if header(request, "Transfer-Encoding") != Ok(None) {
        return Err(Reply::error(400, "send the body with a Content-Length"));
    }
    if request
        .body_length()
        .is_some_and(|length| length > MAX_BODY)
    {
        return Err(Reply::error(413, "the body is too large"));
    }
    let mut body = Vec::new();
    request
        .as_reader()
        .take(MAX_BODY as u64)
        .read_to_end(&mut body)
        .map_err(|_| Reply::error(400, "couldn't read the body"))?;
    serde_json::from_slice::<Growth>(&body)
        .map(|growth| growth.capacity)
        .map_err(|_| Reply::error(400, r#"expected a body like {"capacity": 4096}"#))
}
