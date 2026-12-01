use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

use crate::io;
use crate::model::CityJsonDocument;

#[derive(Debug, Clone)]
pub struct OpReport {
    pub summary: String,
    #[allow(dead_code)]
    pub affected: usize,
    pub is_error: bool,
}

pub fn remove_attribute(doc: &mut CityJsonDocument, attr_name: &str) -> OpReport {
    let mut count = 0;
    for (_id, obj) in io::get_all_city_objects_mut(doc) {
        if let Some(attrs) = obj.get_mut("attributes").and_then(|v| v.as_object_mut()) {
            if attrs.remove(attr_name).is_some() {
                count += 1;
            }
        }
    }
    OpReport {
        summary: format!("Removed attribute '{}' from {} object(s)", attr_name, count),
        affected: count,
        is_error: count == 0,
    }
}

/// Attribute names may contain letters, digits and the separators commonly
/// used in CityJSON/Roofer datasets (e.g. `+roof-total-area`, `b3_volume`).
pub fn is_valid_attribute_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_' | '.' | ':'))
}

pub fn rename_attribute(doc: &mut CityJsonDocument, old_name: &str, new_name: &str) -> OpReport {
    if old_name == new_name {
        return OpReport {
            summary: "Old and new names are identical".to_string(),
            affected: 0,
            is_error: true,
        };
    }
    if !is_valid_attribute_name(new_name) {
        return OpReport {
            summary: format!(
                "Invalid attribute name '{}': use only letters, digits and + - _ . :",
                new_name
            ),
            affected: 0,
            is_error: true,
        };
    }
    // Refuse to rename onto an existing attribute: it would silently overwrite
    // (drop) the values already stored under the target name.
    for (_id, obj) in io::get_all_city_objects(doc) {
        if let Some(attrs) = obj.get("attributes").and_then(|v| v.as_object()) {
            if attrs.contains_key(new_name) {
                return OpReport {
                    summary: format!(
                        "Cannot rename to '{}': an attribute with that name already exists",
                        new_name
                    ),
                    affected: 0,
                    is_error: true,
                };
            }
        }
    }
    let mut count = 0;
    for (_id, obj) in io::get_all_city_objects_mut(doc) {
        if let Some(attrs) = obj.get_mut("attributes").and_then(|v| v.as_object_mut()) {
            if let Some(val) = attrs.remove(old_name) {
                attrs.insert(new_name.to_string(), val);
                count += 1;
            }
        }
    }
    OpReport {
        summary: format!(
            "Renamed attribute '{}' → '{}' in {} object(s)",
            old_name, new_name, count
        ),
        affected: count,
        is_error: count == 0,
    }
}

pub fn add_attributes_from_csv(doc: &mut CityJsonDocument, csv_content: &str) -> OpReport {
    let first_line = csv_content.lines().next().unwrap_or("");
    let delim = if first_line.matches(';').count() > first_line.matches(',').count() {
        b';'
    } else {
        b','
    };

    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(delim)
        .from_reader(csv_content.as_bytes());

    let headers = match rdr.headers() {
        Ok(h) => h.clone(),
        Err(e) => {
            return OpReport {
                summary: format!("Failed to read CSV headers: {}", e),
                affected: 0,
                is_error: true,
            }
        }
    };

    if headers.len() < 2 {
        return OpReport {
            summary: "CSV must have an ID column followed by at least one attribute column"
                .to_string(),
            affected: 0,
            is_error: true,
        };
    }
    if headers.get(0).map(|h| h.trim().is_empty()).unwrap_or(true) {
        return OpReport {
            summary: "CSV first column must contain CityObject IDs".to_string(),
            affected: 0,
            is_error: true,
        };
    }
    let mut seen_names: HashSet<&str> = HashSet::new();
    for name in headers.iter().skip(1) {
        if !is_valid_attribute_name(name) {
            return OpReport {
                summary: format!(
                    "Invalid attribute column '{}': use only letters, digits and + - _ . :",
                    name
                ),
                affected: 0,
                is_error: true,
            };
        }
        if !seen_names.insert(name) {
            return OpReport {
                summary: format!("Duplicate attribute column '{}'", name),
                affected: 0,
                is_error: true,
            };
        }
    }

    let attr_names: Vec<String> = headers.iter().skip(1).map(|s| s.to_string()).collect();

    // Read every row first, keyed by CityObject id. Previously the code scanned
    // all objects for every row (O(rows × objects)), which was very slow and
    // crashed the WASM build on large CSVs.
    let mut rows: HashMap<String, Vec<String>> = HashMap::new();
    let mut row_order: Vec<String> = Vec::new();
    let mut error_count = 0;
    let mut errors = Vec::new();

    for (row_idx, result) in rdr.records().enumerate() {
        let record = match result {
            Ok(r) => r,
            Err(e) => {
                errors.push(format!("Row {}: {}", row_idx + 2, e));
                error_count += 1;
                continue;
            }
        };

        let obj_id = record.get(0).unwrap_or_default().to_string();
        if obj_id.is_empty() {
            errors.push(format!("Row {}: missing CityObject id", row_idx + 2));
            error_count += 1;
            continue;
        }
        let values: Vec<String> = (0..attr_names.len())
            .map(|i| record.get(i + 1).unwrap_or_default().to_string())
            .collect();
        if rows.insert(obj_id.clone(), values).is_none() {
            row_order.push(obj_id);
        }
    }

    // Apply all rows in a single pass over the CityObjects.
    let mut updated_count = 0;
    let mut matched: HashSet<String> = HashSet::new();
    for (id, obj) in io::get_all_city_objects_mut(doc) {
        let values = match rows.get(&id) {
            Some(v) => v,
            None => continue,
        };
        matched.insert(id.clone());

        let plain_attrs = obj.get_mut("attributes").and_then(|v| v.as_object_mut());
        if let Some(attrs) = plain_attrs {
            for (i, attr_name) in attr_names.iter().enumerate() {
                let val = parse_csv_value(values.get(i).map(String::as_str).unwrap_or(""));
                attrs.insert(attr_name.clone(), val);
            }
        } else {
            let mut new_attrs = Map::new();
            for (i, attr_name) in attr_names.iter().enumerate() {
                let val = parse_csv_value(values.get(i).map(String::as_str).unwrap_or(""));
                new_attrs.insert(attr_name.clone(), val);
            }
            obj.as_object_mut()
                .map(|m| m.insert("attributes".to_string(), Value::Object(new_attrs)));
        }
        updated_count += 1;
    }

    // Rows referring to CityObjects that do not exist in the document.
    for id in &row_order {
        if !matched.contains(id) {
            errors.push(format!("CityObject '{}' not found", id));
            error_count += 1;
        }
    }

    let mut summary = format!("Added attributes to {} object(s) from CSV", updated_count,);
    if error_count > 0 {
        summary.push_str(&format!("\n{} error(s):", error_count));
        for e in errors {
            summary.push_str(&format!("\n  {}", e));
        }
    }

    OpReport {
        summary,
        affected: updated_count,
        is_error: updated_count == 0,
    }
}

