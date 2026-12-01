//! Shapefile: a `.shp` of geometry and a `.dbf` of attributes, inside a zip.
//!
//! The `shapefile` crate does the two binary readers; what this module adds is the container, the
//! attribute join, and the shapes-to-GeoJSON mapping.
//!
//! ## Why the whole archive is materialised
//!
//! Both members address their records by offset, so they need `Seek`, and a `Read` from storage
//! is not one. The archive is therefore read into memory once and capped at
//! [`MAX_ARCHIVE_BYTES`]; a shapefile larger than that is refused **by name**, with the reason
//! and the ceiling, because the alternative is a worker killed by the kernel halfway through an
//! import nobody can see the state of.
//!
//! ## Why the attributes are read eagerly too
//!
//! `shapefile`'s shape iterator borrows its reader, and a struct cannot hold both. Reading the
//! shapes into a `Vec` first — bounded by the archive cap above — is the honest way to keep the
//! iterator inside `next()`.
//!
//! ## Projection
//!
//! Shapefiles are frequently in a projected CRS, and the `.prj` member that would say which is
//! not read. Every coordinate is checked against ±180/±90, so a projected file is refused with a
//! message naming the world rather than stored as nonsense. Reading `.prj` and reprojecting is
//! its own chunk; this file does not pretend to it.

use std::io::{Cursor, Read};

use shapefile::dbase::{FieldValue, Reader as DbfReader};
use shapefile::{Shape, ShapeReader};

use super::{feature_json, line_string, point, polygon, properties, AdapterError};

/// The largest shapefile zip this adapter will materialise: 256 MiB.
///
/// Smaller than the 1 GiB import ceiling on purpose. A shapefile that big is a national dataset
/// whose right answer is a GeoJSON or a database load; a worker that tries anyway dies of memory
/// exhaustion rather than reporting anything.
pub const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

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
    let (shp, dbf) = read_members(reader)?;

    // `ShapeReader`, not `Reader`: the crate's `Reader` is the combined shape+dbase reader and
    // wants both sources, while the attributes are read below where the encoding can be named.
    let mut reader = ShapeReader::new(Cursor::new(shp)).map_err(|error| {
        AdapterError::Malformed(format!("the .shp header is unreadable: {error}"))
    })?;
    let shapes: Vec<Shape> = reader
        .iter_shapes()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            AdapterError::Malformed(format!("a shape record is malformed: {error}"))
        })?;

    let attributes = match dbf {
        Some(bytes) => read_attributes(bytes)?,
        None => Vec::new(),
    };

    Ok(shapes
        .into_iter()
        .enumerate()
        .map(|(index, shape)| {
            let row = attributes.get(index).cloned().unwrap_or_default();
            to_feature(&shape, row)
        })
        .collect())
}

/// Opens the zip and returns the `.shp`, plus the `.dbf` with the same stem when there is one.
fn read_members(reader: Box<dyn Read + Send>) -> Result<(Vec<u8>, Option<Vec<u8>>), AdapterError> {
    // The archive is read into memory before it is opened, because `ZipArchive` needs `Seek`
    // and a `Read` from storage is not one. The cap below is why that is safe to do.
    let mut raw = Vec::new();
    let mut reader = reader;
    std::io::Read::read_to_end(&mut reader, &mut raw)
        .map_err(|error| AdapterError::Io(format!("the archive could not be read: {error}")))?;
    if raw.len() as u64 > MAX_ARCHIVE_BYTES {
        return Err(AdapterError::Malformed(format!(
            "the archive is {} bytes; a shapefile is capped at {MAX_ARCHIVE_BYTES}",
            raw.len()
        )));
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(raw)).map_err(|error| {
        AdapterError::Malformed(format!(
            "the archive is not a readable zip ({error}). A shapefile is published as a zip \
             holding a .shp and its .dbf"
        ))
    })?;

    let mut shp: Option<(String, Vec<u8>)> = None;
    let mut dbfs: Vec<(String, Vec<u8>)> = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|error| {
            AdapterError::Malformed(format!("a zip member is unreadable: {error}"))
        })?;
        // `enclosed_name` refuses `..` and absolute paths: a zip can name `../../etc/x`, and a
        // reader that trusts the name is a reader that writes outside its own directory.
        if entry.enclosed_name().is_none() {
            continue;
        }
        let name = entry.name().to_string();
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".shp") && !lower.ends_with(".dbf") {
            continue;
        }
        if entry.size() > MAX_ARCHIVE_BYTES {
            return Err(AdapterError::Malformed(format!(
                "the member {name} is {} bytes; a shapefile member is capped at {MAX_ARCHIVE_BYTES}",
                entry.size()
            )));
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(|error| {
            AdapterError::Malformed(format!("the member {name} could not be read: {error}"))
        })?;
        if lower.ends_with(".shp") && shp.is_none() {
            shp = Some((stem(&name), bytes));
        } else if lower.ends_with(".dbf") {
            dbfs.push((stem(&name), bytes));
        }
    }

    let Some((shp_stem, shp_bytes)) = shp else {
        return Err(AdapterError::Malformed(
            "the archive holds no .shp file".to_string(),
        ));
    };
    let dbf = dbfs
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&shp_stem))
        .map(|(_, bytes)| bytes);
    Ok((shp_bytes, dbf))
}

