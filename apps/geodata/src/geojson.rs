//! A GeoJSON reader that never holds the file.
//!
//! A 1 GiB FeatureCollection deserialised whole is 1 GiB of `serde_json::Value` — several
//! times that, in practice — which is memory the worker does not have and a limit that
//! turns a large import into an out-of-memory kill rather than an error report.
//!
//! So this is a scanner, not a parser. It finds the `features` array and yields one
//! element's raw bytes at a time, tracking braces and strings so a `}` inside a name does
//! not end a feature. Each element is then `serde_json::from_slice`d on its own, which is
//! bounded by the size of one feature.
//!
//! What it deliberately does not do: validate the outer object, resolve `$ref`, or accept
//! a bare array of features. Those are all things a full parser does, and each is a place
//! this could silently accept a file the pipeline cannot handle. A file that is not a
//! FeatureCollection is refused by name, because "no candidates" is the worst possible
//! answer for a 200 MB upload.

use std::io::Read;

/// Why a source could not be read as GeoJSON.
#[derive(Debug, thiserror::Error)]
pub enum GeoJsonError {
    /// The file is not a FeatureCollection.
    #[error("the file is not a GeoJSON FeatureCollection: {0}")]
    NotAFeatureCollection(String),
    /// The file ended in the middle of a feature.
    #[error("the file ended in the middle of a feature")]
    Truncated,
    /// The bytes are not valid UTF-8.
    #[error("the file is not valid UTF-8 near byte {0}")]
    NotUtf8(usize),
    /// The reader itself failed.
    #[error("reading the source failed: {0}")]
    Io(String),
}

/// One feature, as raw JSON bytes ready for `serde_json::from_slice`.
pub type RawFeature = Vec<u8>;

/// Reads the rest of the input through the scanner's own reader.
///
/// The scanner stops at the closing `]` of the features array, so a checksum taken over what it
/// read would cover a prefix of the object. Every adapter is required to consume its reader
/// completely for exactly this reason; this is the GeoJSON one's way of doing it.
pub fn drain<R: Read>(mut reader: R) -> std::io::Result<()> {
    let mut sink = [0_u8; 8192];
    while reader.read(&mut sink)? > 0 {}
    Ok(())
}

/// Yields one feature at a time from a FeatureCollection.
pub struct FeatureScanner<R: Read> {
    reader: R,
    /// The byte the scanner is about to read next, already pulled from `reader`.
    /// `None` once the input is exhausted.
    pending: Option<u8>,
    /// Byte offset, for error messages that name a position rather than "somewhere".
    position: usize,
    /// Whether the `features: [` prefix has been consumed.
    started: bool,
    finished: bool,
    /// A reusable one-byte buffer, so reading does not allocate per byte.
    scratch: [u8; 1],
}

impl<R: Read> FeatureScanner<R> {
    /// The reader back, for a caller that has to finish reading the object.
    ///
    /// The scanner stops at the closing `]`; a caller that checksums the object needs the bytes
    /// after it, and this is the only way to reach them.
    #[must_use]
    pub fn into_reader(self) -> R {
        self.reader
    }

