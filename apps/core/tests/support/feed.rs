// Each test binary compiles this module separately; a helper one suite does not use is dead
// code in that binary.
#![allow(dead_code)]

//! A stand-in for `geodata`'s event feed: `/internal/events` and `/internal/events/ack`.
//!
//! ## Why a fake server rather than a mocked client
//!
//! The consumer's contract is a **conversation**: a cursor in the query, a page of events in the
//! body, a position posted back. Mocking the call site would assert that the puller calls the
//! functions it calls; a socket asserts that the URL it builds is the one a producer serves, and
//! that the body it parses is the shape the producer sends.
//!
//! What it does not check: signatures. The token is minted by the real `TokenService` and the
//! fake records it, so a test can assert a token was presented without re-deriving Ed25519.
//!
//! Hand-written HTTP for the same reason as `support/s3.rs`: this crate's `axum` dependency
//! carries only the `json` feature, and a server feature exists for tests alone.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

/// An event the fake will serve.
#[derive(Debug, Clone)]
pub struct ServedEvent {
    /// Its seq, which is the cursor.
    pub seq: i64,
    /// Its id, which becomes the job id.
    pub id: uuid::Uuid,
    /// Its type.
    pub event_type: String,
    /// Its subject.
    pub subject: String,
    /// Its `data`.
    pub data: serde_json::Value,
}

/// One request the fake received, so a test can assert what was asked.
#[derive(Debug, Clone, Default)]
pub struct Received {
    /// The `after` cursor of each `/internal/events` request.
    pub cursors: Vec<i64>,
    /// The `types` parameter of each request.
    pub types: Vec<String>,
    /// The `authorization` header of each request.
    pub tokens: Vec<String>,
    /// The `seq` posted to `/internal/events/ack`.
    pub acks: Vec<i64>,
}

/// A fake feed server, shared with the tests that drive it.
#[derive(Clone)]
pub struct FakeFeed {
    /// The base URL, for `CORE_GEODATA_URL`.
    pub url: String,
    events: Arc<Mutex<Vec<ServedEvent>>>,
    received: Arc<Mutex<Received>>,
}

impl FakeFeed {
    /// Starts serving on a loopback port until the process ends.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("the bound address");
        let events: Arc<Mutex<Vec<ServedEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let received: Arc<Mutex<Received>> = Arc::new(Mutex::new(Received::default()));
        let shared_events = Arc::clone(&events);
        let shared_received = Arc::clone(&received);

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let events = Arc::clone(&shared_events);
                let received = Arc::clone(&shared_received);
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0_u8; 8192];
                    let header_end = loop {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        if let Some(position) = find(&buffer, b"\r\n\r\n") {
                            break position + 4;
                        }
                    };

                    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                    let mut lines = head.split("\r\n");
                    let request_line = lines.next().unwrap_or_default().to_string();
                    let mut parts = request_line.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_string();
                    let target = parts.next().unwrap_or_default().to_string();

                    let mut content_length = 0_usize;
                    let mut authorization = String::new();
                    for line in lines {
                        let lower = line.to_ascii_lowercase();
                        if let Some(value) = lower.strip_prefix("content-length:") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                        if lower.starts_with("authorization:") {
                            authorization = line["authorization:".len()..].trim().to_string();
                        }
                    }

                    let mut body = buffer[header_end..].to_vec();
                    while body.len() < content_length {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            break;
                        }
                        body.extend_from_slice(&chunk[..read]);
                    }

                    let path = target.split('?').next().unwrap_or_default().to_string();
                    let query = target
                        .split_once('?')
                        .map(|(_, query)| query.to_string())
                        .unwrap_or_default();

                    let response = if method == "POST" && path == "/internal/events/ack" {
                        if let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&body) {
                            if let Some(seq) = parsed.get("seq").and_then(serde_json::Value::as_i64)
                            {
                                received.lock().expect("the record").acks.push(seq);
                            }
                        }
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_string()
                    } else if method == "GET" && path == "/internal/events" {
                        let parameter = |name: &str| -> Option<String> {
                            query.split('&').find_map(|pair| {
                                let (key, value) = pair.split_once('=')?;
                                (key == name).then(|| value.to_string())
                            })
                        };
                        let after: i64 = parameter("after")
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(0);
                        let limit: usize = parameter("limit")
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(100);
                        let types = parameter("types").unwrap_or_default();

                        {
                            let mut record = received.lock().expect("the record");
                            record.cursors.push(after);
                            record.types.push(types.clone());
                            record.tokens.push(authorization.clone());
                        }

                        let wanted: Vec<&str> = types
                            .split(',')
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .collect();
                        let page: Vec<serde_json::Value> = events
                            .lock()
                            .expect("the events")
                            .iter()
                            .filter(|event| event.seq > after)
                            .filter(|event| {
                                wanted.is_empty() || wanted.contains(&event.event_type.as_str())
                            })
                            .take(limit)
                            .map(|event| {
                                serde_json::json!({
                                    "seq": event.seq,
                                    "id": event.id,
                                    "type": event.event_type,
                                    "subject": event.subject,
                                    "time": "2026-12-01T10:00:00Z",
                                    "data": event.data,
                                })
                            })
                            .collect();
                        let next = page
                            .last()
                            .and_then(|event| event["seq"].as_i64())
                            .unwrap_or(after);
                        let body = serde_json::json!({
                            "events": page,
                            "nextSeq": next,
                            "more": false,
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                    };

                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                });
            }
        });

        Self {
            url: format!("http://{address}"),
            events,
            received,
        }
    }

    /// Adds an event the feed will serve, in seq order.
    pub fn publish(&self, event: ServedEvent) {
        let mut events = self.events.lock().expect("the events");
        events.push(event);
        events.sort_by_key(|event| event.seq);
    }

    /// What the puller asked for.
    pub fn received(&self) -> Received {
        self.received.lock().expect("the record").clone()
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
