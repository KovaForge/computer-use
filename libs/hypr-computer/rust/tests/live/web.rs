//! A tiny web server for the agent's browser, on loopback only: the same
//! port on 127.0.0.1 and on 127.0.0.2, so a site limit can allow one address
//! and refuse the other. It records every request, with the address it came
//! in on and its cookie.
//!
//! - `/set/<value>` sets the cookie `hc=<value>`, kept for a day.
//! - `/redirect/<host>/<path>` redirects to `http://<host>:<port>/<path>`.
//! - Anything else is a page titled `hc live <path>`.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// One request the server got.
#[derive(Clone, Debug)]
pub struct Request {
    /// The address it came in on: `127.0.0.1` or `127.0.0.2`.
    pub host: String,
    /// Its path, query included.
    pub path: String,
    /// Its Cookie header, or "".
    pub cookie: String,
}

pub struct Web {
    port: u16,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Web {
    pub fn start() -> Web {
        let log = Arc::new(Mutex::new(Vec::new()));
        // A port free on both addresses.
        let (first, second, port) = (0..50)
            .find_map(|_| {
                let first = TcpListener::bind("127.0.0.1:0").ok()?;
                let port = first.local_addr().ok()?.port();
                let second = TcpListener::bind(("127.0.0.2", port)).ok()?;
                Some((first, second, port))
            })
            .expect("no port free on both 127.0.0.1 and 127.0.0.2");
        for (listener, host) in [(first, "127.0.0.1"), (second, "127.0.0.2")] {
            let log = log.clone();
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { return };
                    let log = log.clone();
                    thread::spawn(move || serve(stream, host, port, &log));
                }
            });
        }
        Web { port, log }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// `path` on 127.0.0.1.
    pub fn url(&self, path: &str) -> String {
        self.url_on("127.0.0.1", path)
    }

    pub fn url_on(&self, host: &str, path: &str) -> String {
        format!(
            "http://{host}:{}/{}",
            self.port,
            path.trim_start_matches('/')
        )
    }

    /// Every request so far, favicons left out.
    pub fn requests(&self) -> Vec<Request> {
        let mut all = self.log.lock().unwrap().clone();
        all.retain(|r| !r.path.starts_with("/favicon"));
        all
    }

    /// The requests for paths starting with `prefix`.
    pub fn requests_for(&self, prefix: &str) -> Vec<Request> {
        let mut all = self.requests();
        all.retain(|r| r.path.starts_with(prefix));
        all
    }
}

fn serve(stream: TcpStream, host: &str, port: u16, log: &Mutex<Vec<Request>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut stream = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
        // Through a proxy the target may be a whole URL.
        if let Some(rest) = target.strip_prefix("http://") {
            target = rest
                .find('/')
                .map_or("/".to_owned(), |i| rest[i..].to_owned());
        }
        let mut cookie = String::new();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                return;
            }
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("cookie")
            {
                cookie = value.trim().to_owned();
            }
        }
        log.lock().unwrap().push(Request {
            host: host.to_owned(),
            path: target.clone(),
            cookie,
        });
        let (status, headers, body) = answer(&target, port);
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
             Content-Length: {}\r\nCache-Control: no-store\r\n{headers}\r\n{body}",
            body.len()
        );
        if stream.write_all(reply.as_bytes()).is_err() {
            return;
        }
    }
}

fn answer(path: &str, port: u16) -> (&'static str, String, String) {
    if path.starts_with("/favicon") {
        return ("404 Not Found", String::new(), String::new());
    }
    if let Some(value) = path.strip_prefix("/set/") {
        return (
            "200 OK",
            format!("Set-Cookie: hc={value}; Path=/; Max-Age=86400\r\n"),
            page(path),
        );
    }
    if let Some(rest) = path.strip_prefix("/redirect/") {
        let (host, to) = rest.split_once('/').unwrap_or((rest, ""));
        return (
            "302 Found",
            format!("Location: http://{host}:{port}/{to}\r\n"),
            String::new(),
        );
    }
    ("200 OK", String::new(), page(path))
}

fn page(path: &str) -> String {
    format!(
        "<!doctype html><html><head><title>hc live {path}</title></head>\
         <body style=\"background:#2a6;font:40px sans-serif\"><p>hc live page {path}</p>\
         </body></html>"
    )
}
