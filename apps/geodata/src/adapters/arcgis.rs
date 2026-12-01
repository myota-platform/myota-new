//! ArcGIS REST query responses: ESRI's JSON, which is not GeoJSON.
//!
//! A `…/FeatureServer/0/query?f=json` answer looks like
//!
//! ```json
//! { "geometryType": "esriGeometryPoint", "spatialReference": { "wkid": 4326 },
//!   "features": [ { "attributes": { "NAME": "…" }, "geometry": { "x": -8.5, "y": 41.2 } } ] }
//! ```
//!
//! — attributes and geometry on sibling keys, geometry spelled `x`/`y` or `paths` or `rings`, and
//! a `spatialReference` that is **4326 for some services and a projected WKID for many**. A
//! projected answer is refused by name: the pipeline stores 4326 and a silent mis-projection puts
//! every place in the wrong country.
//!
//! Paging (`resultOffset`/`exceededTransferLimit`) is the fetcher's job, because it is a property
//! of the conversation; by the time bytes reach this module they are one page, and the fetcher has
//! concatenated the `features` arrays.

use serde_json::Value;

use super::{feature_json, line_string, point, polygon, AdapterError};

pub fn features(
    reader: Box<dyn std::io::Read + Send>,
) -> impl Iterator<Item = Result<Vec<u8>, AdapterError>> {
    let mut bytes = Vec::new();
    let mut reader = reader;
    if let Err(error) = std::io::Read::read_to_end(&mut reader, &mut bytes) {
        return vec![Err(AdapterError::Io(error.to_string()))].into_iter();
    }
    match parse(&bytes) {
        Ok(features) => features.into_iter().map(Ok).collect::<Vec<_>>().into_iter(),
        Err(error) => vec![Err(error)].into_iter(),
    }
}

/// One ArcGIS JSON document as GeoJSON features.
pub fn parse(bytes: &[u8]) -> Result<Vec<Vec<u8>>, AdapterError> {
    let document: Value = serde_json::from_slice(bytes).map_err(|error| {
        AdapterError::Malformed(format!("the ArcGIS answer is not JSON: {error}"))
    })?;

    // An ArcGIS service reports a failure with HTTP 200 and an `error` object, which a status
    // check would have called success.
    if let Some(error) = document.get("error") {
        return Err(AdapterError::Remote(format!(
            "the ArcGIS service refused the query: {}",
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("no message")
        )));
    }

    if let Some(reference) = document.get("spatialReference") {
        let wkid = reference
            .get("latestWkid")
            .or_else(|| reference.get("wkid"))
            .and_then(Value::as_i64);
        if wkid != Some(4326) {
            return Err(AdapterError::Malformed(format!(
                "the service answered in spatial reference {wkid:?}; only 4326 is read. Ask it \
                 for 4326 (`outSR=4326`), which every ArcGIS service accepts"
            )));
        }
    }

    let Some(items) = document.get("features").and_then(Value::as_array) else {
        return Err(AdapterError::Malformed(
            "the ArcGIS answer has no `features` array; a query without `f=json` returns one"
                .to_string(),
        ));
    };

    let mut features = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let attributes = item.get("attributes").cloned().unwrap_or(Value::Null);
        let geometry = match item.get("geometry") {
            Some(geometry) if !geometry.is_null() => to_geometry(geometry)
                .map_err(|error| AdapterError::Malformed(format!("feature {index}: {error}")))?,
            _ => {
                return Err(AdapterError::Malformed(format!(
                    "feature {index} has no geometry; query with `returnGeometry=true`"
                )))
            }
        };
        features.push(feature_json(attributes, geometry, None));
    }
    Ok(features)
}