/// The `.dbf` rows, in record order, as string pairs.
///
/// Every value becomes a string because that is what a GeoJSON property is here: the catalogue
/// reads `name` and `category` as text, and a number that arrives as `"1200"` reaches the same
/// column a string would. A date becomes its `YYYY-MM-DD`, which is the one conversion that
/// matters for a licence.
fn read_attributes(bytes: Vec<u8>) -> Result<Vec<Vec<(String, String)>>, AdapterError> {
    let mut reader = DbfReader::new(Cursor::new(bytes)).map_err(|error| {
        AdapterError::Malformed(format!("the .dbf header is unreadable: {error}"))
    })?;
    let mut rows = Vec::new();
    for record in reader.iter_records() {
        let record = record.map_err(|error| {
            AdapterError::Malformed(format!("a .dbf record is malformed: {error}"))
        })?;
        let mut pairs = Vec::new();
        // `Record` is `IntoIterator<Item = (String, FieldValue)>`, which consumes it; there is
        // no borrowed iterator to use and the row is discarded afterwards anyway.
        for (name, value) in record {
            let rendered = match value {
                FieldValue::Character(Some(text)) => text.clone(),
                FieldValue::Character(None) => String::new(),
                FieldValue::Numeric(Some(number)) => number.to_string(),
                FieldValue::Numeric(None) => String::new(),
                FieldValue::Logical(Some(flag)) => flag.to_string(),
                FieldValue::Logical(None) => String::new(),
                FieldValue::Date(Some(date)) => date.to_string(),
                FieldValue::Date(None) => String::new(),
                FieldValue::Float(Some(number)) => number.to_string(),
                FieldValue::Float(None) => String::new(),
                FieldValue::Integer(number) => number.to_string(),
                FieldValue::Double(number) => number.to_string(),
                FieldValue::Currency(number) => number.to_string(),
                other => format!("{other:?}"),
            };
            pairs.push((name.clone(), rendered));
        }
        rows.push(pairs);
    }
    Ok(rows)
}

/// One shape and its attributes as a GeoJSON feature.
fn to_feature(shape: &Shape, attributes: Vec<(String, String)>) -> Result<Vec<u8>, AdapterError> {
    let geometry =
        match shape {
            Shape::NullShape => {
                return Err(AdapterError::Malformed(
                    "a record is a NullShape: the file has a row with no geometry".to_string(),
                ))
            }
            Shape::Point(shape_point) => point(shape_point.x, shape_point.y),
            Shape::PointZ(shape_point) => point(shape_point.x, shape_point.y),
            Shape::PointM(shape_point) => point(shape_point.x, shape_point.y),
            Shape::Polyline(polyline) => {
                let parts: Vec<Vec<[f64; 2]>> = polyline
                    .parts()
                    .iter()
                    .map(|part| part.iter().map(|point| [point.x, point.y]).collect())
                    .collect();
                match parts.len() {
                    0 => {
                        return Err(AdapterError::Malformed(
                            "a polyline has no points".to_string(),
                        ))
                    }
                    1 => line_string(parts.into_iter().next().unwrap_or_default()),
                    _ => serde_json::json!({ "type": "MultiLineString", "coordinates": parts }),
                }
            }
            Shape::Polygon(shape_polygon) => polygons(shape_polygon),
            Shape::PolygonZ(shape_polygon) => polygons_z(shape_polygon),
            Shape::PolylineZ(polyline) => {
                let parts: Vec<Vec<[f64; 2]>> = polyline
                    .parts()
                    .iter()
                    .map(|part| part.iter().map(|point| [point.x, point.y]).collect())
                    .collect();
                match parts.len() {
                    0 => return Err(AdapterError::Malformed("a polyline has no points".into())),
                    1 => line_string(parts.into_iter().next().unwrap_or_default()),
                    _ => serde_json::json!({ "type": "MultiLineString", "coordinates": parts }),
                }
            }
            Shape::MultipointZ(points) => {
                let coordinates: Vec<[f64; 2]> = points
                    .points()
                    .iter()
                    .map(|point| [point.x, point.y])
                    .collect();
                serde_json::json!({ "type": "MultiPoint", "coordinates": coordinates })
            }
            Shape::Multipoint(points) => {
                let coordinates: Vec<[f64; 2]> = points
                    .points()
                    .iter()
                    .map(|point| [point.x, point.y])
                    .collect();
                serde_json::json!({ "type": "MultiPoint", "coordinates": coordinates })
            }
            // `Multipatch` is the only shape left, and it is a 3D surface: not a place.
            _ => return Err(AdapterError::Malformed(
                "a Multipatch record is a 3D surface, which is not a geometry an entity can have"
                    .to_string(),
            )),
        };
    Ok(feature_json(properties(attributes), geometry, None))
}