pub fn roofer2multiroofs(doc: &mut CityJsonDocument) -> OpReport {
    if !doc.features.is_empty() {
        let collapsed = io::collapse(doc);
        doc.header = collapsed.as_object().cloned().unwrap_or_default();
        doc.features.clear();
    }

    let scale: [f64; 3] = doc
        .header
        .get("transform")
        .and_then(|t| t.as_object())
        .and_then(|t| t.get("scale"))
        .and_then(|v| v.as_array())
        .map(|a| {
            let s0 = a.first().and_then(|v| v.as_f64()).unwrap_or(1.0);
            let s1 = a.get(1).and_then(|v| v.as_f64()).unwrap_or(1.0);
            let s2 = a.get(2).and_then(|v| v.as_f64()).unwrap_or(1.0);
            [s0, s1, s2]
        })
        .unwrap_or([1.0, 1.0, 1.0]);
    let translate: [f64; 3] = doc
        .header
        .get("transform")
        .and_then(|t| t.as_object())
        .and_then(|t| t.get("translate"))
        .and_then(|v| v.as_array())
        .map(|a| {
            let t0 = a.first().and_then(|v| v.as_f64()).unwrap_or(0.0);
            let t1 = a.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let t2 = a.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0);
            [t0, t1, t2]
        })
        .unwrap_or([0.0, 0.0, 0.0]);
    let vertices_arr: Vec<Value> = doc
        .header
        .get("vertices")
        .and_then(|v| v.as_array())
        .map(|a| a.clone())
        .unwrap_or_default();

    let city_objects = doc
        .header
        .get_mut("CityObjects")
        .and_then(|v| v.as_object_mut());

    let city_objects = match city_objects {
        Some(c) => c,
        None => {
            return OpReport {
                summary: "No CityObjects in file".to_string(),
                affected: 0,
                is_error: true,
            }
        }
    };

    let part_ids: Vec<String> = city_objects
        .iter()
        .filter(|(_, v)| v.get("type").and_then(|t| t.as_str()) == Some("BuildingPart"))
        .map(|(k, _)| k.clone())
        .collect();

    if part_ids.is_empty() {
        return OpReport {
            summary: "No BuildingPart objects found".to_string(),
            affected: 0,
            is_error: true,
        };
    }

    let mut parent_to_children: HashMap<String, Vec<String>> = HashMap::new();
    for id in &part_ids {
        if let Some(obj) = city_objects.get(id) {
            if let Some(parents) = obj.get("parents").and_then(|v| v.as_array()) {
                for p in parents {
                    if let Some(pid) = p.as_str() {
                        parent_to_children
                            .entry(pid.to_string())
                            .or_default()
                            .push(id.clone());
                    }
                }
            }
        }
    }

    let mut parent_geometries: HashMap<String, Vec<Value>> = HashMap::new();
    for (parent_id, child_ids) in &parent_to_children {
        let mut geoms = Vec::new();
        for cid in child_ids {
            if let Some(child) = city_objects.get(cid) {
                if let Some(arr) = child.get("geometry").and_then(|v| v.as_array()) {
                    geoms.extend(arr.iter().cloned());
                }
            }
        }
        parent_geometries.insert(parent_id.clone(), geoms);
    }

    for (parent_id, new_geoms) in &parent_geometries {
        if let Some(parent) = city_objects.get_mut(parent_id) {
            if let Some(geoms) = parent.get_mut("geometry").and_then(|v| v.as_array_mut()) {
                geoms.retain(|g| g.get("lod").and_then(|v| v.as_str()) != Some("0"));
                geoms.extend(new_geoms.iter().cloned());
            } else {
                if !new_geoms.is_empty() {
                    parent
                        .as_object_mut()
                        .map(|m| m.insert("geometry".to_string(), Value::Array(new_geoms.clone())));
                }
            }
            parent.as_object_mut().map(|m| m.remove("children"));
        }
    }

    for id in &part_ids {
        city_objects.remove(id);
    }

    for (_id, obj) in city_objects.iter_mut() {
        let roof_area = compute_roof_area(obj, &vertices_arr, &scale, &translate);
        if roof_area > 0.0 {
            let attrs = obj.get_mut("attributes").and_then(|v| v.as_object_mut());
            if let Some(attrs) = attrs {
                attrs.insert(
                    "+roof-total-area".to_string(),
                    serde_json::json!((roof_area * 1000.0).round() / 1000.0),
                );
            } else {
                let mut new_attrs = Map::new();
                new_attrs.insert(
                    "+roof-total-area".to_string(),
                    serde_json::json!((roof_area * 1000.0).round() / 1000.0),
                );
                obj.as_object_mut()
                    .map(|m| m.insert("attributes".to_string(), Value::Object(new_attrs)));
            }
        }
    }

    let mut rename_count = 0;
    for (_id, obj) in city_objects.iter_mut() {
        if let Some(attrs) = obj.get_mut("attributes").and_then(|v| v.as_object_mut()) {
            if let Some(val) = attrs.remove("b3_volume") {
                attrs.insert("+building-volume".to_string(), val);
                rename_count += 1;
            }
        }
    }

    let ext_name = "multiroofs";
    let ext_value = serde_json::json!({
        "url": "https://raw.githubusercontent.com/MultiRoofs/cityjson-extension/refs/heads/main/multiroofs.ext.json",
        "version": "0.2.0"
    });

    if let Some(exts) = doc
        .header
        .get_mut("extensions")
        .and_then(|v| v.as_object_mut())
    {
        if !exts.contains_key(ext_name) {
            exts.insert(ext_name.to_string(), ext_value);
        }
    } else {
        let mut exts = Map::new();
        exts.insert(ext_name.to_string(), ext_value);
        doc.header
            .insert("extensions".to_string(), Value::Object(exts));
    }

    let summary = format!(
        "Roofer→MultiRoofs: merged {} BuildingPart(s), removed lod=0 geometry, renamed {} attribute(s), added +roof-total-area, added extension",
        part_ids.len(),
        rename_count,
    );

    OpReport {
        summary,
        affected: part_ids.len(),
        is_error: part_ids.is_empty(),
    }
}

fn compute_roof_area(
    obj: &Value,
    vertices: &[Value],
    scale: &[f64; 3],
    translate: &[f64; 3],
) -> f64 {
    let geoms = match obj.get("geometry").and_then(|v| v.as_array()) {
        Some(g) => g,
        None => return 0.0,
    };
    let mut total = 0.0;
    for geom in geoms {
        let geom_type = geom.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let semantics = match geom.get("semantics").and_then(|v| v.as_object()) {
            Some(s) => s,
            None => continue,
        };
        let surfaces = match semantics.get("surfaces").and_then(|v| v.as_array()) {
            Some(s) => s,
            None => continue,
        };
        let values = match semantics.get("values").and_then(|v| v.as_array()) {
            Some(v) => v,
            None => continue,
        };
        let boundaries = match geom.get("boundaries").and_then(|v| v.as_array()) {
            Some(b) => b,
            None => continue,
        };

        let roof_surface_indices: Vec<usize> = surfaces
            .iter()
            .enumerate()
            .filter(|(_, s)| s.get("type").and_then(|t| t.as_str()) == Some("RoofSurface"))
            .map(|(i, _)| i)
            .collect();

        if roof_surface_indices.is_empty() {
            continue;
        }

        match geom_type {
            "Solid" | "MultiSurface" | "CompositeSurface" => {
                let num_shells = if geom_type == "Solid" {
                    boundaries.len()
                } else {
                    1
                };

                for shell_idx in 0..num_shells {
                    let faces = if geom_type == "Solid" {
                        match boundaries[shell_idx].as_array() {
                            Some(f) => f.clone(),
                            None => continue,
                        }
                    } else {
                        let all_faces: Vec<Value> = boundaries.iter().cloned().collect();
                        all_faces
                    };

                    let shell_values: Vec<Value> = if geom_type == "Solid" {
                        match values.get(shell_idx).and_then(|v| v.as_array()) {
                            Some(arr) => arr.to_vec(),
                            None => vec![],
                        }
                    } else {
                        values.to_vec()
                    };

                    for (face_idx, face) in faces.iter().enumerate() {
                        let sem_idx = match shell_values.get(face_idx) {
                            Some(v) => v.as_i64().unwrap_or(-1) as usize,
                            None => continue,
                        };
                        if !roof_surface_indices.contains(&sem_idx) {
                            continue;
                        }

                        let rings = match face.as_array() {
                            Some(r) => r,
                            None => continue,
                        };
                        if rings.is_empty() {
                            continue;
                        }

                        let outer_indices: Vec<usize> = match rings[0].as_array() {
                            Some(arr) => arr
                                .iter()
                                .filter_map(|v| v.as_i64().map(|n| n as usize))
                                .collect(),
                            None => continue,
                        };
                        let outer_area = ring_area_3d(&outer_indices, vertices, scale, translate);

                        let mut inner_area = 0.0;
                        for ring_idx in 1..rings.len() {
                            if let Some(arr) = rings[ring_idx].as_array() {
                                let indices: Vec<usize> = arr
                                    .iter()
                                    .filter_map(|v| v.as_i64().map(|n| n as usize))
                                    .collect();
                                inner_area += ring_area_3d(&indices, vertices, scale, translate);
                            }
                        }

                        total += (outer_area - inner_area).abs();
                    }
                }
            }
            _ => {}
        }
    }
    total
}

