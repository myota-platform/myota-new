//! GPX: waypoints, tracks and routes.
//!
//! GPX is a list of points, not a catalogue: a `<wpt>` has a name and a position, a `<trk>` is a
//! path with a name, and a `<rte>` is a path with a name. Those three become three kinds of
//! feature — a point, a line, a line — and everything else (extensions, metadata, waypoints
//! inside a route) is ignored.
//!
//! The coordinates are attributes (`lat`/`lon`), unlike every other XML format here, so the
//! parser reads attributes for a point and element text for a track's points. That asymmetry is
//! the standard's, not a choice.
//!
//! Streaming: `quick-xml` reads one event at a time from the object, so a track with 200 000
//! points is memory-bounded by the feature being accumulated, not by the file.

use std::io::{BufReader, Read};

use quick_xml::events::Event;
use quick_xml::Reader;

use super::{feature_json, line_string, point, properties, AdapterError};

/// What a `<trk>` or `<rte>` was declared as, so `properties.kind` says which.
const KIND_WAYPOINT: &str = "waypoint";
const KIND_TRACK: &str = "track";
const KIND_ROUTE: &str = "route";

/// A feature being assembled from several elements.
#[derive(Default)]
struct Pending {
    /// `wpt`, `trk` or `rte` — empty when no element is open.
    kind: String,
    name: String,
    description: String,
    /// Set when the feature is a waypoint.
    position: Option<[f64; 2]>,
    /// Points of a track or route, in document order.
    path: Vec<[f64; 2]>,
}

impl Pending {
    fn is_open(&self) -> bool {
        !self.kind.is_empty()
    }

    /// The feature this accumulated, or `None` when it has no geometry.
    ///
    /// A waypoint with no `lat`/`lon` is refused by name rather than dropped: a GPX whose every
    /// point is malformed would otherwise import as zero features and call that success.
    fn finish(&mut self) -> Result<Option<Vec<u8>>, AdapterError> {
        let kind = std::mem::take(&mut self.kind);
        let name = std::mem::take(&mut self.name);
        let description = std::mem::take(&mut self.description);
        let position = self.position.take();
        let path = std::mem::take(&mut self.path);

        let geometry = match kind.as_str() {
            // A waypoint with no position is a feature **with no geometry**: the pipeline
            // records `geometry.missing` and keeps going, rather than losing every point after
            // the bad one.
            KIND_WAYPOINT => match position {
                Some([longitude, latitude]) => point(longitude, latitude),
                None => {
                    let pairs = vec![("kind".to_string(), kind), ("name".to_string(), name)];
                    return Ok(Some(feature_json(
                        properties(pairs),
                        serde_json::Value::Null,
                        None,
                    )));
                }
            },
            KIND_TRACK | KIND_ROUTE => {
                if path.len() < 2 {
                    let pairs = vec![("kind".to_string(), kind), ("name".to_string(), name)];
                    return Ok(Some(feature_json(
                        properties(pairs),
                        serde_json::Value::Null,
                        None,
                    )));
                }
                line_string(path)
            }
            // A close event with nothing open is a document with stray tags; ignoring it is
            // correct, and the XML parser has already refused anything unbalanced.
            _ => return Ok(None),
        };

        let mut pairs = vec![("kind".to_string(), kind)];
        if !name.is_empty() {
            pairs.push(("name".to_string(), name));
        }
        if !description.is_empty() {
            pairs.push(("description".to_string(), description));
        }
        Ok(Some(feature_json(properties(pairs), geometry, None)))
    }
}

/// Yields one feature per waypoint, track and route.
pub fn features(
    reader: Box<dyn Read + Send>,
) -> impl Iterator<Item = Result<Vec<u8>, AdapterError>> {
    XmlFeatures::new(reader)
}

struct XmlFeatures {
    reader: Reader<BufReader<Box<dyn Read + Send>>>,
    buffer: Vec<u8>,
    pending: Pending,
    /// The element whose text is being read, when it is one this adapter uses.
    text_target: Option<&'static str>,
    /// Whether a `<gpx>` element was seen.
    saw_root: bool,
    finished: bool,
}

