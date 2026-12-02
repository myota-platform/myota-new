//! OpenStreetMap `.osm.pbf`: named nodes become points.
//!
//! ## What this reads, and what it does not
//!
//! A PBF holds nodes, ways and relations in the same file. This adapter reads **nodes with a
//! `name`**, which is what a catalogue of places is made of: a summit, a lake, a lighthouse. It
//! does not read ways, because turning a way into a geometry means resolving every node id it
//! references — an index of the whole file, which is a different memory profile from the one this
//! worker has and a different feature from "read the format".
//!
//! That limit is stated in the run's counts rather than hidden: the count is of the features the
//! adapter produced, and a PBF of country roads produces none and says so.
//!
//! ## Tags
//!
//! Every tag becomes a property, so `name`, `ele`, `natural` and the rest arrive as they are
//! spelled in OSM. A `category` tag is not invented from OSM's vocabulary: mapping `natural=peak`
//! to a programme's `summit` is a policy decision per programme, and a hard-coded table here
//! would be wrong for the second programme. The importer's category comes from the source's
//! configured type, as it does for every other format.
//!
//! ## The ceiling
//!
//! One node per feature and a named-node filter still allows a continent to produce millions, so
//! [`MAX_FEATURES`] is a named refusal rather than an out-of-memory kill.

use std::io::Read;

use osmpbfreader::OsmPbfReader;

use super::{feature_json, point, properties, AdapterError};

/// The most features this adapter will produce: 200 000.
pub const MAX_FEATURES: usize = 200_000;

pub fn features(
    reader: Box<dyn Read + Send>,
) -> impl Iterator<Item = Result<Vec<u8>, AdapterError>> {
    match read_all(reader, MAX_FEATURES) {
        Ok(features) => features.into_iter(),
        Err(error) => vec![Err(error)].into_iter(),
    }
}

/// Read every named node, refusing at `limit` features.
///
/// The limit is a parameter rather than the constant itself so the refusal can be tested with a
/// three-node fixture instead of a 200 001-node one. A ceiling that is only exercised by a file
/// nobody will ever commit is a ceiling whose error message nobody has read, and the message is
/// the whole user-visible behaviour — the run fails with an explanation, not an out-of-memory
/// kill. `features` is the only caller and passes [`MAX_FEATURES`].
pub(crate) fn read_all(
    reader: Box<dyn Read + Send>,
    limit: usize,
) -> Result<Vec<Result<Vec<u8>, AdapterError>>, AdapterError> {
    let mut pbf = OsmPbfReader::new(reader);
    let mut features = Vec::new();
    // Only nodes: `iter_nodes` skips ways and relations at the container level, so the two never
    // reach the tag check.
    for node in pbf.iter_nodes() {
        let node = match node {
            Ok(node) => node,
            Err(error) => {
                return Err(AdapterError::Malformed(format!(
                    "the PBF block is unreadable: {error}"
                )))
            }
        };
        // A node with no `name` is not a place a catalogue can list: every feature needs a label,
        // and an unnamed bench in a park is not one. Checked by presence rather than by reading
        // the value, because the value is not used here — it becomes a property with every other
        // tag below.
        if !node.tags.contains_key("name") {
            continue;
        }
        if features.len() >= limit {
            return Err(AdapterError::Malformed(format!(
                "the file holds more than {limit} named places, which is more than one \
                 import is for; split it by region or load it directly"
            )));
        }
        if !(-180.0..=180.0).contains(&node.lon()) || !(-90.0..=90.0).contains(&node.lat()) {
            return Err(AdapterError::Malformed(format!(
                "node {} is at {},{} — outside the world",
                node.id.0,
                node.lon(),
                node.lat()
            )));
        }
        let pairs = node
            .tags
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        features.push(Ok(feature_json(
            properties(pairs),
            point(node.lon(), node.lat()),
            Some(format!("node/{}", node.id.0)),
        )));
    }
    Ok(features)
}

#[cfg(test)]
mod tests {
    //! The ceiling, which cannot be reached through `features()` without a file nobody would
    //! commit. Everything else about this adapter is asserted against the real fixture bytes in
    //! `tests/osm_pbf_fixture.rs`.

    use super::*;
    use std::io::Cursor;

    /// The same committed fixture the integration test reads.
    const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/named_nodes.osm.pbf");

    #[test]
    fn a_file_over_the_ceiling_is_refused_by_name_rather_than_truncated() {
        let error = read_all(Box::new(Cursor::new(FIXTURE)), 1)
            .expect_err("two named nodes is more than a ceiling of one");
        let message = error.to_string();
        assert!(
            message.contains("more than 1 named places"),
            "the refusal must name the limit the operator can act on, got: {message}"
        );
        // Refused, not truncated: `read_all` returns `Err`, so no caller ever sees one feature and
        // an implied success. A truncated import is worse than a failed one — it publishes a
        // catalogue that is silently missing places.
    }

    #[test]
    fn a_file_exactly_at_the_ceiling_is_read_whole() {
        let features =
            read_all(Box::new(Cursor::new(FIXTURE)), 2).expect("at the ceiling is not over it");
        assert_eq!(
            features.len(),
            2,
            "both named nodes, and the way still skipped"
        );
    }
}