fn ring_area_3d(
    indices: &[usize],
    vertices: &[Value],
    scale: &[f64; 3],
    translate: &[f64; 3],
) -> f64 {
    if indices.len() < 3 {
        return 0.0;
    }
    let mut pts: Vec<[f64; 3]> = Vec::with_capacity(indices.len());
    for &idx in indices {
        if let Some(v) = vertices.get(idx).and_then(|v| v.as_array()) {
            let x = v.get(0).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[0] + translate[0];
            let y = v.get(1).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[1] + translate[1];
            let z = v.get(2).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[2] + translate[2];
            pts.push([x, y, z]);
        }
    }
    if pts.len() < 3 {
        return 0.0;
    }
    let mut cx = 0.0;
    let mut cy = 0.0;
    let mut cz = 0.0;
    for i in 0..pts.len() {
        let j = (i + 1) % pts.len();
        cx += pts[i][1] * pts[j][2] - pts[i][2] * pts[j][1];
        cy += pts[i][2] * pts[j][0] - pts[i][0] * pts[j][2];
        cz += pts[i][0] * pts[j][1] - pts[i][1] * pts[j][0];
    }
    0.5 * (cx * cx + cy * cy + cz * cz).sqrt()
}

fn ring_volume_contribution(
    indices: &[usize],
    vertices: &[Value],
    scale: &[f64; 3],
    translate: &[f64; 3],
) -> f64 {
    if indices.len() < 3 {
        return 0.0;
    }
    let n = if indices.len() > 1 && indices[0] == indices[indices.len() - 1] {
        indices.len() - 1
    } else {
        indices.len()
    };
    if n < 3 {
        return 0.0;
    }
    let get_pt = |idx: usize| -> Option<[f64; 3]> {
        let v = vertices.get(idx).and_then(|v| v.as_array())?;
        Some([
            v.get(0).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[0] + translate[0],
            v.get(1).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[1] + translate[1],
            v.get(2).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[2] + translate[2],
        ])
    };
    let p0 = match get_pt(indices[0]) {
        Some(p) => p,
        None => return 0.0,
    };
    let mut vol = 0.0;
    for i in 1..n - 1 {
        let b = match get_pt(indices[i]) {
            Some(p) => p,
            None => continue,
        };
        let c = match get_pt(indices[i + 1]) {
            Some(p) => p,
            None => continue,
        };
        // Use p0 as reference point for the tetrahedron.
        // u = b - p0 and w = c - p0 have small magnitude (span a single polygon),
        // so the cross product (u × w) involves much smaller numbers than
        // the origin-based formula (v1 × v2) which would span the entire mesh.
        let ux = b[0] - p0[0];
        let uy = b[1] - p0[1];
        let uz = b[2] - p0[2];
        let wx = c[0] - p0[0];
        let wy = c[1] - p0[1];
        let wz = c[2] - p0[2];
        // Scalar triple product: p0 · (u × w)
        let det =
            p0[0] * (uy * wz - uz * wy) + p0[1] * (uz * wx - ux * wz) + p0[2] * (ux * wy - uy * wx);
        vol += det;
    }
    vol / 6.0
}

