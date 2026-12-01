//! KML: `Placemark`s, and the three geometries a catalogue can use.
//!
//! A KML `Placemark` carries a `name`, an optional `description`, and one geometry — a `Point`,
//! a `LineString`, or a `Polygon` with an outer ring and holes. Those become a GeoJSON feature
//! each; anything else (`MultiGeometry`, `Model`, `GroundOverlay`) is refused **by name** for
//! that placemark rather than dropped, because a place with a geometry this adapter cannot
//! express is a place the reviewer should know about.
//!
//! Coordinates come as text — `lon,lat[,alt]` tuples separated by whitespace, wrapped across
//! lines by every exporter that emits more than a hundred points — so the tuple list is split on
//! whitespace, not on commas.
//!
//! Extended data (the `Data name="…"><value>` pairs every GIS export adds) becomes properties, so
//! a `category` in a KML lands where the pipeline looks for one.

use std::io::{BufReader, Read};

use quick_xml::events::Event;
use quick_xml::Reader;

use super::{feature_json, line_string, point, polygon, properties, AdapterError};

/// A placemark being assembled.
#[derive(Default)]
struct Pending {
    open: bool,
    name: String,
    description: String,
    /// Attribute-value pairs from `ExtendedData`.
    extended: Vec<(String, String)>,
    /// The `Data` element's `name` attribute, while its `<value>` is being read.
    data_name: Option<String>,
    in_value: bool,
    /// The text of a `<coordinates>` element, which can arrive in several chunks.
    coordinates: String,
    in_coordinates: bool,
    /// Which geometry element is open, so a nested one is refused rather than merged.
    geometry: Option<&'static str>,
    /// The ring currently being built — successive `<LinearRing>`s are outer then holes.
    rings: Vec<Vec<[f64; 2]>>,
    path: Vec<[f64; 2]>,
    fixed: Option<[f64; 2]>,
}

impl Pending {
    fn finish(&mut self) -> Result<Option<Vec<u8>>, AdapterError> {
        if !self.open {
            return Ok(None);
        }
        let name = std::mem::take(&mut self.name);
        let description = std::mem::take(&mut self.description);
        let extended = std::mem::take(&mut self.extended);
        let rings = std::mem::take(&mut self.rings);
        let path = std::mem::take(&mut self.path);
        let fixed = self.fixed.take();
        let geometry_kind = self.geometry.take();
        self.open = false;

        let geometry = match (geometry_kind, fixed) {
            (Some("Point"), Some([longitude, latitude])) => point(longitude, latitude),
            (Some("LineString"), _) => {
                if path.len() < 2 {
                    return Err(AdapterError::Malformed(format!(
                        "a placemark named {name:?} has a LineString of {} point(s)",
                        path.len()
                    )));
                }
                line_string(path)
            }
            (Some("Polygon"), _) => {
                if rings.is_empty() {
                    return Err(AdapterError::Malformed(format!(
                        "a placemark named {name:?} has a Polygon with no ring"
                    )));
                }
                polygon(rings)
            }
            // A placemark this adapter cannot express is a feature **with no geometry**, not a
            // failed run: `interpret` records `geometry.missing` against it, so it appears in
            // the reviewer's invalid list with the placemark's name instead of stopping the
            // import of everything after it.
            (Some(other), _) => {
                let mut pairs = extended;
                if !name.is_empty() {
                    pairs.push(("name".to_string(), name));
                }
                pairs.push(("geometryUnsupported".to_string(), other.to_string()));
                return Ok(Some(feature_json(
                    properties(pairs),
                    serde_json::Value::Null,
                    None,
                )));
            }
            (None, _) => {
                let mut pairs = extended;
                if !name.is_empty() {
                    pairs.push(("name".to_string(), name));
                }
                return Ok(Some(feature_json(
                    properties(pairs),
                    serde_json::Value::Null,
                    None,
                )));
            }
        };

        let mut pairs = extended;
        if !name.is_empty() {
            pairs.push(("name".to_string(), name));
        }
        if !description.is_empty() {
            pairs.push(("description".to_string(), description));
        }
        Ok(Some(feature_json(properties(pairs), geometry, None)))
    }
}

pub fn features(
    reader: Box<dyn Read + Send>,
) -> impl Iterator<Item = Result<Vec<u8>, AdapterError>> {
    KmlFeatures {
        reader: {
            let mut parser = Reader::from_reader(BufReader::new(reader));
            parser.config_mut().trim_text(true);
            parser
        },
        buffer: Vec::new(),
        pending: Pending::default(),
        text_stack: Vec::new(),
        saw_root: false,
        finished: false,
    }
}

struct KmlFeatures {
    reader: Reader<BufReader<Box<dyn Read + Send>>>,
    buffer: Vec<u8>,
    pending: Pending,
    /// The elements whose text is being accumulated, innermost last.
    text_stack: Vec<&'static str>,
    /// Whether a `<kml>` element was seen: the one structural check a lenient XML reader needs.
    saw_root: bool,
    finished: bool,
}

