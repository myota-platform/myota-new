//! The format adapters, end to end: upload → run → candidates.
//!
//! One test per format, each uploading real bytes through the real three-step flow and running the
//! real worker. What they assert is the property that matters: a file in that format produces the
//! candidates its features describe, and a malformed feature becomes an `import_error` with a
//! position rather than failing the whole run.
//!
//! **They need a database.** See `tests/support/mod.rs`.

mod support;

use axum::http::StatusCode;
use serde_json::{json, Value};
use support::{sha256_hex, Harness};
use uuid::Uuid;

async fn upload(
    harness: &Harness,
    token: &str,
    source_id: Uuid,
    bytes: &[u8],
    format: &str,
) -> Uuid {
    let (status, _, session) = harness
        .send(
            "POST",
            "/v1/imports/uploads",
            Some(json!({
                "sourceId": source_id,
                "filename": format!("fixture.{format}"),
                "sizeBytes": bytes.len(),
                "checksumSha256": sha256_hex(bytes),
                "format": format,
            })),
            Some(token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{session}");
    let upload_url = session["parts"][0]["uploadUrl"]
        .as_str()
        .expect("a presigned part URL")
        .to_string();

    let response = reqwest::Client::new()
        .put(&upload_url)
        .body(bytes.to_vec())
        .send()
        .await
        .expect("uploading the part");
    assert!(response.status().is_success());
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .expect("an ETag")
        .to_string();

    let (status, _, completed) = harness
        .send(
            "POST",
            &format!(
                "/v1/imports/uploads/{}/complete",
                session["id"].as_str().unwrap()
            ),
            Some(json!({ "parts": [{ "partNumber": 1, "etag": etag }] })),
            Some(token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    Uuid::parse_str(completed["snapshotId"].as_str().expect("a snapshot")).unwrap()
}

/// Uploads, starts a run and drains the worker. Returns `(run id, candidate count, error count)`.
async fn import(
    harness: &Harness,
    token: &str,
    source_id: Uuid,
    programme: Uuid,
    bytes: &[u8],
    format: &str,
) -> (Uuid, usize, usize) {
    let snapshot = upload(harness, token, source_id, bytes, format).await;
    let (status, _, run) = harness
        .send(
            "POST",
            "/v1/imports",
            Some(json!({
                "sourceId": source_id,
                "programmeId": programme,
                "snapshotId": snapshot,
            })),
            Some(token),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{run}");
    let run_id = Uuid::parse_str(run["id"].as_str().expect("a run id")).unwrap();

    // A failing job is retried before it is dead-lettered, and only then does the run become
    // `failed`; the loop drains past the retries rather than stopping at the first failure.
    let worker = harness.worker();
    for _ in 0..40 {
        if !worker.run_once().await {
            break;
        }
    }

    let (_, _, candidates) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/candidates"),
            None,
            Some(token),
        )
        .await;
    let (_, _, errors) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/errors"),
            None,
            Some(token),
        )
        .await;
    (
        run_id,
        candidates["items"].as_array().map(Vec::len).unwrap_or(0),
        errors["items"].as_array().map(Vec::len).unwrap_or(0),
    )
}

async fn run_status(harness: &Harness, token: &str, run_id: Uuid) -> Value {
    let (_, _, run) = harness
        .send("GET", &format!("/v1/imports/{run_id}"), None, Some(token))
        .await;
    run
}

const KML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<kml xmlns="http://www.opengis.net/kml/2.2">
  <Document>
    <Placemark>
      <name>Pico Urriellu</name>
      <ExtendedData><Data name="category"><value>summit</value></Data></ExtendedData>
      <Point><coordinates>-4.8556, 43.1897, 2519</coordinates></Point>
    </Placemark>
    <Placemark>
      <name>Collado</name>
      <LineString><coordinates>-4.86,43.19 -4.85,43.20</coordinates></LineString>
    </Placemark>
    <Placemark>
      <name>Sin geometría</name>
    </Placemark>
  </Document>
</kml>
"#;

const GPX: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx version="1.1" creator="test" xmlns="http://www.topografix.com/GPX/1/1">
  <wpt lat="43.1897" lon="-4.8556"><name>Pico Urriellu</name></wpt>
  <trk><name>Ruta</name><trkseg>
    <trkpt lat="43.19" lon="-4.86"/><trkpt lat="43.20" lon="-4.85"/>
  </trkseg></trk>
</gpx>
"#;

const CSV: &str = "name,category,wkt\nPico Urriellu,summit,\"POINT(-4.8556 43.1897)\"\nMal,summit,POINT(500000 4100000)\n";

#[tokio::test]
async fn a_kml_file_becomes_candidates_and_refuses_a_placemark_without_geometry() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source_with_category("kml", Some("summit")).await;
    let (run_id, candidates, errors) = import(
        &harness,
        &admin.token,
        source,
        Uuid::new_v4(),
        KML.as_bytes(),
        "kml",
    )
    .await;

    assert_eq!(candidates, 3, "three placemarks, all counted");
    // Two refusals, both correct: the placemark with no geometry, and the `LineString` under a
    // `summit` category whose policy is a point.
    assert_eq!(errors, 2);
    let run = run_status(&harness, &admin.token, run_id).await;
    assert_eq!(run["status"], "review", "{run}");
}

#[tokio::test]
async fn a_gpx_file_becomes_a_waypoint_and_a_track() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source_with_category("gpx", Some("summit")).await;
    let (run_id, candidates, errors) = import(
        &harness,
        &admin.token,
        source,
        Uuid::new_v4(),
        GPX.as_bytes(),
        "gpx",
    )
    .await;

    assert_eq!(candidates, 2, "one waypoint and one track, both counted");
    // The track is a `LineString` and the programme accepts `summit`, whose policy is a point —
    // so the refusal is the programme's rule doing its job, not the adapter's failure.
    assert_eq!(
        errors, 1,
        "the track's line is refused by the category's geometry policy"
    );
    let run = run_status(&harness, &admin.token, run_id).await;
    assert_eq!(run["status"], "review", "{run}");
}

/// The committed PBF and the `.osm` it is built from (`tools/check_pbf_fixture.py` proves they
/// still agree). Included at compile time: a fixture found by a relative path at run time breaks
/// when the test binary runs from elsewhere, and the failure then looks like a broken adapter.
const OSM_PBF: &[u8] = include_bytes!("fixtures/named_nodes.osm.pbf");

#[tokio::test]
async fn an_osm_pbf_file_becomes_one_candidate_per_named_node() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness
        .source_with_category("osm_pbf", Some("summit"))
        .await;
    let (run_id, candidates, errors) = import(
        &harness,
        &admin.token,
        source,
        Uuid::new_v4(),
        OSM_PBF,
        "osm_pbf",
    )
    .await;

    // The fixture holds three nodes and one way: two nodes carry a `name`, one does not, and the
    // way is skipped at the container level. Two candidates is the mapping doing all of that.
    assert_eq!(
        candidates, 2,
        "a named node is a place, an unnamed one is not, and a way is not a node"
    );
    assert_eq!(
        errors, 0,
        "the category's geometry policy is a point and both candidates are points"
    );

    let run = run_status(&harness, &admin.token, run_id).await;
    assert_eq!(run["status"], "review", "{run}");
    // The run's counts are the only report a PBF import gives: a mapping that produced nothing
    // reads exactly like a file that held nothing.
    assert_eq!(run["counts"]["total"], 2, "{run}");
    assert_eq!(run["counts"]["valid"], 2, "{run}");
}