fn compute_volume(obj: &Value, vertices: &[Value], scale: &[f64; 3], translate: &[f64; 3]) -> f64 {
    let geoms = match obj.get("geometry").and_then(|v| v.as_array()) {
        Some(g) => g,
        None => return 0.0,
    };
    let mut total = 0.0;
    for geom in geoms {
        let geom_type = geom.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let boundaries = match geom.get("boundaries").and_then(|v| v.as_array()) {
            Some(b) => b,
            None => continue,
        };
        match geom_type {
            "Solid" => {
                for shell in boundaries {
                    let faces = match shell.as_array() {
                        Some(f) => f,
                        None => continue,
                    };
                    for face in faces {
                        let rings = match face.as_array() {
                            Some(r) => r,
                            None => continue,
                        };
                        for ring in rings {
                            if let Some(arr) = ring.as_array() {
                                let indices: Vec<usize> = arr
                                    .iter()
                                    .filter_map(|v| v.as_i64().map(|n| n as usize))
                                    .collect();
                                total +=
                                    ring_volume_contribution(&indices, vertices, scale, translate);
                            }
                        }
                    }
                }
            }
            "CompositeSurface" => {
                for face in boundaries {
                    let rings = match face.as_array() {
                        Some(r) => r,
                        None => continue,
                    };
                    for ring in rings {
                        if let Some(arr) = ring.as_array() {
                            let indices: Vec<usize> = arr
                                .iter()
                                .filter_map(|v| v.as_i64().map(|n| n as usize))
                                .collect();
                            total += ring_volume_contribution(&indices, vertices, scale, translate);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    total.abs()
}

pub fn add_volume(doc: &mut CityJsonDocument) -> OpReport {
    if !doc.features.is_empty() {
        let collapsed = io::collapse(doc);
        doc.header = collapsed.as_object().cloned().unwrap_or_default();
        doc.features.clear();
    }

    let scale: [f64; 3] = doc
        .header
        .get("transform")
        .and_then(|t| t.as_object())
        .and_then(|t| t.get("scale"))
        .and_then(|v| v.as_array())
        .map(|a| {
            [
                a.first().and_then(|v| v.as_f64()).unwrap_or(1.0),
                a.get(1).and_then(|v| v.as_f64()).unwrap_or(1.0),
                a.get(2).and_then(|v| v.as_f64()).unwrap_or(1.0),
            ]
        })
        .unwrap_or([1.0, 1.0, 1.0]);
    let translate: [f64; 3] = doc
        .header
        .get("transform")
        .and_then(|t| t.as_object())
        .and_then(|t| t.get("translate"))
        .and_then(|v| v.as_array())
        .map(|a| {
            [
                a.first().and_then(|v| v.as_f64()).unwrap_or(0.0),
                a.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0),
                a.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0),
            ]
        })
        .unwrap_or([0.0, 0.0, 0.0]);
    let vertices: Vec<Value> = doc
        .header
        .get("vertices")
        .and_then(|v| v.as_array())
        .map(|a| a.clone())
        .unwrap_or_default();

    let city_objects = doc
        .header
        .get_mut("CityObjects")
        .and_then(|v| v.as_object_mut());

    let city_objects = match city_objects {
        Some(c) => c,
        None => {
            return OpReport {
                summary: "No CityObjects in file".to_string(),
                affected: 0,
                is_error: true,
            }
        }
    };

    let mut count = 0;
    for (_id, obj) in city_objects.iter_mut() {
        let volume = compute_volume(obj, &vertices, &scale, &translate);
        if volume > 0.0 {
            let attrs = obj.get_mut("attributes").and_then(|v| v.as_object_mut());
            if let Some(attrs) = attrs {
                attrs.insert(
                    "+building-volume".to_string(),
                    serde_json::json!((volume * 1000.0).round() / 1000.0),
                );
            } else {
                let mut new_attrs = Map::new();
                new_attrs.insert(
                    "+building-volume".to_string(),
                    serde_json::json!((volume * 1000.0).round() / 1000.0),
                );
                obj.as_object_mut()
                    .map(|m| m.insert("attributes".to_string(), Value::Object(new_attrs)));
            }
            count += 1;
        }
    }

    OpReport {
        summary: format!("Added +building-volume to {} object(s)", count),
        affected: count,
        is_error: count == 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io;

    #[test]
    fn test_parse_solar_date() {
        assert_eq!(parse_solar_date("21-03").unwrap(), (2025, 3, 21));
        assert_eq!(parse_solar_date("2025-03-21").unwrap(), (2025, 3, 21));
        assert_eq!(parse_solar_date("01-12").unwrap(), (2025, 12, 1));
        assert!(parse_solar_date("").is_err());
        assert!(parse_solar_date("32-01").is_err());
        assert!(parse_solar_date("29-02").is_err()); // 2025 is not a leap year
        assert!(parse_solar_date("2024-02-29").is_ok()); // 2024 is
        assert!(parse_solar_date("21-13").is_err());
        assert!(parse_solar_date("garbage").is_err());
    }

    #[test]
    fn test_add_roof_sun_hours() {
        let mut doc = io::read_file("../../data/3dbag_b2.city.json").unwrap();
        let report = add_roof_sun_hours(&mut doc, "21-03", Some((52.0, 4.37)));
        assert!(
            !report.is_error,
            "add_roof_sun_hours failed: {}",
            report.summary
        );
        assert!(report.affected > 0, "No roof surfaces processed");

        for (_id, obj) in io::get_all_city_objects(&doc) {
            let Some(geoms) = obj.get("geometry").and_then(|v| v.as_array()) else {
                continue;
            };
            for geom in geoms {
                let Some(semantics) = geom.get("semantics").and_then(|v| v.as_object()) else {
                    continue;
                };
                let Some(surfaces) = semantics.get("surfaces").and_then(|v| v.as_array()) else {
                    continue;
                };
                let Some(values) = semantics.get("values").and_then(|v| v.as_array()) else {
                    continue;
                };
                // Collect all roof-surface semantic indices used by this geometry.
                let mut used_roof_indices = std::collections::HashSet::new();
                let mut collect = |v: &Value| {
                    if let Some(i) = v.as_i64() {
                        if i >= 0 {
                            let ty = surfaces
                                .get(i as usize)
                                .and_then(|s| s.get("type"))
                                .and_then(|t| t.as_str());
                            if ty == Some("RoofSurface") {
                                used_roof_indices.insert(i as usize);
                            }
                        }
                    }
                };
                for v in values {
                    if let Some(arr) = v.as_array() {
                        for inner in arr {
                            collect(inner);
                        }
                    } else {
                        collect(v);
                    }
                }
                for (i, surface) in surfaces.iter().enumerate() {
                    let ty = surface.get("type").and_then(|t| t.as_str());
                    let has_attr = surface
                        .as_object()
                        .map(|s| s.contains_key("roof-sun-hours"))
                        .unwrap_or(false);
                    if ty == Some("RoofSurface") && used_roof_indices.contains(&i) {
                        let hours = surface
                            .get("roof-sun-hours")
                            .and_then(|v| v.as_f64())
                            .unwrap_or_else(|| panic!("RoofSurface {} missing roof-sun-hours", i));
                        assert!(
                            (0.0..=12.6).contains(&hours),
                            "sun hours {} out of range",
                            hours
                        );
                    } else {
                        assert!(!has_attr, "non-roof surface got roof-sun-hours");
                    }
                }
            }
        }
    }

    #[test]
    fn test_add_roof_irradiance() {
        let mut doc = io::read_file("../../data/3dbag_b2.city.json").unwrap();
        let report = add_roof_irradiance(&mut doc, "monthly", Some((52.0, 4.37)));
        assert!(
            !report.is_error,
            "add_roof_irradiance failed: {}",
            report.summary
        );
        assert!(report.affected > 0, "No roof surfaces processed");

        for (_id, obj) in io::get_all_city_objects(&doc) {
            let Some(geoms) = obj.get("geometry").and_then(|v| v.as_array()) else {
                continue;
            };
            for geom in geoms {
                let Some(surfaces) = geom
                    .get("semantics")
                    .and_then(|s| s.get("surfaces"))
                    .and_then(|v| v.as_array())
                else {
                    continue;
                };
                for surface in surfaces {
                    if surface.get("type").and_then(|t| t.as_str()) != Some("RoofSurface") {
                        continue;
                    }
                    let kwh = surface
                        .get("roof-irradiance")
                        .and_then(|v| v.as_f64())
                        .unwrap_or_else(|| panic!("RoofSurface missing roof-irradiance"));
                    assert!(
                        (0.0..=1400.0).contains(&kwh),
                        "irradiance {} kWh/m² out of plausible clear-sky range",
                        kwh
                    );
                    let hours = surface
                        .get("roof-sun-hours-year")
                        .and_then(|v| v.as_f64())
                        .unwrap_or_else(|| panic!("RoofSurface missing roof-sun-hours-year"));
                    assert!(
                        (0.0..=4400.0).contains(&hours),
                        "annual sun hours {} out of range",
                        hours
                    );
                    // Annual sun hours and irradiance must be consistent: a
                    // surface with zero sun cannot receive direct irradiance.
                    if hours <= 0.0 {
                        assert!(kwh <= 0.001, "irradiance {} without sun hours", kwh);
                    }
                }
            }
        }
    }

    #[test]
    fn test_add_roof_solar_invalid_input() {
        let mut doc = io::read_file("../../data/3dbag_b2.city.json").unwrap();
        let report = add_roof_sun_hours(&mut doc, "not-a-date", Some((52.0, 4.37)));
        assert!(report.is_error);
        let report = add_roof_sun_hours(&mut doc, "21-03", Some((120.0, 4.37)));
        assert!(report.is_error, "latitude out of range must fail");
        let report = add_roof_irradiance(&mut doc, "weekly", Some((52.0, 4.37)));
        assert!(report.is_error, "invalid mode must fail");
    }

    #[test]
    fn test_roofer2multiroofs() {
        let mut doc = io::read_file("../../data/roofer_output_b2.city.json").unwrap();
        let report = roofer2multiroofs(&mut doc);
        assert!(!report.is_error, "Operation failed: {}", report.summary);
        assert!(report.affected > 0, "No BuildingParts were processed");

        for (id, obj) in io::get_all_city_objects(&doc) {
            let ty = obj.get("type").and_then(|v| v.as_str()).unwrap();
            assert!(
                ty != "BuildingPart",
                "BuildingPart '{}' should have been removed",
                id
            );
        }

        let expected_ids = ["6", "20"];
        let mut found = std::collections::HashSet::new();
        for (id, obj) in io::get_all_city_objects(&doc) {
            found.insert(id.clone());
            assert!(
                obj.get("children").is_none(),
                "Object '{}' should have no children field",
                id
            );
            if let Some(geoms) = obj.get("geometry").and_then(|v| v.as_array()) {
                for g in geoms {
                    let lod = g.get("lod").and_then(|v| v.as_str()).unwrap();
                    assert_ne!(lod, "0", "Object '{}' has lod=0 geometry", id);
                }
                assert_eq!(
                    geoms.len(),
                    1,
                    "Object '{}' should have exactly 1 geometry",
                    id
                );
            }
        }
        for eid in &expected_ids {
            assert!(found.contains(*eid), "Expected object '{}' not found", eid);
        }

        let exts = doc.header.get("extensions").and_then(|v| v.as_object());
        assert!(exts.is_some(), "extensions should exist");
        let multiroofs = exts.unwrap().get("multiroofs").and_then(|v| v.as_object());
        assert!(multiroofs.is_some(), "multiroofs extension should exist");

        let mut expected_doc = io::read_file("../../data/roofer_corrected_b2.city.json").unwrap();
        let ext_val = doc.header.get("extensions").cloned();
        expected_doc
            .header
            .insert("extensions".to_string(), ext_val.unwrap());
        let result_json = serde_json::to_string_pretty(&io::collapse(&doc)).unwrap();
        let expected_json = serde_json::to_string_pretty(&io::collapse(&expected_doc)).unwrap();
        assert_eq!(result_json, expected_json, "Output does not match expected");
    }

    #[test]
    fn test_add_volume() {
        let mut doc = io::read_file("../../data/3dbag_b2.city.json").unwrap();
        let report = add_volume(&mut doc);
        assert!(!report.is_error, "add_volume failed: {}", report.summary);
        assert!(report.affected > 0, "No objects got volume");

        for (id, obj) in io::get_all_city_objects(&doc) {
            if let Some(attrs) = obj.get("attributes").and_then(|v| v.as_object()) {
                if let Some(vol) = attrs.get("+building-volume").and_then(|v| v.as_f64()) {
                    assert!(
                        vol > 0.0,
                        "Volume for '{}' should be positive, got {}",
                        id,
                        vol
                    );
                    if let Some(reference) = attrs.get("b3_volume_lod22").and_then(|v| v.as_f64()) {
                        let ratio = (vol - reference).abs() / reference;
                        assert!(
                            ratio < 0.05,
                            "Volume for '{}': computed={}, reference={}, ratio={}",
                            id,
                            vol,
                            reference,
                            ratio
                        );
                    }
                }
            }
        }
    }
}

pub fn add_roof_area(doc: &mut CityJsonDocument) -> OpReport {
    if !doc.features.is_empty() {
        let collapsed = io::collapse(doc);
        doc.header = collapsed.as_object().cloned().unwrap_or_default();
        doc.features.clear();
    }

    let scale: [f64; 3] = doc
        .header
        .get("transform")
        .and_then(|t| t.as_object())
        .and_then(|t| t.get("scale"))
        .and_then(|v| v.as_array())
        .map(|a| {
            [
                a.first().and_then(|v| v.as_f64()).unwrap_or(1.0),
                a.get(1).and_then(|v| v.as_f64()).unwrap_or(1.0),
                a.get(2).and_then(|v| v.as_f64()).unwrap_or(1.0),
            ]
        })
        .unwrap_or([1.0, 1.0, 1.0]);
    let translate: [f64; 3] = doc
        .header
        .get("transform")
        .and_then(|t| t.as_object())
        .and_then(|t| t.get("translate"))
        .and_then(|v| v.as_array())
        .map(|a| {
            [
                a.first().and_then(|v| v.as_f64()).unwrap_or(0.0),
                a.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0),
                a.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0),
            ]
        })
        .unwrap_or([0.0, 0.0, 0.0]);
    let vertices: Vec<Value> = doc
        .header
        .get("vertices")
        .and_then(|v| v.as_array())
        .map(|a| a.clone())
        .unwrap_or_default();

    let city_objects = doc
        .header
        .get_mut("CityObjects")
        .and_then(|v| v.as_object_mut());

    let city_objects = match city_objects {
        Some(c) => c,
        None => {
            return OpReport {
                summary: "No CityObjects in file".to_string(),
                affected: 0,
                is_error: true,
            }
        }
    };

    let mut count = 0;
    for (_id, obj) in city_objects.iter_mut() {
        let area = compute_roof_area(obj, &vertices, &scale, &translate);
        if area > 0.0 {
            let attrs = obj.get_mut("attributes").and_then(|v| v.as_object_mut());
            if let Some(attrs) = attrs {
                attrs.insert(
                    "+roof-total-area".to_string(),
                    serde_json::json!((area * 1000.0).round() / 1000.0),
                );
            } else {
                let mut new_attrs = Map::new();
                new_attrs.insert(
                    "+roof-total-area".to_string(),
                    serde_json::json!((area * 1000.0).round() / 1000.0),
                );
                obj.as_object_mut()
                    .map(|m| m.insert("attributes".to_string(), Value::Object(new_attrs)));
            }
            count += 1;
        }
    }

    OpReport {
        summary: format!("Added +roof-total-area to {} object(s)", count),
        affected: count,
        is_error: count == 0,
    }
}

// ---------------------------------------------------------------------------
// Roof solar operations (roof-sun-hours, roof-irradiance)
// ---------------------------------------------------------------------------

/// Parse a date string: "DD-MM" (e.g. "21-03", year defaults to 2025) or
/// "YYYY-MM-DD".
pub fn parse_solar_date(s: &str) -> Result<(i32, u32, u32), String> {
    let s = s.trim();
    let parts: Vec<&str> = s.split('-').collect();
    let (year, month, day) = match parts.len() {
        2 => (
            2025i32,
            parts[1]
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("Invalid month in date '{}'", s))?,
            parts[0]
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("Invalid day in date '{}'", s))?,
        ),
        3 => {
            let y = parts[0]
                .trim()
                .parse::<i32>()
                .map_err(|_| format!("Invalid year in date '{}'", s))?;
            let m = parts[1]
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("Invalid month in date '{}'", s))?;
            let d = parts[2]
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("Invalid day in date '{}'", s))?;
            (y, m, d)
        }
        _ => {
            return Err(format!(
                "Invalid date '{}': use DD-MM (e.g. 21-03) or YYYY-MM-DD",
                s
            ))
        }
    };
    if !(1..=12).contains(&month) {
        return Err(format!("Invalid month {} in date '{}'", month, s));
    }
    if day < 1 || day > crate::solar::days_in_month(year, month) {
        return Err(format!("Invalid day {} in date '{}'", day, s));
    }
    Ok((year, month, day))
}

