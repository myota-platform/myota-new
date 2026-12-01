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
    match read_all(reader) {
        Ok(features) => features.into_iter(),
        Err(error) => vec![Err(error)].into_iter(),
    }
}

fn read_all(
    reader: Box<dyn Read + Send>,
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
        let Some(name) = node.tags.get("name") else {
            continue;
        };
        if features.len() >= MAX_FEATURES {
            return Err(AdapterError::Malformed(format!(
                "the file holds more than {MAX_FEATURES} named places, which is more than one \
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
        let _ = name;
    }
    Ok(features)
}