    /// Wraps a reader.
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            pending: None,
            position: 0,
            started: false,
            finished: false,
            scratch: [0],
        }
    }

    fn next_byte(&mut self) -> Result<Option<u8>, GeoJsonError> {
        if let Some(byte) = self.pending.take() {
            self.position += 1;
            return Ok(Some(byte));
        }
        match self.reader.read(&mut self.scratch) {
            Ok(0) => Ok(None),
            Ok(_) => {
                self.position += 1;
                Ok(Some(self.scratch[0]))
            }
            Err(error) => Err(GeoJsonError::Io(error.to_string())),
        }
    }

    /// Skips whitespace outside a string.
    fn skip_whitespace(&mut self) -> Result<Option<u8>, GeoJsonError> {
        loop {
            match self.next_byte()? {
                None => return Ok(None),
                Some(byte) if byte.is_ascii_whitespace() => continue,
                Some(byte) => return Ok(Some(byte)),
            }
        }
    }

    /// Consumes up to and including the `[` that opens the `features` array.
    ///
    /// The scan remembers the last complete string and the structural bytes between it and
    /// the next `[`. `"features"` followed by `:` and then `[` is the array; any other
    /// array — a coordinate list inside a geometry that somehow appears first — is skipped
    /// with its bracket, so the scanner cannot start reading coordinates as features.
    fn start(&mut self) -> Result<(), GeoJsonError> {
        if self.started {
            return Ok(());
        }
        self.started = true;

        let mut in_string = false;
        let mut escaped = false;
        let mut current: Vec<u8> = Vec::new();
        let mut last_string: Option<String> = None;

        while let Some(byte) = self.next_byte()? {
            if in_string {
                if escaped {
                    escaped = false;
                    current.push(byte);
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                    last_string = Some(String::from_utf8_lossy(&current).to_string());
                } else {
                    current.push(byte);
                }
                continue;
            }
            match byte {
                b'"' => {
                    in_string = true;
                    current.clear();
                }
                b'[' => {
                    if last_string.as_deref() == Some("features") {
                        return Ok(());
                    }
                    last_string = None;
                }
                b'{' | b'}' | b',' | b']' => last_string = None,
                _ => {}
            }
        }

        Err(GeoJsonError::NotAFeatureCollection(
            "no `features` array was found".to_string(),
        ))
    }

    /// Reads one feature's raw JSON.
    fn read_feature(&mut self) -> Result<Option<RawFeature>, GeoJsonError> {
        // Find the `{` that begins the next element, or the `]` that ends the array.
        let opening = loop {
            match self.skip_whitespace()? {
                None => return Ok(None),
                Some(b']') => {
                    self.finished = true;
                    return Ok(None);
                }
                Some(b',') => continue,
                Some(b'{') => break b'{',
                Some(other) => {
                    return Err(GeoJsonError::NotAFeatureCollection(format!(
                        "a feature is not an object (found {:?} at byte {})",
                        other as char, self.position
                    )))
                }
            }
        };

        // Walk the object, tracking nesting and strings.
        let mut buffer = vec![opening];
        let mut depth = 1usize;
        let mut in_string = false;
        let mut escaped = false;

        while depth > 0 {
            let Some(byte) = self.next_byte()? else {
                return Err(GeoJsonError::Truncated);
            };
            if in_string {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                }
                buffer.push(byte);
                continue;
            }
            match byte {
                b'"' => {
                    in_string = true;
                    buffer.push(byte);
                }
                b'{' | b'[' => {
                    depth += 1;
                    buffer.push(byte);
                }
                b'}' | b']' => {
                    depth -= 1;
                    buffer.push(byte);
                }
                _ => buffer.push(byte),
            }
        }

        if !buffer.is_ascii() && std::str::from_utf8(&buffer).is_err() {
            return Err(GeoJsonError::NotUtf8(self.position));
        }
        Ok(Some(buffer))
    }
}

impl<R: Read> Iterator for FeatureScanner<R> {
    type Item = Result<RawFeature, GeoJsonError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        if let Err(error) = self.start() {
            self.finished = true;
            return Some(Err(error));
        }
        // A `}` that closes the last object leaves the array's `]` next; `read_feature`
        // consumes it and reports the end.
        match self.read_feature() {
            Ok(Some(feature)) => {
                // After a feature, the next meaningful byte is `,` or `]`. Both are
                // handled at the top of `read_feature`, so nothing is consumed here.
                Some(Ok(feature))
            }
            Ok(None) => None,
            Err(error) => {
                self.finished = true;
                Some(Err(error))
            }
        }
    }
}