/// EPSG code from `metadata.referenceSystem` (e.g. ".../EPSG/0/7415" → "7415").
#[cfg_attr(not(feature = "proj"), allow(dead_code))]
fn crs_epsg_code(doc: &CityJsonDocument) -> Option<String> {
    let crs = doc
        .header
        .get("metadata")?
        .get("referenceSystem")?
        .as_str()?;
    let code = crs.rsplit('/').next()?.trim();
    if code.chars().all(|c| c.is_ascii_digit()) && !code.is_empty() {
        Some(code.to_string())
    } else {
        None
    }
}

/// Mean of all vertices in world coordinates (transform applied). Works for
/// both CityJSON (header vertices) and CityJSONSeq (per-feature vertices).
pub fn geometry_center_world(doc: &CityJsonDocument) -> Option<[f64; 3]> {
    let (scale, translate) = doc_transform(doc);
    let mut sum = [0.0f64; 3];
    let mut count = 0usize;
    let mut add_vert = |v: &Value| {
        if let Some(arr) = v.as_array() {
            let x = arr.first().and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[0] + translate[0];
            let y = arr.get(1).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[1] + translate[1];
            let z = arr.get(2).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[2] + translate[2];
            sum[0] += x;
            sum[1] += y;
            sum[2] += z;
            count += 1;
        }
    };
    if let Some(verts) = doc.header.get("vertices").and_then(|v| v.as_array()) {
        for v in verts {
            add_vert(v);
        }
    }
    for f in &doc.features {
        if let Some(verts) = f.get("vertices").and_then(|v| v.as_array()) {
            for v in verts {
                add_vert(v);
            }
        }
    }
    if count == 0 {
        None
    } else {
        Some([
            sum[0] / count as f64,
            sum[1] / count as f64,
            sum[2] / count as f64,
        ])
    }
}

fn doc_transform(doc: &CityJsonDocument) -> ([f64; 3], [f64; 3]) {
    let default = ([1.0f64; 3], [0.0f64; 3]);
    let Some(t) = doc.header.get("transform") else {
        return default;
    };
    let get3 = |key: &str, default_value: [f64; 3]| -> [f64; 3] {
        t.get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                [
                    a.first()
                        .and_then(|n| n.as_f64())
                        .unwrap_or(default_value[0]),
                    a.get(1)
                        .and_then(|n| n.as_f64())
                        .unwrap_or(default_value[1]),
                    a.get(2)
                        .and_then(|n| n.as_f64())
                        .unwrap_or(default_value[2]),
                ]
            })
            .unwrap_or(default_value)
    };
    (
        get3("scale", [1.0, 1.0, 1.0]),
        get3("translate", [0.0, 0.0, 0.0]),
    )
}

