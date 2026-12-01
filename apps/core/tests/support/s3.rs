// Each test binary compiles this module separately; a helper one suite does not use is dead
// code in that binary. Allowing it here is honest rather than trimming the harness to
// whatever the smallest suite needs.
#![allow(dead_code)]

//! A stand-in for Silo: the four calls the evidence flow makes, over real HTTP.
//!
//! ## Why a fake server and not a mocked client
//!
//! The properties this file exists to test are properties of the conversation: a presigned
//! URL that a browser can `PUT` to, a `HEAD` that reports what actually landed, a media type
//! that has to survive storage. Mocking the Rust call site would assert that the handler
//! calls the functions it calls; a socket asserts that the URL it minted works.
//!
//! ## What it does not check
//!
//! Signatures. The SigV4 implementation has its own test against AWS's published example
//! (`myota-storage`), and re-deriving a signature here would be a second implementation
//! disagreeing with the first. The fake accepts any request and records it.
//!
//! Hand-written HTTP rather than `axum::serve`: this crate's `axum` dependency carries only
//! the `json` feature, and adding a server feature to the library to satisfy a test would put
//! a test-only concern in the shipped binary.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

/// An object as the fake stored it.
#[derive(Debug, Clone)]
pub struct StoredObject {
    /// The bytes.
    pub bytes: Vec<u8>,
    /// What the `PUT` declared.
    pub content_type: String,
}

/// A fake S3 endpoint, shared with the tests that use it.
#[derive(Clone)]
pub struct FakeS3 {
    /// The base URL, for `CORE_S3_ENDPOINT`.
    pub url: String,
    objects: Arc<Mutex<HashMap<String, StoredObject>>>,
}

impl FakeS3 {
    /// Starts serving on a loopback port until the process ends.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("the bound address");
        let objects: Arc<Mutex<HashMap<String, StoredObject>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let shared = Arc::clone(&objects);

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let objects = Arc::clone(&shared);
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0_u8; 8192];

                    // Headers first, until the blank line.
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
                    let mut content_type = String::new();
                    for line in lines {
                        let lower = line.to_ascii_lowercase();
                        if let Some(value) = lower.strip_prefix("content-length:") {
                            content_length = value.trim().parse().unwrap_or(0);
                        }
                        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-type:")
                        {
                            // Take the value from the original line, not the lowercased one.
                            let _ = value;
                        }
                        if lower.starts_with("content-type:") {
                            content_type = line["content-type:".len()..].trim().to_string();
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

                    // The path without the query string is the object key.
                    let path = target.split('?').next().unwrap_or_default().to_string();

                    let response = match method.as_str() {
                        "PUT" => {
                            objects.lock().expect("the object map").insert(
                                path.clone(),
                                StoredObject {
                                    bytes: body,
                                    content_type: content_type.clone(),
                                },
                            );
                            format!(
                                "HTTP/1.1 200 OK\r\nETag: \"etag-{}\"\r\nContent-Length: 0\r\n\r\n",
                                path.len()
                            )
                        }
                        "HEAD" => {
                            let map = objects.lock().expect("the object map");
                            match map.get(&path) {
                                Some(object) => format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nETag: \"etag-{}\"\r\n\r\n",
                                    object.content_type,
                                    object.bytes.len(),
                                    path.len()
                                ),
                                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into(),
                            }
                        }
                        "GET" => {
                            // The guard is dropped before the await: a blocking mutex held
                            // across one is how a future stops being `Send`.
                            let found = objects.lock().expect("the object map").get(&path).cloned();
                            match found {
                                Some(object) => {
                                    let mut head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
                                        object.content_type,
                                        object.bytes.len()
                                    )
                                    .into_bytes();
                                    head.extend_from_slice(&object.bytes);
                                    let _ = socket.write_all(&head).await;
                                    let _ = socket.flush().await;
                                    return;
                                }
                                None => {
                                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into()
                                }
                            }
                        }
                        "DELETE" => {
                            objects.lock().expect("the object map").remove(&path);
                            "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".into()
                        }
                        _ => "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n".into(),
                    };

                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                });
            }
        });

        Self {
            url: format!("http://{address}"),
            objects,
        }
    }

    /// The object at `key`, with the `/bucket/` prefix stripped for convenience.
    pub fn object(&self, bucket: &str, key: &str) -> Option<StoredObject> {
        self.objects
            .lock()
            .expect("the object map")
            .get(&format!("/{bucket}/{key}"))
            .cloned()
    }

    /// Every key currently stored under a bucket.
    pub fn keys(&self, bucket: &str) -> Vec<String> {
        self.objects
            .lock()
            .expect("the object map")
            .keys()
            .filter_map(|path| {
                path.strip_prefix(&format!("/{bucket}/"))
                    .map(str::to_string)
            })
            .collect()
    }

    /// Writes an object directly, for a test that needs one to exist without an upload.
    pub fn put(&self, bucket: &str, key: &str, bytes: Vec<u8>, content_type: &str) {
        self.objects.lock().expect("the object map").insert(
            format!("/{bucket}/{key}"),
            StoredObject {
                bytes,
                content_type: content_type.to_string(),
            },
        );
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
