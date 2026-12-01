//! The format adapters: eight formats in, one kind of feature out.
//!
//! ## The boundary
//!
//! Every adapter yields **GeoJSON `Feature` bytes**, which is what
//! [`crate::geojson::interpret`] already consumes. Nothing downstream — validation, conflation,
//! promotion — knows which format produced a feature, so adding a format is one module and one
//! match arm rather than a second pipeline.
//!
//! That choice has a cost worth naming: a shapefile's attributes and a KML `Placemark`'s
//! `ExtendedData` become GeoJSON `properties` with the source's own key names, so a category is
//! found by the same `category` key the GeoJSON reader looks for. An adapter that invented a
//! mapping would need a per-source mapping table, which is a bigger feature than this one.
//!
//! ## The two families
//!
//! **Files** — `geojson`, `kml`, `gpx`, `shapefile_zip`, `osm_pbf`, `csv_wkt` — are read from
//! the snapshot object, streaming, on a blocking thread. A 1 GiB file never becomes a `Value`.
//!
//! **Remote services** — `wfs_geojson`, `arcgis` — are *not* read as files. `geodata` fetches
//! them into the imports bucket first, and the snapshot is the record of what was fetched, for
//! the same reason an upload is checksummed: a run has to be reproducible and a checksum of a
//! live remote service is a checksum of nothing. The fetch is confined to
//! [`remote`], which is the one place in this service that opens an outbound connection to a
//! host an operator typed ([ADR-0027]).

pub mod arcgis;
pub mod csv_wkt;
pub mod gpx;
pub mod kml;
pub mod osm_pbf;
pub mod remote;
pub mod shapefile_zip;
pub mod wkt;

use std::io::Read;

/// Why a source could not be read.
///
/// One error type for every format, because the caller's job is the same in all of them: record
/// an `import_error` with a code and a sentence, and fail the run rather than half-read it.
#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    /// The format is in the contract and this service does not read it. Nothing should reach
    /// this after X17; it stays because a value added to the enum without an adapter must fail
    /// by name rather than fall through a match.
    #[error("{0} is not a format this service reads")]
    Unsupported(String),
    /// The bytes are not the format they claim to be, or not a shape the adapter can use.
    #[error("{0}")]
    Malformed(String),
    /// The reader failed underneath the parser.
    #[error("reading the source failed: {0}")]
    Io(String),
    /// A remote service could not be reached, or answered with something that is not a feature
    /// collection. Separate from `Malformed` because the repair is different: a network
    /// problem is retried, a malformed body is not.
    #[error("{0}")]
    Remote(String),
}

impl From<std::io::Error> for AdapterError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// One adapter's output: raw GeoJSON feature bytes, one at a time.
pub type FeatureStream = Box<dyn Iterator<Item = Result<Vec<u8>, AdapterError>>>;

/// Whether an adapter exists for a contract `format` value.
///
/// The worker asks this before it starts a run, so an unsupported value costs one refusal rather
/// than a row that reaches `review` with no candidates.
#[must_use]
pub fn is_supported(format: &str) -> bool {
    matches!(
        format,
        "geojson"
            | "wfs_geojson"
            | "arcgis"
            | "kml"
            | "gpx"
            | "shapefile_zip"
            | "osm_pbf"
            | "csv_wkt"
    )
}

/// Whether a format is fetched from a remote service rather than read from an uploaded object.
#[must_use]
pub fn is_remote(format: &str) -> bool {
    matches!(format, "wfs_geojson" | "arcgis")
}

/// Opens a format over a reader.
///
/// `format` is the contract's enum. The reader is consumed; a format that needs two members of
/// a container (`shapefile_zip`) reads them from the same reader itself.
pub fn open(format: &str, reader: Box<dyn Read + Send>) -> Result<FeatureStream, AdapterError> {
    match format {
        "geojson" | "wfs_geojson" => Ok(Box::new(geojson_stream(reader))),
        "kml" => Ok(Box::new(kml::features(reader))),
        "gpx" => Ok(Box::new(gpx::features(reader))),
        "csv_wkt" => Ok(Box::new(csv_wkt::features(reader))),
        "shapefile_zip" => Ok(Box::new(shapefile_zip::features(reader))),
        "osm_pbf" => Ok(Box::new(osm_pbf::features(reader))),
        "arcgis" => Ok(Box::new(arcgis::features(reader))),
        other => Err(AdapterError::Unsupported(other.to_string())),
    }
}

/// The GeoJSON scanner, unchanged, behind the one entry point.
///
/// The scanner's own mutation: it stops at the closing `]` of the features array, so this wrapper
/// drains the rest of the object when the features run out. Without that the checksum would cover
/// a prefix and never match the snapshot's, which is the bug the worker's comment used to record.
fn geojson_stream(
    reader: Box<dyn Read + Send>,
) -> impl Iterator<Item = Result<Vec<u8>, AdapterError>> {
    GeojsonStream {
        scanner: Some(crate::geojson::FeatureScanner::new(reader)),
    }
}

struct GeojsonStream {
    /// `Some` until the features run out, then taken so the reader can be drained.
    scanner: Option<crate::geojson::FeatureScanner<Box<dyn Read + Send>>>,
}