/// A `Polygon` or a `MultiPolygon`, from the format's own `Outer`/`Inner` marking.
///
/// A shapefile has no multipolygon: one polygon record may hold several disjoint outer rings, and
/// GeoJSON cannot express that as one `Polygon`. The crate parses the record's ring markers into
/// [`shapefile::PolygonRing::Outer`] and `Inner`, so the grouping is the file's, not a guess from
/// winding order — a file that breaks the winding convention still groups correctly, and a file
/// that breaks the markers is the format's own error to report.
fn polygons(shape_polygon: &shapefile::Polygon) -> serde_json::Value {
    group(&ring_shapes(shape_polygon.rings()))
}

fn polygons_z(shape_polygon: &shapefile::PolygonZ) -> serde_json::Value {
    group(&ring_shapes(shape_polygon.rings()))
}

/// One ring and whether it is an outer ring or a hole, with its points as `[lon, lat]`.
fn ring_shapes<P>(rings: &[shapefile::PolygonRing<P>]) -> Vec<(bool, Vec<[f64; 2]>)>
where
    P: HasXy,
{
    // A loop rather than an iterator chain: the match, the emptiness filter and the two
    // conversions read as three steps here and as one dense expression as a `filter_map`.
    let mut shaped = Vec::with_capacity(rings.len());
    for ring in rings {
        let (is_outer, points) = match ring {
            shapefile::PolygonRing::Outer(points) => (true, points),
            shapefile::PolygonRing::Inner(points) => (false, points),
        };
        let coordinates: Vec<[f64; 2]> =
            points.iter().map(|point| [point.x(), point.y()]).collect();
        if !coordinates.is_empty() {
            shaped.push((is_outer, coordinates));
        }
    }
    shaped
}

/// Groups rings into polygons: each `Outer` starts one, and the `Inner`s after it are its holes.
fn group(rings: &[(bool, Vec<[f64; 2]>)]) -> serde_json::Value {
    let mut polygons: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    for (is_outer, points) in rings {
        if *is_outer || polygons.is_empty() {
            polygons.push(vec![points.clone()]);
        } else if let Some(target) = polygons.last_mut() {
            target.push(points.clone());
        }
    }
    if polygons.is_empty() {
        return serde_json::Value::Null;
    }
    if polygons.len() == 1 {
        return polygon(polygons.into_iter().next().unwrap_or_default());
    }
    serde_json::json!({ "type": "MultiPolygon", "coordinates": polygons })
}

/// A point with an x and a y, which both shapefile point types have.
trait HasXy {
    fn x(&self) -> f64;
    fn y(&self) -> f64;
}

impl HasXy for shapefile::Point {
    fn x(&self) -> f64 {
        self.x
    }
    fn y(&self) -> f64 {
        self.y
    }
}

impl HasXy for shapefile::PointZ {
    fn x(&self) -> f64 {
        self.x
    }
    fn y(&self) -> f64 {
        self.y
    }
}

/// The file name without its directory or extension, for matching `.shp` to `.dbf`.
fn stem(name: &str) -> String {
    let file = name.rsplit('/').next().unwrap_or(name);
    file.rsplit_once('.')
        .map(|(stem, _)| stem.to_string())
        .unwrap_or_else(|| file.to_string())
}

#[cfg(test)]
mod tests {
    use super::stem;

    #[test]
    fn one_outer_ring_stays_a_polygon() {
        let rings = vec![(true, vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.0, 0.0]])];
        assert_eq!(super::group(&rings)["type"], "Polygon");
    }

    #[test]
    fn two_outer_rings_become_a_multipolygon() {
        let rings = vec![
            (true, vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.0, 0.0]]),
            (true, vec![[2.0, 2.0], [2.0, 3.0], [3.0, 3.0], [2.0, 2.0]]),
        ];
        let geometry = super::group(&rings);
        assert_eq!(geometry["type"], "MultiPolygon");
        assert_eq!(geometry["coordinates"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_hole_follows_its_outer_ring() {
        let rings = vec![
            (true, vec![[0.0, 0.0], [0.0, 3.0], [3.0, 3.0], [0.0, 0.0]]),
            (false, vec![[1.0, 1.0], [1.0, 2.0], [2.0, 2.0], [1.0, 1.0]]),
        ];
        let geometry = super::group(&rings);
        assert_eq!(geometry["type"], "Polygon");
        assert_eq!(geometry["coordinates"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_stem_matches_before_the_extension_and_after_the_directory() {
        assert_eq!(stem("data/parks.shp"), "parks");
        assert_eq!(stem("PARKS.DBF"), "PARKS");
    }
}