/// ESRI geometry to GeoJSON, by the shape of the object rather than by `geometryType`.
fn to_geometry(geometry: &Value) -> Result<Value, AdapterError> {
    if let (Some(x), Some(y)) = (number(geometry, "x"), number(geometry, "y")) {
        return Ok(point(x, y));
    }
    if let Some(paths) = geometry.get("paths").and_then(Value::as_array) {
        let lines: Vec<Vec<[f64; 2]>> = paths
            .iter()
            .map(coordinates)
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(match lines.len() {
            0 => return Err(AdapterError::Malformed("a polyline has no path".into())),
            1 => line_string(lines.into_iter().next().unwrap_or_default()),
            _ => serde_json::json!({ "type": "MultiLineString", "coordinates": lines }),
        });
    }
    if let Some(rings) = geometry.get("rings").and_then(Value::as_array) {
        let rings: Vec<Vec<[f64; 2]>> = rings
            .iter()
            .map(coordinates)
            .collect::<Result<Vec<_>, _>>()?;
        if rings.is_empty() {
            return Err(AdapterError::Malformed("a polygon has no ring".into()));
        }
        return Ok(polygon(rings));
    }
    Err(AdapterError::Malformed(
        "the geometry has neither x/y, paths nor rings".to_string(),
    ))
}

fn number(object: &Value, key: &str) -> Option<f64> {
    object.get(key).and_then(Value::as_f64)
}

fn coordinates(value: &Value) -> Result<Vec<[f64; 2]>, AdapterError> {
    let pairs = value
        .as_array()
        .ok_or_else(|| AdapterError::Malformed("a coordinate list is not an array".to_string()))?;
    let mut points = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let pair = pair
            .as_array()
            .ok_or_else(|| AdapterError::Malformed("a coordinate is not an array".to_string()))?;
        let x = pair
            .first()
            .and_then(Value::as_f64)
            .ok_or_else(|| AdapterError::Malformed("a coordinate has no x".to_string()))?;
        let y = pair
            .get(1)
            .and_then(Value::as_f64)
            .ok_or_else(|| AdapterError::Malformed("a coordinate has no y".to_string()))?;
        if !(-180.0..=180.0).contains(&x) || !(-90.0..=90.0).contains(&y) {
            return Err(AdapterError::Malformed(format!(
                "({x}, {y}) is outside the world; the service is answering in a projected CRS"
            )));
        }
        points.push([x, y]);
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn a_point_answer_becomes_a_feature_with_its_attributes() {
        let document = br#"{"geometryType":"esriGeometryPoint","spatialReference":{"wkid":4326},
            "features":[{"attributes":{"NAME":"Pico"},"geometry":{"x":-8.5,"y":41.2}}]}"#;
        let features = parse(document).expect("one feature");
        assert_eq!(features.len(), 1);
        let feature: serde_json::Value = serde_json::from_slice(&features[0]).expect("json");
        assert_eq!(feature["properties"]["NAME"], "Pico");
        assert_eq!(feature["geometry"]["type"], "Point");
    }

    #[test]
    fn a_projected_answer_is_refused_by_name() {
        let document = br#"{"spatialReference":{"wkid":25830},"features":[]}"#;
        let error = parse(document).expect_err("refused");
        assert!(error.to_string().contains("25830"), "{error}");
    }

    #[test]
    fn an_error_object_in_a_200_is_a_remote_refusal() {
        let document = br#"{"error":{"code":400,"message":"Invalid field: NAME"}}"#;
        let error = parse(document).expect_err("refused");
        assert!(error.to_string().contains("Invalid field"), "{error}");
    }

    #[test]
    fn a_polygon_keeps_every_ring() {
        let document = br#"{"spatialReference":{"wkid":4326},"features":[
            {"attributes":{},"geometry":{"rings":[[[0,0],[0,1],[1,1],[0,0]],[[0.2,0.2],[0.4,0.2],[0.4,0.4],[0.2,0.2]]]}}]}"#;
        let features = parse(document).expect("a polygon");
        let feature: serde_json::Value = serde_json::from_slice(&features[0]).expect("json");
        assert_eq!(
            feature["geometry"]["coordinates"].as_array().unwrap().len(),
            2
        );
    }
}