#[tokio::test]
async fn a_csv_with_wkt_becomes_candidates_and_refuses_a_projected_row() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    // The CSV carries its own `category` column, so the source needs no default.
    let source = harness.source("csv_wkt").await;
    let (run_id, candidates, errors) = import(
        &harness,
        &admin.token,
        source,
        Uuid::new_v4(),
        CSV.as_bytes(),
        "csv_wkt",
    )
    .await;

    assert_eq!(candidates, 2, "the valid row and the refused one");
    assert_eq!(errors, 1, "a projected coordinate is refused with a reason");
    let run = run_status(&harness, &admin.token, run_id).await;
    assert_eq!(run["status"], "review", "{run}");
}

/// A shapefile zip, built at test time: the crate's writer is the only way to produce a `.shp`
/// that a reader can be trusted to read, and a committed binary fixture would be a file nobody
/// can review in a diff.
fn shapefile_zip() -> Vec<u8> {
    use shapefile::dbase::{FieldName, FieldValue, Record, TableWriterBuilder};
    use shapefile::record::Point as ShpPoint;
    use std::io::Write as _;

    let mut shp = std::io::Cursor::new(Vec::new());
    {
        let mut writer = shapefile::ShapeWriter::new(&mut shp);
        writer
            .write_shape(&ShpPoint::new(-4.8556, 43.1897))
            .expect("writing a point");
        writer
            .write_shape(&ShpPoint::new(-4.86, 43.2))
            .expect("writing a point");
    }
    let shp_bytes = shp.into_inner();

    // The attributes. A shapefile without a `.dbf` is geometry with no names, and the pipeline
    // refuses a feature with no name — which is correct, and is why the `.dbf` is part of the
    // fixture rather than an optional extra.
    let mut dbf = std::io::Cursor::new(Vec::new());
    {
        let mut writer = TableWriterBuilder::new()
            .add_character_field(FieldName::try_from("name").expect("a field name"), 40)
            .add_character_field(FieldName::try_from("category").expect("a field name"), 20)
            .build_with_dest(&mut dbf);
        for (name, category) in [("Pico Urriellu", "summit"), ("Peña", "summit")] {
            let mut record = Record::default();
            record.insert(
                "name".to_string(),
                FieldValue::Character(Some(name.to_string())),
            );
            record.insert(
                "category".to_string(),
                FieldValue::Character(Some(category.to_string())),
            );
            writer.write_record(&record).expect("writing a record");
        }
    }
    let dbf_bytes = dbf.into_inner();

    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("summits.shp", options).expect("a zip entry");
    zip.write_all(&shp_bytes).expect("writing the member");
    zip.start_file("summits.dbf", options).expect("a zip entry");
    zip.write_all(&dbf_bytes).expect("writing the member");
    zip.finish().expect("finishing the zip").into_inner()
}