impl Iterator for GeojsonStream {
    type Item = Result<Vec<u8>, AdapterError>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(scanner) = self.scanner.as_mut() {
            match scanner.next() {
                Some(item) => {
                    return Some(item.map_err(|error| AdapterError::Malformed(error.to_string())))
                }
                None => {
                    // Take the scanner so its reader can be drained: the scanner owns the reader
                    // and there is no borrow to reach it through.
                    if let Some(scanner) = self.scanner.take() {
                        let mut sink = [0_u8; 8192];
                        let mut reader = scanner.into_reader();
                        loop {
                            match std::io::Read::read(&mut reader, &mut sink) {
                                Ok(0) => break,
                                Ok(_) => {}
                                Err(error) => {
                                    return Some(Err(AdapterError::Io(error.to_string())))
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    }
}

/// A GeoJSON `Feature` from a geometry and properties, which is what every non-GeoJSON adapter
/// produces.
///
/// `properties` is an object; a format with no attributes passes `{}`. An empty geometry is
/// passed through rather than dropped: `interpret` records `geometry.missing` against it, and a
/// feature the adapter silently discards is a feature nobody can report on.
pub(crate) fn feature_json(
    properties: serde_json::Value,
    geometry: serde_json::Value,
    id: Option<String>,
) -> Vec<u8> {
    let mut feature = serde_json::Map::new();
    feature.insert("type".into(), serde_json::Value::String("Feature".into()));
    if let Some(id) = id {
        feature.insert("id".into(), serde_json::Value::String(id));
    }
    feature.insert("properties".into(), properties);
    feature.insert("geometry".into(), geometry);
    serde_json::to_vec(&serde_json::Value::Object(feature)).unwrap_or_else(|_| b"{}".to_vec())
}

/// A `properties` object from key/value pairs, skipping values that are empty.
///
/// Empty strings are dropped because every format has a way to express "no value" and none of
/// them means "an attribute whose value is the empty string" in a catalogue: a `name: ""` would
/// make a place with no name searchable by the empty string.
pub(crate) fn properties(pairs: Vec<(String, String)>) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (key, value) in pairs {
        let trimmed = value.trim();
        if key.is_empty() || trimmed.is_empty() {
            continue;
        }
        map.insert(key, serde_json::Value::String(trimmed.to_string()));
    }
    serde_json::Value::Object(map)
}

/// A GeoJSON `Point` from longitude and latitude.
pub(crate) fn point(longitude: f64, latitude: f64) -> serde_json::Value {
    serde_json::json!({ "type": "Point", "coordinates": [longitude, latitude] })
}

/// A GeoJSON `LineString` from `[lon, lat]` pairs.
pub(crate) fn line_string(points: Vec<[f64; 2]>) -> serde_json::Value {
    serde_json::json!({ "type": "LineString", "coordinates": points })
}

/// A GeoJSON `Polygon` from rings of `[lon, lat]` pairs.
pub(crate) fn polygon(rings: Vec<Vec<[f64; 2]>>) -> serde_json::Value {
    serde_json::json!({ "type": "Polygon", "coordinates": rings })
}

/// Parses `"lon,lat[,ele]"`, which is how KML, GPX and CSV all spell a coordinate.
///
/// Extra components are ignored rather than refused: a KML with an altitude is a valid KML, and
/// the catalogue stores elevation in its own column only when a format has a field for it.
pub(crate) fn coordinates(text: &str) -> Result<[f64; 2], AdapterError> {
    // `-8.5, 41.2` and `-8.5 41.2` are both written by real exporters, so whitespace around the
    // comma is not a separator question — it is noise to drop.
    let compact = text.replace(' ', "");
    let mut parts = compact.split(',');
    let longitude = parts
        .next()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .ok_or_else(|| AdapterError::Malformed(format!("{text:?} is not a coordinate")))?;
    let latitude = parts
        .next()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .ok_or_else(|| AdapterError::Malformed(format!("{text:?} is not a coordinate")))?;
    if !(-180.0..=180.0).contains(&longitude) || !(-90.0..=90.0).contains(&latitude) {
        return Err(AdapterError::Malformed(format!(
            "{text:?} is outside the world: longitude is ±180 and latitude ±90"
        )));
    }
    Ok([longitude, latitude])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coordinate_ignores_altitude_and_surrounding_space() {
        assert_eq!(coordinates(" -8.5,41.2,1200 ").unwrap(), [-8.5, 41.2]);
        assert_eq!(coordinates("-8.5,41.2").unwrap(), [-8.5, 41.2]);
    }

    #[test]
    fn a_coordinate_outside_the_world_is_refused_rather_than_projected() {
        let error = coordinates("200,41").expect_err("refused");
        assert!(error.to_string().contains("outside the world"), "{error}");
    }

    #[test]
    fn empty_properties_are_dropped() {
        let rendered = properties(vec![
            ("name".into(), "Pico".into()),
            ("ref".into(), "   ".into()),
            (String::new(), "x".into()),
        ]);
        assert_eq!(rendered["name"], "Pico");
        assert!(rendered.get("ref").is_none());
    }

    #[test]
    fn an_unsupported_format_names_itself() {
        match open("dxf", Box::new(std::io::empty())) {
            Err(error) => assert!(error.to_string().contains("dxf"), "{error}"),
            Ok(_) => panic!("an unsupported format was accepted"),
        }
    }
}