/// Resolve the site latitude/longitude from the file's CRS. Pure Rust (no
/// PROJ): supports the project's whitelist of European EPSG codes — see
/// `crs::epsg_to_wgs84`. Works natively and in WASM.
pub fn resolve_lat_lon(doc: &CityJsonDocument) -> Result<(f64, f64), String> {
    let code = crs_epsg_code(doc)
        .ok_or_else(|| "No CRS set: use 'Set CRS' first or supply lat/lon".to_string())?;
    let center =
        geometry_center_world(doc).ok_or_else(|| "No vertices found in file".to_string())?;
    let epsg: u32 = code
        .parse()
        .map_err(|_| format!("Unsupported CRS '{}': supply lat/lon", code))?;
    crate::crs::epsg_to_wgs84(epsg, center[0], center[1]).ok_or_else(|| {
        format!(
            "Unsupported CRS EPSG:{} — supported: {}. Set a supported CRS or supply lat/lon.",
            code,
            crate::crs::SUPPORTED_LIST
        )
    })
}

fn world_vertex(
    vertices: &[Value],
    idx: usize,
    scale: &[f64; 3],
    translate: &[f64; 3],
) -> Option<[f64; 3]> {
    let v = vertices.get(idx)?.as_array()?;
    Some([
        v.first().and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[0] + translate[0],
        v.get(1).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[1] + translate[1],
        v.get(2).and_then(|n| n.as_f64()).unwrap_or(0.0) * scale[2] + translate[2],
    ])
}

/// Fan-triangulate one boundary face (outer ring; holes are not modelled —
/// 3D BAG roof surfaces are triangles without holes).
fn push_face_triangles(
    face: &Value,
    vertices: &[Value],
    scale: &[f64; 3],
    translate: &[f64; 3],
    out: &mut Vec<crate::solar::Tri>,
) {
    let Some(rings) = face.as_array() else { return };
    let Some(outer_ring) = rings.first().and_then(|r| r.as_array()) else {
        return;
    };
    let outer: Vec<[f64; 3]> = outer_ring
        .iter()
        .filter_map(|i| i.as_u64().map(|n| n as usize))
        .filter_map(|idx| world_vertex(vertices, idx, scale, translate))
        .collect();
    if outer.len() < 3 {
        return;
    }
    for i in 1..outer.len() - 1 {
        out.push(crate::solar::Tri::new(outer[0], outer[i], outer[i + 1]));
    }
}

fn append_geometry_triangles(
    geom: &Value,
    vertices: &[Value],
    scale: &[f64; 3],
    translate: &[f64; 3],
    out: &mut Vec<crate::solar::Tri>,
) {
    let geom_type = geom.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let Some(boundaries) = geom.get("boundaries").and_then(|v| v.as_array()) else {
        return;
    };
    match geom_type {
        "Solid" => {
            for shell in boundaries {
                let Some(faces) = shell.as_array() else {
                    continue;
                };
                for face in faces {
                    push_face_triangles(face, vertices, scale, translate, out);
                }
            }
        }
        "MultiSurface" | "CompositeSurface" => {
            for face in boundaries {
                push_face_triangles(face, vertices, scale, translate, out);
            }
        }
        _ => {}
    }
}

/// Geometry LoD as f64 (CityJSON 1.0 numbers and 1.1+ strings both accepted).
fn geom_lod_f64(geom: &Value) -> Option<f64> {
    match geom.get("lod") {
        Some(Value::String(s)) => s.parse::<f64>().ok(),
        Some(v) => v.as_f64(),
        None => None,
    }
}

/// Index of the geometry to compute solar values for: LoD 2.2 when present,
/// otherwise the highest LoD above 0.
fn chosen_geometry_index(obj: &Value) -> Option<usize> {
    let geoms = obj.get("geometry")?.as_array()?;
    let mut best: Option<(usize, f64)> = None;
    for (i, geom) in geoms.iter().enumerate() {
        let Some(lod) = geom_lod_f64(geom) else {
            continue;
        };
        if lod <= 0.0 {
            continue;
        }
        let better = match best {
            None => true,
            // Exact 2.2 always wins.
            Some((_, best_lod)) => {
                (lod == 2.2 && best_lod != 2.2) || (lod != 2.2 && lod > best_lod && best_lod != 2.2)
            }
        };
        if better {
            best = Some((i, lod));
        }
    }
    best.map(|(i, _)| i)
}

/// Group a geometry's roof faces by semantic surface index.
fn roof_groups(
    geom: &Value,
    vertices: &[Value],
    scale: &[f64; 3],
    translate: &[f64; 3],
) -> Vec<(usize, Vec<crate::solar::Tri>)> {
    let geom_type = geom.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let Some(semantics) = geom.get("semantics").and_then(|v| v.as_object()) else {
        return vec![];
    };
    let Some(surfaces) = semantics.get("surfaces").and_then(|v| v.as_array()) else {
        return vec![];
    };
    let Some(values) = semantics.get("values").and_then(|v| v.as_array()) else {
        return vec![];
    };
    let Some(boundaries) = geom.get("boundaries").and_then(|v| v.as_array()) else {
        return vec![];
    };

    let roof_indices: Vec<usize> = surfaces
        .iter()
        .enumerate()
        .filter(|(_, s)| s.get("type").and_then(|t| t.as_str()) == Some("RoofSurface"))
        .map(|(i, _)| i)
        .collect();
    if roof_indices.is_empty() {
        return vec![];
    }

    let mut groups: Vec<(usize, Vec<crate::solar::Tri>)> = vec![];
    let mut push_face = |face: &Value, sem_idx: usize| {
        if !roof_indices.contains(&sem_idx) {
            return;
        }
        let Some(rings) = face.as_array() else { return };
        let Some(outer_ring) = rings.first().and_then(|r| r.as_array()) else {
            return;
        };
        let outer: Vec<[f64; 3]> = outer_ring
            .iter()
            .filter_map(|i| i.as_u64().map(|n| n as usize))
            .filter_map(|idx| world_vertex(vertices, idx, scale, translate))
            .collect();
        if outer.len() < 3 {
            return;
        }
        let entry = match groups.iter_mut().find(|(idx, _)| *idx == sem_idx) {
            Some((_, tris)) => tris,
            None => {
                groups.push((sem_idx, vec![]));
                groups.last_mut().unwrap().1.as_mut()
            }
        };
        for i in 1..outer.len() - 1 {
            entry.push(crate::solar::Tri::new(outer[0], outer[i], outer[i + 1]));
        }
    };

    match geom_type {
        "Solid" => {
            for (shell_idx, shell) in boundaries.iter().enumerate() {
                let Some(faces) = shell.as_array() else {
                    continue;
                };
                let shell_values = values.get(shell_idx).and_then(|v| v.as_array());
                for (face_idx, face) in faces.iter().enumerate() {
                    let sem_idx = match shell_values.and_then(|sv| sv.get(face_idx)) {
                        Some(v) => v.as_i64().unwrap_or(-1) as usize,
                        None => continue,
                    };
                    push_face(face, sem_idx);
                }
            }
        }
        "MultiSurface" | "CompositeSurface" => {
            for (face_idx, face) in boundaries.iter().enumerate() {
                let sem_idx = match values.get(face_idx) {
                    Some(v) => v.as_i64().unwrap_or(-1) as usize,
                    None => continue,
                };
                push_face(face, sem_idx);
            }
        }
        _ => {}
    }
    groups
}