#[tokio::test]
async fn a_shapefile_zip_becomes_candidates() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness
        .source_with_category("shapefile_zip", Some("summit"))
        .await;
    let bytes = shapefile_zip();
    let (run_id, candidates, errors) = import(
        &harness,
        &admin.token,
        source,
        Uuid::new_v4(),
        &bytes,
        "shapefile_zip",
    )
    .await;

    assert_eq!(candidates, 2, "one point per shape record");
    assert_eq!(errors, 0);
    let run = run_status(&harness, &admin.token, run_id).await;
    assert_eq!(run["status"], "review", "{run}");

    // The geometry is the shapefile's, decoded: a point in the Cantabrian range, with the name
    // the `.dbf` carried.
    let (_, _, candidates) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/candidates"),
            None,
            Some(&admin.token),
        )
        .await;
    let first = &candidates["items"][0];
    assert_eq!(first["name"], "Pico Urriellu", "{candidates}");
    assert_eq!(first["centroid"]["type"], "Point", "{candidates}");
    assert_eq!(first["state"], "valid", "{candidates}");
}

/// A file that is not the format its source claims is refused with the format's own reason, not
/// with a panic and not with an empty review queue.
#[tokio::test]
async fn a_file_that_is_not_the_declared_format_is_refused_by_name() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source_with_category("kml", Some("summit")).await;
    let (run_id, _, errors) = import(
        &harness,
        &admin.token,
        source,
        Uuid::new_v4(),
        b"this is not XML",
        "kml",
    )
    .await;

    // The run is not `review`, and the reason is recorded as the file's own: the job is retried
    // before the run is marked failed, so this asserts the observable state rather than racing
    // the retry schedule.
    assert!(errors >= 1, "the refusal is recorded: {errors} error(s)");
    let (_, _, recorded) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}/errors"),
            None,
            Some(&admin.token),
        )
        .await;
    let message = recorded["items"][0]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("<kml>"),
        "the refusal names the format: {message}"
    );
    let (_, _, run) = harness
        .send(
            "GET",
            &format!("/v1/imports/{run_id}"),
            None,
            Some(&admin.token),
        )
        .await;
    assert_ne!(
        run["status"], "review",
        "a broken file must not reach review: {run}"
    );
}

/// A run with no snapshot is refused for a local format, at creation, with the repair.
#[tokio::test]
async fn a_local_format_cannot_start_without_a_snapshot() {
    let Some(harness) = Harness::new().await else {
        return;
    };
    let admin = harness.admin();
    let source = harness.source("geojson").await;

    let (status, _, problem) = harness
        .send(
            "POST",
            "/v1/imports",
            Some(json!({ "sourceId": source, "programmeId": Uuid::new_v4() })),
            Some(&admin.token),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    assert!(
        problem["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("geojson"),
        "the refusal names the format: {problem}"
    );
}
