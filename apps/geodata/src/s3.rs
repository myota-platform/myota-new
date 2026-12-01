//! The import bucket's key layout.
//!
//! The S3 client itself lives in `myota-storage` (`libs/storage/rust`), because `core` needs
//! the same signer for callsign evidence and two copies of a SigV4 implementation is one copy
//! too many. What stays here is the part that is *this* service's: where an import's bytes
//! live inside the bucket.
//!
//! A key is derived from an identifier and never from the client's filename — a filename in
//! a key brings path traversal, unicode disagreements between client and server, and personal
//! data in a URL that a proxy will log.

use uuid::Uuid;

pub use myota_storage::{Client, CompletedPart, Settings, StorageError};

/// The key an upload's bytes live at: `imports/<uploadId>/source`.
///
/// `uploadId` is the service's own `upload_session.id`, so the key is unguessable to anyone
/// who was not given the presigned URL, and stable across the parts of one upload.
#[must_use]
pub fn source_key(upload_id: Uuid) -> String {
    format!("imports/{upload_id}/source")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_derived_from_the_identifier_and_nothing_else() {
        let id = Uuid::nil();
        assert_eq!(
            source_key(id),
            "imports/00000000-0000-0000-0000-000000000000/source"
        );
    }
}