impl KmlFeatures {
    /// Turns the tuple list of a `coordinates` element into points.
    fn take_coordinates(&mut self) -> Result<Vec<[f64; 2]>, AdapterError> {
        let text = std::mem::take(&mut self.pending.coordinates);
        // Tuples are separated by whitespace and components by commas, but exporters write
        // `lon, lat, ele` with a space after each comma. Removing whitespace *after* a comma
        // keeps the tuple separators and drops the noise.
        let mut compact = String::with_capacity(text.len());
        let mut after_comma = false;
        for character in text.chars() {
            if character.is_whitespace() && after_comma {
                continue;
            }
            if !character.is_whitespace() {
                after_comma = character == ',';
            }
            compact.push(character);
        }
        let mut points = Vec::new();
        for tuple in compact.split_whitespace() {
            points.push(super::coordinates(tuple)?);
        }
        Ok(points)
    }
}

impl Iterator for KmlFeatures {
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
                            "the KML document is not well-formed XML: {error}"
                        ))));
                    }
                }
            };

            match event {
                Event::Start(start) => {
                    let name = local_name(start.name().as_ref());
                    if name == "kml" {
                        self.saw_root = true;
                    }
                    let data_name = attribute(&start, "name");
                    if let Err(error) =
                        on_start(&mut self.pending, &mut self.text_stack, &name, data_name)
                    {
                        self.finished = true;
                        return Some(Err(error));
                    }
                }
                Event::Empty(start) => {
                    // A self-closing `<Data name="x"/>` has no `<value>` and contributes
                    // nothing; `<coordinates/>` is an empty tuple list.
                    let name = local_name(start.name().as_ref());
                    let data_name = attribute(&start, "name");
                    if name == "Data" {
                        self.pending.data_name = data_name;
                    } else if let Err(error) =
                        on_start(&mut self.pending, &mut self.text_stack, &name, data_name)
                    {
                        self.finished = true;
                        return Some(Err(error));
                    }
                }
                Event::End(end) => {
                    let name = local_name(end.name().as_ref());
                    match name.as_str() {
                        "Placemark" => match self.pending.finish() {
                            Ok(Some(feature)) => return Some(Ok(feature)),
                            Ok(None) => {}
                            Err(error) => {
                                self.finished = true;
                                return Some(Err(error));
                            }
                        },
                        "coordinates" => {
                            self.pending.in_coordinates = false;
                            let points = match self.take_coordinates() {
                                Ok(points) => points,
                                Err(error) => {
                                    self.finished = true;
                                    return Some(Err(error));
                                }
                            };
                            match self.pending.geometry {
                                Some("Point") => {
                                    if let Some(first) = points.first() {
                                        self.pending.fixed = Some(*first);
                                    }
                                }
                                Some("LineString") => self.pending.path.extend(points),
                                Some("Polygon") => {
                                    if !points.is_empty() {
                                        self.pending.rings.push(points);
                                    }
                                }
                                _ => {}
                            }
                        }
                        "value" => self.pending.in_value = false,
                        other => {
                            if let Some(position) =
                                self.text_stack.iter().rposition(|entry| *entry == other)
                            {
                                self.text_stack.truncate(position);
                            }
                        }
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
                    if self.pending.in_coordinates {
                        self.pending.coordinates.push_str(&value);
                    } else if self.pending.in_value {
                        if let Some(name) = self.pending.data_name.take() {
                            self.pending.extended.push((name, value));
                        }
                    } else if let Some(target) = self.text_stack.last() {
                        match *target {
                            "name" => self.pending.name.push_str(&value),
                            "description" => self.pending.description.push_str(&value),
                            _ => {}
                        }
                    }
                }
                Event::Eof => {
                    self.finished = true;
                    if !self.saw_root {
                        return Some(Err(AdapterError::Malformed(
                            "the file has no <kml> element: it is not a KML document (an XML \
                             parser accepts plain text, so this is checked rather than assumed)"
                                .to_string(),
                        )));
                    }
                    if self.pending.open {
                        return Some(Err(AdapterError::Malformed(
                            "the KML document ended inside a Placemark".to_string(),
                        )));
                    }
                    return None;
                }
                _ => {}
            }
        }
    }
}

/// Applies a start tag.
fn on_start(
    pending: &mut Pending,
    text_stack: &mut Vec<&'static str>,
    name: &str,
    data_name: Option<String>,
) -> Result<(), AdapterError> {
    match name {
        "Placemark" => {
            *pending = Pending {
                open: true,
                ..Pending::default()
            }
        }
        "Point" | "LineString" | "Polygon" => {
            if pending.geometry.is_some() {
                // `MultiGeometry` wraps several of these. Refusing the second is what makes
                // the refusal above reachable instead of silently keeping the first.
                return Err(AdapterError::Malformed(
                    "a placemark has more than one geometry; MultiGeometry is not supported"
                        .to_string(),
                ));
            }
            pending.geometry = Some(match name {
                "Point" => "Point",
                "LineString" => "LineString",
                _ => "Polygon",
            });
        }
        "MultiGeometry" => pending.geometry = Some("MultiGeometry"),
        "coordinates" => {
            pending.in_coordinates = true;
            pending.coordinates.clear();
        }
        "Data" => pending.data_name = data_name,
        "value" => pending.in_value = true,
        "name" => text_stack.push("name"),
        "description" => text_stack.push("description"),
        _ => {}
    }
    Ok(())
}

fn attribute(start: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    start.attributes().flatten().find_map(|attribute| {
        (attribute.key.as_ref() == key.as_bytes())
            .then(|| String::from_utf8_lossy(&attribute.value).to_string())
    })
}

fn local_name(name: &[u8]) -> String {
    let name = name.rsplit(|byte| *byte == b':').next().unwrap_or(name);
    String::from_utf8_lossy(name).to_string()
}
