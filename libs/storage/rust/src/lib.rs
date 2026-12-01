//! SigV4 signing and the S3 calls a service needs to presign a URL.
//!
//! ## Why this is a crate
//!
//! The signer existed inside `geodata`, which presigns import uploads. A second service
//! needs to presign evidence uploads (`core`, for callsign evidence), and the two honest
//! choices were one crate or two copies of a security-sensitive signer. A copy is the wrong
//! one: `sigv4.rs` carries the test that reproduces AWS's published example byte for byte,
//! and the copy that drifts is the one nobody re-verifies against it.
//!
//! ## Why it is hand-written and not an SDK
//!
//! The whole surface is six calls and one algorithm. An SDK for it would be fifteen crates,
//! a credential-provider chain neither service uses, and a second copy of the SigV4 rules.
//! What is used instead is [`sigv4`] for the signature and `reqwest` for the transport, so
//! the only thing that can be wrong is the thing with a test.
//!
//! ## The two hosts
//!
//! Reads and multipart calls use the **in-cluster** endpoint: the bytes stay on the cluster
//! network. Presigned URLs use the **public** endpoint, because a signature covers the
//! `Host` it was minted for and a browser cannot resolve a `*.svc.cluster.local` name.
//! Getting this backwards fails as `403 SignatureDoesNotMatch`, which names nothing — see
//! `docs/architecture/object-storage.md`.
//!
//! ## Bytes never pass through the API
//!
//! The API mints a URL and the client uploads to storage directly. The one exception is
//! completion, which streams the assembled object back through a SHA-256 to verify the
//! checksum the client declared: a checksum nobody verified is a comment.

pub mod client;
pub mod sigv4;

pub use client::{Client, CompletedPart, Settings, StorageError};
