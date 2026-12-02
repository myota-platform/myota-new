//! The OSM PBF adapter against real bytes, with no database and no tooling.
//!
//! `tests/fixtures/named_nodes.osm.pbf` is committed together with the `.osm` it is built from;
//! `tools/check_pbf_fixture.py` (in `make checks-static`) fails when the two describe different
//! data. These tests read the bytes with `include_bytes!`, so they run on every machine that can
//! run `cargo test` — no `osmium`, no PostGIS, no skip.
//!
//! ## Why this file exists
//!
//! X17 implemented the format and said the mapping was reasoned about rather than exercised.
//! A PBF import is the one format where "it read 200 000 places" and "it read nothing" look
//! identical from the console — the run's counts are the only report — so a mapping bug would
//! show as zero features with no error. These are the three properties that bug would break:
//!
//!   * a node with tags becomes a feature whose properties are exactly those tags;
//!   * an unnamed node is skipped, and a way is skipped, rather than becoming something;
//!   * the feature id is `node/<id>`, which is what makes a re-import match the same OSM object.
//!
//! The ceiling is tested inside the module, where the limit is a parameter
//! (`read_all(reader, limit)`): it cannot be reached through `features()` without a file nobody
//! would commit.

use std::io::Cursor;

use myota_geodata::adapters::osm_pbf;
use serde_json::Value;

/// The committed fixture. `include_bytes!` rather than a path at run time: a fixture located by
/// a relative path breaks when the test binary runs from a different working directory, and the
/// failure then looks like a broken adapter.
const FIXTURE: &[u8] = include_bytes!("fixtures/named_nodes.osm.pbf");

fn read_fixture() -> Vec<Value> {
    let features: Vec<Value> = osm_pbf::features(Box::new(Cursor::new(FIXTURE)))
        .map(|result| {
            let bytes = result.expect("the committed fixture must decode");
            serde_json::from_slice(&bytes).expect("a feature is JSON by construction")
        })
        .collect();
    features
}

fn property<'a>(feature: &'a Value, key: &str) -> Option<&'a str> {
    feature.get("properties")?.get(key)?.as_str()
}

#[test]
fn named_nodes_become_features_and_unnamed_nodes_do_not() {
    let features = read_fixture();
    let names: Vec<&str> = features
        .iter()
        .filter_map(|f| property(f, "name"))
        .collect();
    assert_eq!(
        names,
        ["Pico Naranco", "Embalse de Trasona"],
        "the fixture has three nodes and one way: two nodes are named, and only they are places"
    );
}

#[test]
fn every_tag_arrives_as_a_property() {
    let features = read_fixture();
    let peak = features
        .iter()
        .find(|f| property(f, "name") == Some("Pico Naranco"))
        .expect("the peak");

    // The tags as the fixture spells them. `natural` and `ele` are not interpreted: mapping
    // `natural=peak` to a programme's `summit` is a policy decision per programme, so the adapter
    // carries the vocabulary through and the reviewer classifies.
    assert_eq!(property(peak, "natural"), Some("peak"));
    assert_eq!(property(peak, "ele"), Some("642"));

    let reservoir = features
        .iter()
        .find(|f| property(f, "name") == Some("Embalse de Trasona"))
        .expect("the reservoir");
    assert_eq!(property(reservoir, "natural"), Some("water"));
    assert_eq!(property(reservoir, "water"), Some("reservoir"));
}

#[test]
fn a_feature_is_a_point_at_the_nodes_coordinates() {
    let features = read_fixture();
    let peak = features
        .iter()
        .find(|f| property(f, "name") == Some("Pico Naranco"))
        .expect("the peak");

    let geometry = peak.get("geometry").expect("geometry");
    assert_eq!(geometry["type"], "Point");
    let coordinates = geometry["coordinates"].as_array().expect("coordinates");
    // GeoJSON order: longitude first. Getting this backwards puts Asturias in the Indian Ocean,
    // which is a bug that looks like a rendering problem.
    assert!(
        coordinates[0].as_f64().unwrap() < 0.0,
        "longitude is negative in Asturias"
    );
    assert!((coordinates[0].as_f64().unwrap() - -5.855).abs() < 1e-9);
    assert!((coordinates[1].as_f64().unwrap() - 43.383).abs() < 1e-9);
}

#[test]
fn the_feature_id_is_the_osm_object_so_a_reimport_matches_it() {
    let features = read_fixture();
    let ids: Vec<&str> = features
        .iter()
        .filter_map(|f| f.get("id").and_then(Value::as_str))
        .collect();
    assert_eq!(
        ids,
        ["node/1001", "node/1002"],
        "a re-import must match the same OSM object, which a random or positional id cannot"
    );
}

#[test]
fn a_file_that_is_not_a_pbf_is_refused_by_name() {
    let bytes = b"this is not a protobuf, it is a sentence".to_vec();
    let results: Vec<_> = osm_pbf::features(Box::new(Cursor::new(bytes))).collect();
    assert_eq!(results.len(), 1, "one error, not zero features");
    let message = format!("{}", results[0].as_ref().expect_err("an error"));
    assert!(
        message.to_lowercase().contains("pbf block is unreadable")
            || message.to_lowercase().contains("malformed"),
        "the refusal must name the problem, got: {message}"
    );
}
