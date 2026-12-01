//! WKT to GeoJSON, for the one format that carries its geometry as text.
//!
//! CSV has no geometry type, so a GIS export writes WKT in a column. PostGIS would convert it
//! (`ST_AsGeoJSON(ST_GeomFromText(...))`) but the adapter runs on a blocking thread with no pool,
//! and a round trip per row would make a 200 000-row import 200 000 queries.
//!
//! So this parses the six types a catalogue uses. **It refuses everything else by name** rather
//! than guessing: `CIRCULARSTRING`, `GEOMETRYCOLLECTION`, `TIN` and `EMPTY` are all valid WKT and
//! none of them is a shape an entity can have.
//!
//! The parser is recursive descent over the token stream rather than a regex, because WKT nests
//! arbitrarily deep in `MULTIPOLYGON` and a regex that handled three levels would be a bug
//! waiting for the fourth.

use super::AdapterError;

/// Parses one WKT literal into a GeoJSON geometry.
///
/// `SRID=4326;POINT(…)` is accepted and the SRID is **ignored**, not trusted: the pipeline
/// validates every geometry in PostGIS as 4326 and would refuse a projected one there, with a
/// message about geometry rather than about a prefix. Accepting the prefix here and refusing
/// elsewhere would be the same defect with a longer path.
pub fn to_geojson(text: &str) -> Result<serde_json::Value, AdapterError> {
    let trimmed = text.trim();
    let body = match trimmed.split_once(';') {
        Some((prefix, rest)) if prefix.trim().to_ascii_uppercase().starts_with("SRID=") => {
            rest.trim()
        }
        _ => trimmed,
    };

    let mut parser = Parser {
        text: body.as_bytes(),
        position: 0,
    };
    let type_name = parser.word()?.to_ascii_uppercase();
    // Dimension flags come two ways: attached (`POINTM`) and separate (`POINT Z`, `POINT ZM`).
    // The catalogue stores two dimensions, so either spelling is consumed and dropped.
    let type_name = type_name.trim_end_matches(['Z', 'M']).to_string();
    for flag in ["Z", "M", "ZM"] {
        if parser.peek_word(flag) {
            break;
        }
    }

    if parser.peek_word("EMPTY") {
        return Err(AdapterError::Malformed(format!(
            "{type_name} EMPTY is a geometry with no coordinates; an entity needs a place"
        )));
    }

    let geometry = match type_name.as_str() {
        "POINT" => {
            parser.expect('(')?;
            let coordinate = parser.coordinate()?;
            parser.expect(')')?;
            serde_json::json!({ "type": "Point", "coordinates": coordinate })
        }
        "LINESTRING" => {
            let line = parser.point_list()?;
            serde_json::json!({ "type": "LineString", "coordinates": line })
        }
        "MULTIPOINT" => {
            // Both spellings are legal: `((x y), (x y))` and `(x y, x y)`.
            parser.expect('(')?;
            let mut points = Vec::new();
            loop {
                if parser.consume('(') {
                    points.push(parser.coordinate()?);
                    parser.expect(')')?;
                } else {
                    points.push(parser.coordinate()?);
                }
                if !parser.consume(',') {
                    break;
                }
            }
            parser.expect(')')?;
            serde_json::json!({ "type": "MultiPoint", "coordinates": points })
        }
        "MULTILINESTRING" => {
            parser.expect('(')?;
            let mut lines = Vec::new();
            loop {
                lines.push(parser.point_list()?);
                if !parser.consume(',') {
                    break;
                }
            }
            parser.expect(')')?;
            serde_json::json!({ "type": "MultiLineString", "coordinates": lines })
        }
        "POLYGON" => {
            let rings = parser.ring_list()?;
            serde_json::json!({ "type": "Polygon", "coordinates": rings })
        }
        "MULTIPOLYGON" => {
            parser.expect('(')?;
            let mut polygons = Vec::new();
            loop {
                polygons.push(parser.ring_list()?);
                if !parser.consume(',') {
                    break;
                }
            }
            parser.expect(')')?;
            serde_json::json!({ "type": "MultiPolygon", "coordinates": polygons })
        }
        other => {
            return Err(AdapterError::Malformed(format!(
                "{other} is not a geometry type an entity can have; WKT here is POINT, \
                 LINESTRING, POLYGON or a MULTI of them"
            )))
        }
    };

    // Anything after the closing bracket means the column held more than one literal, which is
    // a `GEOMETRYCOLLECTION` written without its keyword or a quoting bug in the export.
    if !parser.rest().trim().is_empty() {
        return Err(AdapterError::Malformed(format!(
            "{:?} continues after the geometry; one column holds one geometry",
            body
        )));
    }
    Ok(geometry)
}

struct Parser<'a> {
    text: &'a [u8],
    position: usize,
}