/// One feature, interpreted.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Feature {
    /// The source's own identifier. Falls back to the position in the file, which is at
    /// least stable for re-runs of the same bytes.
    pub source_feature_id: String,
    /// The name a person reads.
    pub name: Option<String>,
    /// The category code, from `properties.category`.
    pub category: Option<String>,
    /// The geometry, as GeoJSON.
    pub geometry: Option<serde_json::Value>,
    /// The properties, kept for provenance and for fields this service does not interpret
    /// (elevation, licence tags, a source's own ids).
    pub properties: serde_json::Value,
    /// Elevation in metres, when the source carries one.
    pub elevation_metres: Option<f64>,
}

/// Interprets one raw feature. Returns the feature and any problems worth recording.
///
/// A feature with no geometry or no name is still a feature: the problems are returned so
/// the caller can write `import_error` rows, and the candidate can be marked invalid with a
/// reason. Dropping it here would make the run's counts a lie.
#[must_use]
pub fn interpret(
    raw: &[u8],
    position: usize,
    default_category: Option<&str>,
) -> (Option<Feature>, Vec<(String, String)>) {
    let mut problems = Vec::new();

    let value: serde_json::Value = match serde_json::from_slice(raw) {
        Ok(value) => value,
        Err(error) => {
            problems.push((
                "feature.unparseable".to_string(),
                format!("feature {position} is not valid JSON: {error}"),
            ));
            return (None, problems);
        }
    };

    let properties = value
        .get("properties")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    let source_feature_id = value
        .get("id")
        .map(|id| match id {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .or_else(|| {
            properties
                .get("id")
                .or_else(|| properties.get("@id"))
                .map(|id| match id {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
        })
        .unwrap_or_else(|| format!("feature-{position}"));

    let name = properties
        .get("name")
        .or_else(|| properties.get("NAME"))
        .or_else(|| properties.get("Name"))
        .and_then(|value| value.as_str())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    // The file's own category wins; the source's default is what a format with no category
    // field falls back to (KML without ExtendedData, GPX, shapefile, OSM PBF).
    let fallback = default_category.map(|code| serde_json::Value::String(code.to_string()));
    let category = properties
        .get("category")
        .or_else(|| properties.get("category_code"))
        .or(fallback.as_ref())
        .and_then(|value| value.as_str())
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());

    let geometry = value
        .get("geometry")
        .filter(|geometry| !geometry.is_null())
        .cloned();
    if geometry.is_none() {
        problems.push((
            "geometry.missing".to_string(),
            format!("{source_feature_id} has no geometry"),
        ));
    }
    if name.is_none() {
        problems.push((
            "name.missing".to_string(),
            format!("{source_feature_id} has no `properties.name`"),
        ));
    }
    if category.is_none() {
        problems.push((
            "category.missing".to_string(),
            format!("{source_feature_id} has no `properties.category`"),
        ));
    }

    let elevation_metres = properties
        .get("ele")
        .or_else(|| properties.get("elevation"))
        .or_else(|| properties.get("elevation_metres"))
        .and_then(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str().and_then(|text| text.parse::<f64>().ok()))
        });

    (
        Some(Feature {
            source_feature_id,
            name,
            category,
            geometry,
            properties,
            elevation_metres,
        }),
        problems,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(json: &str) -> Vec<Result<RawFeature, GeoJsonError>> {
        FeatureScanner::new(json.as_bytes()).collect()
    }

    #[test]
    fn two_features_are_yielded_one_at_a_time() {
        let json = r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","id":"a","properties":{"name":"One"},"geometry":null},
            {"type":"Feature","id":"b","properties":{"name":"Two"},"geometry":null}
        ]}"#;
        let features: Vec<_> = scan(json).into_iter().map(Result::unwrap).collect();
        assert_eq!(features.len(), 2);
        assert!(String::from_utf8_lossy(&features[0]).contains("\"a\""));
        assert!(String::from_utf8_lossy(&features[1]).contains("\"b\""));
    }

    #[test]
    fn a_brace_inside_a_name_does_not_end_the_feature() {
        let json = r#"{"type":"FeatureCollection","features":[
            {"id":"a","properties":{"name":"Brace } in \"a\" name"},"geometry":{"type":"Point","coordinates":[0,0]}}
        ]}"#;
        let features: Vec<_> = scan(json).into_iter().map(Result::unwrap).collect();
        assert_eq!(features.len(), 1);
        let feature: serde_json::Value = serde_json::from_slice(&features[0]).expect("parses");
        assert_eq!(feature["properties"]["name"], "Brace } in \"a\" name");
    }

    #[test]
    fn nested_geometry_objects_are_kept_whole() {
        let json = r#"{"features":[{"id":"x","geometry":{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}}]}"#;
        let features: Vec<_> = scan(json).into_iter().map(Result::unwrap).collect();
        let feature: serde_json::Value = serde_json::from_slice(&features[0]).expect("parses");
        assert_eq!(feature["geometry"]["type"], "Polygon");
    }

    #[test]
    fn an_empty_collection_yields_nothing_and_is_not_an_error() {
        assert_eq!(
            scan(r#"{"type":"FeatureCollection","features":[]}"#).len(),
            0
        );
    }

    #[test]
    fn a_file_that_is_not_a_feature_collection_is_named_as_such() {
        let error = scan(r#"{"type":"Feature","geometry":null}"#)
            .into_iter()
            .next()
            .expect("one item")
            .expect_err("refused");
        assert!(
            matches!(error, GeoJsonError::NotAFeatureCollection(_)),
            "{error}"
        );
    }

    #[test]
    fn a_truncated_file_is_reported_rather_than_silently_short() {
        let error = scan(r#"{"features":[{"id":"a","properties":{"#)
            .into_iter()
            .next()
            .expect("one item")
            .expect_err("refused");
        assert!(matches!(error, GeoJsonError::Truncated), "{error}");
    }

    #[test]
    fn an_array_after_the_features_key_is_required() {
        // A FeatureCollection with the key but a null value: the scanner must not treat the
        // rest of the document as features.
        let error = scan(r#"{"features":null}"#)
            .into_iter()
            .next()
            .expect("one item")
            .expect_err("refused");
        assert!(
            matches!(error, GeoJsonError::NotAFeatureCollection(_)),
            "{error}"
        );
    }

    #[test]
    fn a_feature_is_interpreted_with_its_name_category_and_elevation() {
        let raw = br#"{"id":"WDPA-555","properties":{"name":"Peneda-Geres","category":"park","ele":1200},"geometry":{"type":"Point","coordinates":[-8.2,41.7]}}"#;
        let (feature, problems) = interpret(raw, 0, None);
        let feature = feature.expect("a feature");
        assert_eq!(feature.source_feature_id, "WDPA-555");
        assert_eq!(feature.name.as_deref(), Some("Peneda-Geres"));
        assert_eq!(feature.category.as_deref(), Some("park"));
        assert_eq!(feature.elevation_metres, Some(1200.0));
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn a_feature_missing_its_shape_is_reported_field_by_field() {
        let raw = br#"{"properties":{"category":"park"}}"#;
        let (feature, problems) = interpret(raw, 3, None);
        assert!(feature.is_some());
        let codes: Vec<&str> = problems.iter().map(|(code, _)| code.as_str()).collect();
        assert!(codes.contains(&"geometry.missing"), "{codes:?}");
        assert!(codes.contains(&"name.missing"), "{codes:?}");
    }

    #[test]
    fn a_feature_with_no_id_falls_back_to_its_position() {
        let raw = br#"{"properties":{"name":"Nameless id"},"geometry":null}"#;
        let (feature, _) = interpret(raw, 12, None);
        assert_eq!(feature.expect("a feature").source_feature_id, "feature-12");
    }

    #[test]
    fn an_unparseable_feature_is_reported_and_not_yielded() {
        let (feature, problems) = interpret(b"{not json", 0, None);
        assert!(feature.is_none());
        assert_eq!(problems[0].0, "feature.unparseable");
    }
}
