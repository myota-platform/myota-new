//! The MyOTA geodata catalogue service.
//!
//! **This service owns the `myota_geo` database.** No other service may connect to it, and
//! this service connects to no other service's database — see ADR-0001. It is the only
//! database with PostGIS.
//!
//! ## Two run modes, one codebase
//!
//! ```text
//! geodata            serve HTTP
//! geodata worker     claim import jobs and process them
//! geodata --version  print the version
//! ```
//!
//! The worker is the only CPU-bound process in the platform: it streams a source file,
//! validates geometry in PostGIS, and scores matches. Running it as its own deployment is
//! what lets one import saturate a core without making the API slow, and what lets the API
//! scale on request count while the worker scales on queue depth.
//!
//! ## Uploads never pass through this service
//!
//! The API mints a presigned URL; the bytes go from the client to Silo directly. A 1 GiB
//! file proxied through here would make the API's memory and bandwidth proportional to file
//! size rather than to request count, and adding replicas would not make one upload faster.

pub mod adapters;
pub mod auth;
pub mod catalogue;
pub mod config;
pub mod db;
pub mod geojson;
pub mod http;
pub mod imports;
pub mod problem;
pub mod processing;
pub mod programmes;
pub mod proposals;
pub mod s3;
pub mod schedules;
pub mod worker;

/// The service name, used in logs and in the status line.
///
/// It matches the image name and the Kubernetes workload prefix, so a log line names the
/// same thing that `kubectl` and the registry do.
pub const SERVICE_NAME: &str = "geodata";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_name_matches_the_image() {
        assert_eq!(SERVICE_NAME, "geodata");
    }
}