impl<'a> Parser<'a> {
    fn skip_space(&mut self) {
        while self
            .text
            .get(self.position)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            self.position += 1;
        }
    }

    fn rest(&self) -> &'a str {
        std::str::from_utf8(&self.text[self.position..]).unwrap_or_default()
    }

    fn consume(&mut self, expected: char) -> bool {
        self.skip_space();
        if self.text.get(self.position) == Some(&(expected as u8)) {
            self.position += 1;
            return true;
        }
        false
    }

    fn expect(&mut self, expected: char) -> Result<(), AdapterError> {
        if self.consume(expected) {
            return Ok(());
        }
        Err(AdapterError::Malformed(format!(
            "expected {expected:?} at byte {} of the WKT",
            self.position
        )))
    }

    /// A keyword: letters, optionally followed by a separate `Z`/`M` block.
    fn word(&mut self) -> Result<String, AdapterError> {
        self.skip_space();
        let start = self.position;
        while self
            .text
            .get(self.position)
            .is_some_and(|byte| byte.is_ascii_alphabetic())
        {
            self.position += 1;
        }
        if start == self.position {
            return Err(AdapterError::Malformed(format!(
                "expected a geometry type at byte {} of the WKT",
                self.position
            )));
        }
        Ok(String::from_utf8_lossy(&self.text[start..self.position]).to_string())
    }

    fn peek_word(&mut self, expected: &str) -> bool {
        let saved = self.position;
        let word = self.word().unwrap_or_default();
        let matches = word.eq_ignore_ascii_case(expected);
        if !matches {
            self.position = saved;
        }
        matches
    }

    fn number(&mut self) -> Result<f64, AdapterError> {
        self.skip_space();
        let start = self.position;
        while self.text.get(self.position).is_some_and(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E')
        }) {
            self.position += 1;
        }
        std::str::from_utf8(&self.text[start..self.position])
            .ok()
            .and_then(|value| value.parse::<f64>().ok())
            .ok_or_else(|| {
                AdapterError::Malformed(format!("expected a number at byte {start} of the WKT"))
            })
    }

    /// `x y`, ignoring a Z and/or M component.
    fn coordinate(&mut self) -> Result<[f64; 2], AdapterError> {
        let x = self.number()?;
        let y = self.number()?;
        // A third and fourth component are read and discarded: the catalogue stores a
        // position, and a Z that the geometry column cannot hold must not shift the next
        // coordinate.
        let saved = self.position;
        if self.number().is_err() {
            self.position = saved;
        } else {
            let saved = self.position;
            if self.number().is_err() {
                self.position = saved;
            }
        }
        if !(-180.0..=180.0).contains(&x) || !(-90.0..=90.0).contains(&y) {
            return Err(AdapterError::Malformed(format!(
                "({x}, {y}) is outside the world: a projected CRS has to be reprojected first"
            )));
        }
        Ok([x, y])
    }

    /// `(x y, x y, …)`
    fn point_list(&mut self) -> Result<Vec<[f64; 2]>, AdapterError> {
        self.expect('(')?;
        let mut points = Vec::new();
        loop {
            points.push(self.coordinate()?);
            if !self.consume(',') {
                break;
            }
        }
        self.expect(')')?;
        if points.len() < 2 {
            return Err(AdapterError::Malformed(
                "a line needs at least two points".to_string(),
            ));
        }
        Ok(points)
    }

    /// `((x y, …), (x y, …))` — the outer ring first, then holes.
    fn ring_list(&mut self) -> Result<Vec<Vec<[f64; 2]>>, AdapterError> {
        self.expect('(')?;
        let mut rings = Vec::new();
        loop {
            rings.push(self.point_list()?);
            if !self.consume(',') {
                break;
            }
        }
        self.expect(')')?;
        Ok(rings)
    }
}

#[cfg(test)]
mod tests {
    use super::to_geojson;

    #[test]
    fn a_point_with_an_srid_prefix_is_read_and_the_prefix_is_ignored() {
        let geometry = to_geojson("SRID=4326;POINT(-8.5 41.2)").expect("a point");
        assert_eq!(geometry["type"], "Point");
        assert_eq!(geometry["coordinates"][0], -8.5);
    }

    #[test]
    fn a_point_with_z_drops_the_height() {
        let geometry = to_geojson("POINT Z (-8.5 41.2 1200)").expect("a point");
        assert_eq!(geometry["coordinates"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_polygon_with_a_hole_keeps_both_rings_in_order() {
        let geometry =
            to_geojson("POLYGON((0 0,0 1,1 1,1 0,0 0),(0.2 0.2,0.4 0.2,0.4 0.4,0.2 0.2))")
                .expect("a polygon");
        assert_eq!(geometry["type"], "Polygon");
        assert_eq!(geometry["coordinates"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_multipolygon_nests_three_deep() {
        let geometry = to_geojson("MULTIPOLYGON(((0 0,0 1,1 1,0 0)),((2 2,2 3,3 3,2 2)))")
            .expect("a multipolygon");
        assert_eq!(geometry["type"], "MultiPolygon");
        assert_eq!(geometry["coordinates"].as_array().unwrap().len(), 2);
        assert_eq!(geometry["coordinates"][0][0].as_array().unwrap().len(), 4);
    }

    #[test]
    fn both_multipoint_spellings_are_accepted() {
        assert_eq!(
            to_geojson("MULTIPOINT((1 2),(3 4))").unwrap()["coordinates"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            to_geojson("MULTIPOINT(1 2,3 4)").unwrap()["coordinates"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn an_empty_geometry_is_refused_by_name() {
        let error = to_geojson("POINT EMPTY").expect_err("refused");
        assert!(error.to_string().contains("EMPTY"), "{error}");
    }

    #[test]
    fn a_type_the_catalogue_cannot_hold_is_refused_by_name() {
        let error = to_geojson("GEOMETRYCOLLECTION(POINT(1 2))").expect_err("refused");
        assert!(error.to_string().contains("GEOMETRYCOLLECTION"), "{error}");
    }

    #[test]
    fn a_projected_coordinate_is_refused_rather_than_stored_as_if_degrees() {
        let error = to_geojson("POINT(500000 4100000)").expect_err("refused");
        assert!(error.to_string().contains("outside the world"), "{error}");
    }
}