fn round_to(value: f64, decimals: u32) -> f64 {
    let f = 10f64.powi(decimals as i32);
    (value * f).round() / f
}

/// Configuration for one run of the shared roof-solar driver.
struct SolarOpConfig {
    /// `(year, month, day, weight_in_days)` per integrated day.
    days: Vec<(i32, u32, u32, f64)>,
    timestep_min: u32,
    compute_irradiance: bool,
    sun_hours_attr: Option<&'static str>,
    irradiance_attr: Option<&'static str>,
    /// Explicit site coordinates, overriding CRS auto-detection.
    lat_lon: Option<(f64, f64)>,
    description: String,
}

/// Shared driver for the two roof-solar operations.
fn run_roof_solar(doc: &mut CityJsonDocument, cfg: SolarOpConfig) -> OpReport {
    // CityJSONSeq → CityJSON (same convention as the other operations).
    if !doc.features.is_empty() {
        let collapsed = io::collapse(doc);
        doc.header = collapsed.as_object().cloned().unwrap_or_default();
        doc.features.clear();
    }

    let SolarOpConfig {
        days,
        timestep_min,
        compute_irradiance,
        sun_hours_attr,
        irradiance_attr,
        lat_lon,
        description,
    } = cfg;

    // Site position: explicit override, else auto-detect from the CRS.
    let (lat, lon) = match lat_lon {
        Some((lat, lon)) => {
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                return OpReport {
                    summary: format!("Invalid lat/lon: ({}, {})", lat, lon),
                    affected: 0,
                    is_error: true,
                };
            }
            (lat, lon)
        }
        None => match resolve_lat_lon(doc) {
            Ok(v) => v,
            Err(e) => {
                return OpReport {
                    summary: e,
                    affected: 0,
                    is_error: true,
                }
            }
        },
    };

    let (scale, translate) = doc_transform(doc);
    let vertices: Vec<Value> = doc
        .header
        .get("vertices")
        .and_then(|v| v.as_array())
        .map(|a| a.clone())
        .unwrap_or_default();
    let Some(city_objects) = doc.header.get("CityObjects").and_then(|v| v.as_object()) else {
        return OpReport {
            summary: "No CityObjects in file".to_string(),
            affected: 0,
            is_error: true,
        };
    };

    // Occluder scene: every triangle of every object (all LoDs).
    let mut tris = Vec::new();
    for obj in city_objects.values() {
        if let Some(geoms) = obj.get("geometry").and_then(|v| v.as_array()) {
            for geom in geoms {
                append_geometry_triangles(geom, &vertices, &scale, &translate, &mut tris);
            }
        }
    }
    let scene = crate::solar::Scene::new(tris);

    // Site altitude: mean vertex height (affects the air mass slightly).
    let altitude = geometry_center_world(doc)
        .map(|c| c[2])
        .unwrap_or(0.0)
        .max(0.0);

    // Sun positions per day. Days without a sunrise (polar) are skipped.
    let mut day_steps: Vec<(f64, crate::solar::DaySteps)> = Vec::new();
    let mut skipped_days = 0usize;
    for (year, month, day, weight) in &days {
        match crate::solar::day_steps(*year, *month, *day, lat, lon, altitude, timestep_min) {
            Ok(Some(steps)) => day_steps.push((*weight, steps)),
            Ok(None) => skipped_days += 1,
            Err(e) => {
                return OpReport {
                    summary: e,
                    affected: 0,
                    is_error: true,
                }
            }
        }
    }
    if day_steps.is_empty() {
        return OpReport {
            summary: "The sun does not rise on the requested date at this location".to_string(),
            affected: 0,
            is_error: true,
        };
    }
    let day_refs: Vec<(f64, &crate::solar::DaySteps)> =
        day_steps.iter().map(|(w, d)| (*w, d)).collect();

    // Compute + write per-surface attributes.
    let mut surface_count = 0usize;
    let mut object_count = 0usize;
    let mut min_metric = f64::INFINITY;
    let mut max_metric = f64::NEG_INFINITY;
    let mut sum_metric = 0.0;

    if let Some(objects) = doc
        .header
        .get_mut("CityObjects")
        .and_then(|v| v.as_object_mut())
    {
        for (_id, obj) in objects.iter_mut() {
            let Some(gi) = chosen_geometry_index(obj) else {
                continue;
            };
            let Some(geoms) = obj.get_mut("geometry").and_then(|v| v.as_array_mut()) else {
                continue;
            };
            let geom = &mut geoms[gi];

            // Borrow immutably to extract the roof groups (owned triangles),
            // then mutate to write attributes.
            let groups = roof_groups(geom, &vertices, &scale, &translate);
            if groups.is_empty() {
                continue;
            }

            let mut results: Vec<(usize, crate::solar::SurfaceResult)> = Vec::new();
            for (sem_idx, tri_group) in &groups {
                let samples = crate::solar::sample_surface(tri_group);
                if samples.is_empty() {
                    continue;
                }
                let res =
                    crate::solar::evaluate_surface(&scene, &samples, &day_refs, compute_irradiance);
                results.push((*sem_idx, res));
            }
            if results.is_empty() {
                continue;
            }

            let Some(surfaces) = geom
                .get_mut("semantics")
                .and_then(|s| s.get_mut("surfaces"))
                .and_then(|v| v.as_array_mut())
            else {
                continue;
            };

            for (sem_idx, res) in &results {
                let Some(surface) = surfaces.get_mut(*sem_idx) else {
                    continue;
                };
                let Some(surface_obj) = surface.as_object_mut() else {
                    continue;
                };
                if let Some(attr) = sun_hours_attr {
                    surface_obj.insert(
                        attr.to_string(),
                        serde_json::json!(round_to(res.sun_hours, 2)),
                    );
                }
                if let Some(attr) = irradiance_attr {
                    surface_obj.insert(
                        attr.to_string(),
                        serde_json::json!(round_to(res.direct_wh / 1000.0, 1)),
                    );
                }
                // Summary statistics track the primary metric.
                let metric = if compute_irradiance {
                    res.direct_wh / 1000.0
                } else {
                    res.sun_hours
                };
                min_metric = min_metric.min(metric);
                max_metric = max_metric.max(metric);
                sum_metric += metric;
                surface_count += 1;
            }
            object_count += 1;
        }
    }

    if surface_count == 0 {
        return OpReport {
            summary: format!(
                "No roof surfaces found to compute {} for (need LoD ≥ 1 geometry with RoofSurface semantics)",
                description
            ),
            affected: 0,
            is_error: true,
        };
    }

    let unit = if compute_irradiance { "kWh/m²" } else { "h" };
    let mut summary = format!(
        "Added attribute(s) to {} roof surface(s) across {} object(s) [{}]: min {:.1}, mean {:.1}, max {:.1} {} at ({:.4}, {:.4})",
        surface_count,
        object_count,
        description,
        min_metric,
        sum_metric / surface_count as f64,
        max_metric,
        unit,
        lat,
        lon
    );
    if skipped_days > 0 {
        summary.push_str(&format!(
            "\n{} day(s) skipped: the sun does not rise",
            skipped_days
        ));
    }

    OpReport {
        summary,
        affected: surface_count,
        is_error: false,
    }
}

/// Add `roof-sun-hours` to every `RoofSurface` semantic surface: the hours of
/// direct sun on the given date (default 21 March), clear-sky, at 20-minute
/// resolution. `lat_lon` overrides the CRS-based auto-detection.
pub fn add_roof_sun_hours(
    doc: &mut CityJsonDocument,
    date: &str,
    lat_lon: Option<(f64, f64)>,
) -> OpReport {
    let (year, month, day) = match parse_solar_date(date) {
        Ok(v) => v,
        Err(e) => {
            return OpReport {
                summary: e,
                affected: 0,
                is_error: true,
            }
        }
    };
    run_roof_solar(
        doc,
        SolarOpConfig {
            days: vec![(year, month, day, 1.0)],
            timestep_min: crate::solar::SUN_HOURS_TIMESTEP_MIN,
            compute_irradiance: false,
            sun_hours_attr: Some("roof-sun-hours"),
            irradiance_attr: None,
            lat_lon,
            description: format!("sun hours {:02}-{:02}-{}", day, month, year),
        },
    )
}