impl XmlFeatures {
    fn new(reader: Box<dyn Read + Send>) -> Self {
        let mut parser = Reader::from_reader(BufReader::new(reader));
        // Namespaces are irrelevant here: GPX has one, and matching on the local name is what
        // makes a document with a prefix work as well as one without.
        parser.config_mut().trim_text(true);
        Self {
            reader: parser,
            buffer: Vec::new(),
            pending: Pending::default(),
            text_target: None,
            saw_root: false,
            finished: false,
        }
    }
}

impl Iterator for XmlFeatures {
    type Item = Result<Vec<u8>, AdapterError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        loop {
            let event = {
                let buffer = &mut self.buffer;
                match self.reader.read_event_into(buffer) {
                    Ok(event) => event,
                    Err(error) => {
                        self.finished = true;
                        return Some(Err(AdapterError::Malformed(format!(
                            "the GPX document is not well-formed XML: {error}"
                        ))));
                    }
                }
            };

            match event {
                Event::Start(start) | Event::Empty(start) => {
                    let name = local_name(start.name().as_ref());
                    if name == "gpx" {
                        self.saw_root = true;
                    }
                    match name.as_str() {
                        "wpt" => {
                            self.pending.kind = KIND_WAYPOINT.to_string();
                            match waypoint_position(&start) {
                                Ok(position) => self.pending.position = Some(position),
                                Err(error) => {
                                    self.finished = true;
                                    return Some(Err(error));
                                }
                            }
                        }
                        "trk" => self.pending.kind = KIND_TRACK.to_string(),
                        "rte" => self.pending.kind = KIND_ROUTE.to_string(),
                        "trkpt" | "rtept" => match waypoint_position(&start) {
                            Ok(position) => self.pending.path.push(position),
                            Err(error) => {
                                self.finished = true;
                                return Some(Err(error));
                            }
                        },
                        "name" => self.text_target = Some("name"),
                        "desc" => self.text_target = Some("desc"),
                        _ => {}
                    }
                }
                Event::End(end) => {
                    let name = local_name(end.name().as_ref());
                    match name.as_str() {
                        "wpt" | "trk" | "rte" => match self.pending.finish() {
                            Ok(Some(feature)) => return Some(Ok(feature)),
                            Ok(None) => {}
                            Err(error) => {
                                self.finished = true;
                                return Some(Err(error));
                            }
                        },
                        "name" | "desc" => self.text_target = None,
                        _ => {}
                    }
                }
                Event::Text(text) => {
                    let value = match text.decode() {
                        Ok(value) => value.into_owned(),
                        Err(error) => {
                            self.finished = true;
                            return Some(Err(AdapterError::Malformed(format!(
                                "a text node is not valid UTF-8: {error}"
                            ))));
                        }
                    };
                    match self.text_target {
                        Some("name") => self.pending.name.push_str(&value),
                        Some("desc") => self.pending.description.push_str(&value),
                        _ => {}
                    }
                }
                Event::Eof => {
                    self.finished = true;
                    if !self.saw_root {
                        return Some(Err(AdapterError::Malformed(
                            "the file has no <gpx> element: it is not a GPX document".to_string(),
                        )));
                    }
                    if self.pending.is_open() {
                        return Some(Err(AdapterError::Malformed(
                            "the GPX document ended inside an element".to_string(),
                        )));
                    }
                    return None;
                }
                _ => {}
            }
        }
    }
}

/// The `lat`/`lon` attributes of a point element.
fn waypoint_position(start: &quick_xml::events::BytesStart<'_>) -> Result<[f64; 2], AdapterError> {
    let mut latitude = None;
    let mut longitude = None;
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|error| {
            AdapterError::Malformed(format!("an attribute is malformed: {error}"))
        })?;
        let value = String::from_utf8_lossy(&attribute.value).trim().to_string();
        match attribute.key.as_ref() {
            b"lat" => latitude = value.parse::<f64>().ok(),
            b"lon" => longitude = value.parse::<f64>().ok(),
            _ => {}
        }
    }
    match (latitude, longitude) {
        (Some(latitude), Some(longitude)) => {
            if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
                return Err(AdapterError::Malformed(format!(
                    "a point at {longitude},{latitude} is outside the world"
                )));
            }
            Ok([longitude, latitude])
        }
        _ => Err(AdapterError::Malformed(
            "a point element has no lat/lon pair".to_string(),
        )),
    }
}

fn local_name(name: &[u8]) -> String {
    let name = name.rsplit(|byte| *byte == b':').next().unwrap_or(name);
    String::from_utf8_lossy(name).to_string()
}
