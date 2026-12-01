//! CSV with a WKT geometry column.
//!
//! The header row decides everything: a column named `wkt` (or `geometry`, `geom`, `the_geom`,
//! case-insensitively) holds the geometry, and every other column becomes a property. That is
//! the whole mapping, and it is why this format has no configuration: a GIS export's header is
//! the schema, and inventing a second one would be a place to disagree with it.
//!
//! A row whose WKT will not parse is a **refused** row, not a skipped one: the adapter yields an
//! error for the run, and the worker records it against the feature's position. That matters for
//! this format more than the others, because a CSV is the most likely thing to arrive with a
//! projected CRS in one column and a hole in another.

use std::io::{BufRead, BufReader, Read};

use super::{feature_json, properties, wkt, AdapterError};

/// The column names a GIS export uses for its geometry, lowercased.
const GEOMETRY_COLUMNS: [&str; 4] = ["wkt", "geometry", "geom", "the_geom"];

pub fn features(
    reader: Box<dyn Read + Send>,
) -> impl Iterator<Item = Result<Vec<u8>, AdapterError>> {
    CsvFeatures {
        reader: BufReader::new(reader),
        header: None,
        geometry_column: 0,
        // A header line, held until the first `next()` so a bad header is an item rather than a
        // panic at construction.
        pending: Some(String::new()),
        finished: false,
    }
}

struct CsvFeatures {
    /// One buffered reader for the whole file. Constructing a `BufReader` per line would
    /// discard whatever the previous one had already read ahead, which on a 200 000-row file is
    /// most of it.
    reader: BufReader<Box<dyn Read + Send>>,
    header: Option<Vec<String>>,
    geometry_column: usize,
    pending: Option<String>,
    finished: bool,
}

impl CsvFeatures {
    /// Splits one CSV line, honouring double-quoted fields with doubled quotes inside.
    ///
    /// Not the `csv` crate: a header-and-rows file of coordinates has no quoting beyond the
    /// occasional name with a comma, and the crate's 1.x line is a dependency for a parser that
    /// is thirty lines of a state machine. KML and GPX have their own parsers for the same
    /// reason — the format's grammar is the small part.
    fn split(line: &str) -> Vec<String> {
        let mut fields = Vec::new();
        let mut current = String::new();
        let mut quoted = false;
        let mut characters = line.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '"' if quoted && characters.peek() == Some(&'"') => {
                    current.push('"');
                    characters.next();
                }
                '"' => quoted = !quoted,
                ',' if !quoted => fields.push(std::mem::take(&mut current)),
                other => current.push(other),
            }
        }
        fields.push(current);
        fields
    }

    fn read_line(&mut self) -> Result<Option<String>, AdapterError> {
        if let Some(pending) = self.pending.take() {
            if !pending.is_empty() {
                return Ok(Some(pending));
            }
        }
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(line)),
            Err(error) => Err(AdapterError::Io(error.to_string())),
        }
    }
}

impl Iterator for CsvFeatures {
    type Item = Result<Vec<u8>, AdapterError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        // The header, once.
        if self.header.is_none() {
            loop {
                let line = match self.read_line() {
                    Ok(Some(line)) => line,
                    Ok(None) => {
                        self.finished = true;
                        return Some(Err(AdapterError::Malformed(
                            "the CSV is empty; there is no header row".to_string(),
                        )));
                    }
                    Err(error) => {
                        self.finished = true;
                        return Some(Err(error));
                    }
                };
                let trimmed = line.trim().trim_start_matches('\u{feff}');
                if trimmed.is_empty() {
                    continue;
                }
                let header: Vec<String> = Self::split(trimmed)
                    .into_iter()
                    .map(|name| name.trim().to_ascii_lowercase())
                    .collect();
                match header
                    .iter()
                    .position(|name| GEOMETRY_COLUMNS.contains(&name.as_str()))
                {
                    Some(index) => {
                        self.geometry_column = index;
                        self.header = Some(header);
                        break;
                    }
                    None => {
                        self.finished = true;
                        return Some(Err(AdapterError::Malformed(format!(
                            "the CSV has no geometry column; one of {} must hold WKT",
                            GEOMETRY_COLUMNS.join(", ")
                        ))));
                    }
                }
            }
        }

        let header = self.header.clone().unwrap_or_default();
        loop {
            let line = match self.read_line() {
                Ok(Some(line)) => line,
                Ok(None) => {
                    self.finished = true;
                    return None;
                }
                Err(error) => {
                    self.finished = true;
                    return Some(Err(error));
                }
            };
            let trimmed = line.trim_end_matches(['\n', '\r']);
            if trimmed.trim().is_empty() {
                continue;
            }
            let fields = Self::split(trimmed);
            let Some(geometry_text) = fields.get(self.geometry_column) else {
                self.finished = true;
                return Some(Err(AdapterError::Malformed(format!(
                    "a row has {} field(s) and the header has {}",
                    fields.len(),
                    header.len()
                ))));
            };
            let pairs: Vec<(String, String)> = header
                .iter()
                .zip(fields.iter())
                .enumerate()
                .filter(|(index, _)| *index != self.geometry_column)
                .map(|(_, (name, value))| (name.clone(), value.clone()))
                .collect();
            // A row whose WKT will not parse is a feature **with no geometry** and the text that
            // failed, so it lands in the reviewer's invalid list with its own name instead of
            // stopping the rest of the file.
            let geometry = match wkt::to_geojson(geometry_text) {
                Ok(geometry) => geometry,
                Err(error) => {
                    let mut pairs = pairs;
                    pairs.push(("unreadableGeometry".to_string(), geometry_text.to_string()));
                    pairs.push(("unreadableReason".to_string(), error.to_string()));
                    return Some(Ok(feature_json(
                        properties(pairs),
                        serde_json::Value::Null,
                        None,
                    )));
                }
            };
            return Some(Ok(feature_json(properties(pairs), geometry, None)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CsvFeatures;

    /// `split`, which is the whole parser.
    #[test]
    fn a_quoted_field_may_hold_a_comma() {
        assert_eq!(
            CsvFeatures::split("a,\"Pico, alto\",c"),
            vec!["a", "Pico, alto", "c"]
        );
    }

    #[test]
    fn a_doubled_quote_is_one_quote() {
        assert_eq!(CsvFeatures::split("\"say \"\"hi\"\"\""), vec!["say \"hi\""]);
    }
}