/// Add `roof-irradiance` (kWh/m²/year, clear-sky direct beam) and the free
/// by-product `roof-sun-hours-year` to every `RoofSurface` semantic surface.
/// Integrates 12 representative days (one per month, weighted by month length)
/// at hourly resolution, or every day of the year with `mode = "daily"`.
pub fn add_roof_irradiance(
    doc: &mut CityJsonDocument,
    mode: &str,
    lat_lon: Option<(f64, f64)>,
) -> OpReport {
    let daily = match mode.trim().to_lowercase().as_str() {
        "" | "monthly" => false,
        "daily" => true,
        other => {
            return OpReport {
                summary: format!("Invalid mode '{}': use 'monthly' or 'daily'", other),
                affected: 0,
                is_error: true,
            }
        }
    };
    let year = 2025;
    let days: Vec<(i32, u32, u32, f64)> = if daily {
        (1..=12)
            .flat_map(|m| {
                (1..=crate::solar::days_in_month(year, m)).map(move |d| (year, m, d, 1.0))
            })
            .collect()
    } else {
        crate::solar::REPRESENTATIVE_DAYS
            .iter()
            .map(|(m, d)| (year, *m, *d, crate::solar::days_in_month(year, *m) as f64))
            .collect()
    };
    let description = if daily {
        "annual irradiance (365 days)".to_string()
    } else {
        "annual irradiance (12 representative days)".to_string()
    };
    run_roof_solar(
        doc,
        SolarOpConfig {
            days,
            timestep_min: crate::solar::IRRADIANCE_TIMESTEP_MIN,
            compute_irradiance: true,
            sun_hours_attr: Some("roof-sun-hours-year"),
            irradiance_attr: Some("roof-irradiance"),
            lat_lon,
            description,
        },
    )
}

pub fn validate_schema(doc: &CityJsonDocument) -> OpReport {
    let collapsed = crate::io::collapse(doc);
    let json_str = serde_json::to_string_pretty(&collapsed).unwrap_or_default();
    #[allow(unused_mut)]
    let mut validator = cjval::CJValidator::from_str(&json_str);
    let mut lines: Vec<String> = Vec::new();
    let mut has_errors = false;

    #[cfg(feature = "native")]
    {
        use std::io::Read;
        if let Some(exts) = doc.header.get("extensions").and_then(|v| v.as_object()) {
            for (_name, ext_info) in exts.iter() {
                if let Some(url) = ext_info.get("url").and_then(|v| v.as_str()) {
                    let resp = ureq::get(url).call();
                    match resp {
                        Ok(response) => {
                            let mut reader = response.into_body().into_reader();
                            let mut body = String::new();
                            let _ = reader.read_to_string(&mut body);
                            match validator.add_one_extension_from_str(&body) {
                                Ok(()) => {}
                                Err(e) => {
                                    lines.push(format!(
                                        " ! extension '{}' schema parse error: {}",
                                        _name, e
                                    ));
                                }
                            }
                        }
                        Err(e) => {
                            lines.push(format!(
                                " ! extension '{}' not fetched ({}), skip ext validation",
                                _name, e
                            ));
                        }
                    }
                }
            }
        }
    }

    #[cfg(not(feature = "native"))]
    {
        if let Some(exts) = doc.header.get("extensions").and_then(|v| v.as_object()) {
            if !exts.is_empty() {
                lines.push(
                    " ! extension schemas not fetched (WASM mode), extension validation skipped"
                        .to_string(),
                );
            }
        }
    }

    let results = validator.validate();

    for (criterion, val_sum) in results.iter() {
        let icon = if val_sum.is_valid() { "✓" } else { "✗" };
        let kind = if val_sum.is_warning() {
            "warning"
        } else {
            "error"
        };
        lines.push(format!(" {} {} [{}]", icon, criterion, kind));
        if val_sum.has_errors() {
            for err in val_sum.get_errors() {
                lines.push(format!("    {}", err));
            }
            if !val_sum.is_warning() {
                has_errors = true;
            }
        }
    }

    OpReport {
        summary: lines.join("\n"),
        affected: 0,
        is_error: has_errors,
    }
}

pub fn validate_schema_with_extensions(
    doc: &CityJsonDocument,
    extension_schemas_json: &str,
) -> OpReport {
    let collapsed = crate::io::collapse(doc);
    let json_str = serde_json::to_string_pretty(&collapsed).unwrap_or_default();
    let mut validator = cjval::CJValidator::from_str(&json_str);
    let mut lines: Vec<String> = Vec::new();
    let mut has_errors = false;

    if !extension_schemas_json.trim().is_empty() {
        if let Ok(exts) = serde_json::from_str::<Vec<serde_json::Value>>(extension_schemas_json) {
            for ext in exts {
                let name = ext
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                let schema = ext.get("schema").and_then(|v| v.as_str()).unwrap_or("");

                if schema.starts_with("FETCH_ERROR:") {
                    lines.push(format!(
                        " ! extension '{}' schema not fetched: {}",
                        name,
                        &schema[13..]
                    ));
                    continue;
                }

                match validator.add_one_extension_from_str(schema) {
                    Ok(()) => {
                        lines.push(format!(" ✓ extension '{}' schema loaded", name));
                    }
                    Err(e) => {
                        lines.push(format!(" ! extension '{}' schema parse error: {}", name, e));
                    }
                }
            }
        } else {
            lines.push(" ! failed to parse extension schemas JSON".to_string());
        }
    }

    let results = validator.validate();

    for (criterion, val_sum) in results.iter() {
        let icon = if val_sum.is_valid() { "✓" } else { "✗" };
        let kind = if val_sum.is_warning() {
            "warning"
        } else {
            "error"
        };
        lines.push(format!(" {} {} [{}]", icon, criterion, kind));
        if val_sum.has_errors() {
            for err in val_sum.get_errors() {
                lines.push(format!("    {}", err));
            }
            if !val_sum.is_warning() {
                has_errors = true;
            }
        }
    }

    OpReport {
        summary: lines.join("\n"),
        affected: 0,
        is_error: has_errors,
    }
}

pub fn set_crs(doc: &mut CityJsonDocument, epsg: &str) -> OpReport {
    let epsg = epsg.trim();
    if epsg.is_empty() || !epsg.chars().all(|c| c.is_ascii_digit()) {
        return OpReport {
            summary: format!("Invalid EPSG code: '{}'", epsg),
            affected: 0,
            is_error: true,
        };
    }
    let url = format!("https://www.opengis.net/def/crs/EPSG/0/{}", epsg);
    let metadata = doc
        .header
        .get_mut("metadata")
        .and_then(|v| v.as_object_mut());
    match metadata {
        Some(m) => {
            m.insert("referenceSystem".to_string(), Value::String(url));
        }
        None => {
            let mut m = Map::new();
            m.insert("referenceSystem".to_string(), Value::String(url));
            doc.header.insert("metadata".to_string(), Value::Object(m));
        }
    }
    OpReport {
        summary: format!("CRS set to EPSG:{}", epsg),
        affected: 1,
        is_error: false,
    }
}

fn parse_csv_value(s: &str) -> Value {
    let s = s.trim();
    if s.is_empty() {
        return Value::Null;
    }
    if let Ok(n) = s.parse::<i64>() {
        return Value::Number(serde_json::Number::from(n));
    }
    if let Ok(n) = s.parse::<f64>() {
        if let Some(num) = serde_json::Number::from_f64(n) {
            return Value::Number(num);
        }
    }
    if s.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if s.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    Value::String(s.to_string())
}
