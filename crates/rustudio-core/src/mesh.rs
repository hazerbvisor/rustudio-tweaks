//! Mesh geometry loading: Roblox `.mesh` files (versions 1.00 through 7.00)
//! and Wavefront OBJ text, flattened into a de-indexed triangle list.
//!
//! Every read is bounds-checked; malformed or unsupported input yields
//! `Err(String)` rather than a panic. Positions, normals, UVs, vertex colours
//! and skinning are extracted; tangents, subsets and FACS data are skipped.
//! The default parser returns LOD0. Renderers can opt into all stored LODs.
//!
//! UVs follow the image convention: (0,0) is the top-left of the texture and
//! v grows downwards. Binary Roblox meshes already store UVs this way; v1.x
//! text meshes and OBJ files store v upwards and are flipped (`1 - v`).

use glam::{Vec2, Vec3};
use rbx_dom_weak::types::{Ref, Variant};

use crate::doc::{content_string, Document};

/// Triangle geometry ready for upload/rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshData {
    /// Triangle list, 3 entries per triangle (already de-indexed).
    pub positions: Vec<glam::Vec3>,
    pub normals: Vec<glam::Vec3>,
    /// Texture coordinates, one per position; (0,0) is the image's top-left.
    pub uvs: Vec<glam::Vec2>,
    /// Per-corner colours (sRGB 0..1), or empty: unions keep each child
    /// part's colour this way (SolidMesh's fourth array, alpha 1), and
    /// `.mesh` / OBJ files their vertex colours (see `colors_tint`).
    pub colors: Vec<glam::Vec4>,
    /// `colors` are file vertex colours, which multiply the part's Color and
    /// Transparency (Studio's part VS: `VARYING2 = COLOR0 × instance colour`)
    /// rather than replace it as union child colours do.
    pub colors_tint: bool,
    /// CSGMDL projection plane per corner; empty for authored UV meshes.
    pub projection_tags: Vec<u8>,
    /// Axis-aligned bounds of the positions.
    pub min: glam::Vec3,
    pub max: glam::Vec3,
    /// Skinning (v4+ bones and per-vertex weights), one entry per corner.
    pub skin: Option<Skin>,
}

impl MeshData {
    /// `colors` as the renderer's vertex attribute (shader.wgsl `vcol`):
    /// alpha 0 = none, alpha 1 = a union child colour replacing Color, and
    /// alpha in [-2, -1] = a vertex colour tint with alpha `-a - 1`.
    pub fn gpu_colors(&self) -> Vec<glam::Vec4> {
        if !self.colors_tint {
            return self.colors.clone();
        }
        self.colors
            .iter()
            .map(|c| c.truncate().extend(-1.0 - c.w.clamp(0.0, 1.0)))
            .collect()
    }
}

/// A mesh bone: its name, parent bone (None at the root) and bind-pose
/// frame in mesh space (rotation columns, position).
#[derive(Debug, Clone, PartialEq)]
pub struct SkinBone {
    pub name: String,
    pub parent: Option<usize>,
    pub rot: glam::Mat3,
    pub pos: Vec3,
}

/// A skinned mesh's bones and, per corner of the triangle list, up to four
/// (bone, weight) pairs (the file's u8 weights / 255, normally summing to 1).
#[derive(Debug, Clone, PartialEq)]
pub struct Skin {
    pub bones: Vec<SkinBone>,
    pub corner_bones: Vec<[u16; 4]>,
    pub corner_weights: Vec<[f32; 4]>,
    /// The mesh vertex each corner came from (corners of one vertex skin
    /// alike, so a deformer works per vertex and copies to corners).
    pub corner_vertex: Vec<u32>,
    /// Per stored vertex, the file's four envelope slots as stored: bone
    /// index (subset table applied, 0xFFFF when out of range) and raw u8
    /// weight, zero-weight slots included. AssetService:CreateEditableMeshAsync
    /// hands these to the EditableMesh as they are (Studio 0.747: a vertex
    /// weighted 255 to bone 15 lists bones {15, 15, 15, 15}, weights {1, 0, 0, 0}).
    /// Empty for skins not read from a file.
    pub vertex_bones: Vec<[u16; 4]>,
    pub vertex_weights: Vec<[u8; 4]>,
}

/// Parses Roblox mesh bytes (versions 1.00, 1.01, 2.00, 3.00, 3.01, 4.00, 4.01,
/// 5.00, and the chunked 6.00/7.00) or Wavefront OBJ text.
/// Returns Err(String) for unsupported versions/encodings (e.g. Draco-compressed
/// v7 geometry) or malformed data; never panics on bad input.
pub fn parse(bytes: &[u8]) -> Result<MeshData, String> {
    parse_impl(bytes, None)
}

/// Metadata for a multi-LOD render mesh. Each consecutive pair of offsets
/// bounds one LOD in faces, with three corners per face.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MeshLods {
    pub face_offsets: Vec<u32>,
    pub lod_type: u16,
    pub high_quality_count: u8,
}

/// Parse the concatenated triangle lists, with the same bounds as LOD0.
/// Meshes without a valid LOD table return the normal geometry and empty offsets.
pub fn parse_with_lods(bytes: &[u8]) -> Result<(MeshData, MeshLods), String> {
    let mut lods = MeshLods::default();
    let mesh = parse_impl(bytes, Some(&mut lods))?;
    Ok((mesh, lods))
}

fn parse_impl(bytes: &[u8], lods: Option<&mut MeshLods>) -> Result<MeshData, String> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        use std::io::Read;
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(bytes).take(64 * 1024 * 1024).read_to_end(&mut decoded).map_err(|e| e.to_string())?;
        return parse_impl(&decoded, lods);
    }
    if bytes.starts_with(b"<roblox!") || bytes.starts_with(b"<roblox") {
        let dom = if bytes.starts_with(b"<roblox!") {
            rbx_binary::from_reader(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?
        } else {
            rbx_xml::from_reader_default(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?
        };
        let mut last_err = None;
        for inst in dom.descendants() {
            if inst.class != "PartOperationAsset" { continue; }
            for prop in ["SolidMeshHolder", "MeshData2", "MeshData"] {
                let raw: Option<&[u8]> = match inst.properties.get(&prop.into()) {
                    Some(rbx_dom_weak::types::Variant::NetAssetRef(h)) if !h.data().is_empty() => Some(h.data()),
                    Some(rbx_dom_weak::types::Variant::SharedString(s)) if !s.data().is_empty() => Some(s.data()),
                    Some(rbx_dom_weak::types::Variant::BinaryString(b)) if !AsRef::<[u8]>::as_ref(b).is_empty() => Some(AsRef::<[u8]>::as_ref(b)),
                    _ => None,
                };
                if let Some(blob) = raw {
                    match parse_impl(blob, None) {
                        Ok(m) if !m.positions.is_empty() => return Ok(m),
                        Ok(_) => last_err = Some("PartOperationAsset: empty mesh".into()),
                        Err(e) => last_err = Some(e),
                    }
                }
            }
        }
        return Err(last_err.unwrap_or_else(|| "PartOperationAsset: missing MeshData".into()));
    }
    if let Some(at) = solid_mesh_start(bytes) {
        parse_solid_mesh(&bytes[at..])
    } else if is_csgmdl(bytes) {
        parse_csgmdl(bytes)
    } else if bytes.starts_with(b"version ") {
        parse_roblox(bytes, lods)
    } else {
        parse_obj(bytes)
    }
}

/// Whether `bytes` are a mesh in one of Roblox's own formats (what Studio
/// can load as a MeshId: .mesh 1.00-7.00, possibly gzip-wrapped, a
/// PartOperationAsset, the CSG / solid-model formats), not one only rustudio
/// reads for local files (Wavefront OBJ). The same dispatch as `parse`.
pub fn studio_format(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        use std::io::Read;
        let mut head = Vec::new();
        let _ = flate2::read::GzDecoder::new(bytes).take(64).read_to_end(&mut head);
        return studio_format(&head) || !head.is_empty() && head.starts_with(b"<roblox");
    }
    bytes.starts_with(b"<roblox")
        || solid_mesh_start(bytes).is_some()
        || is_csgmdl(bytes)
        || bytes.starts_with(b"version ")
}

// ---------------------------------------------------------------------------
// Roblox .mesh
// ---------------------------------------------------------------------------

/// A Roblox .mesh file's own vertices and LOD0 triangles as stored (not
/// de-indexed): what AssetService:CreateEditableMeshAsync starts from.
pub struct Stored {
    /// The file's major version (1, 2, 3, 4, 5, 6, 7).
    pub major: u32,
    pub pos: Vec<Vec3>,
    pub nrm: Vec<Vec3>,
    pub uv: Vec<Vec2>,
    pub col: Vec<[u8; 4]>,
    pub faces: Vec<[u32; 3]>,
}

/// The stored vertices and faces of a binary Roblox mesh (2.00 to 7.00),
/// None for anything else (text 1.xx, CSG, OBJ).
pub fn stored(bytes: &[u8]) -> Option<Stored> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        use std::io::Read;
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(bytes).take(64 * 1024 * 1024).read_to_end(&mut decoded).ok()?;
        return stored(&decoded);
    }
    let nl = bytes.iter().position(|&b| b == b'\n')?;
    let line = std::str::from_utf8(&bytes[..nl]).ok()?;
    let version = line.strip_prefix("version ")?.trim();
    let body = &bytes[nl + 1..];
    let major: u32 = version.split('.').next()?.parse().ok()?;
    let (verts, faces): (Vec<Vertex>, Vec<[u32; 3]>) = match version {
        "2.00" => {
            let mut r = Reader::new(body);
            let header_size = r.u16().ok()? as usize;
            let vertex_size = r.u8().ok()? as usize;
            let face_size = r.u8().ok()? as usize;
            let nv = r.u32().ok()? as usize;
            let nf = r.u32().ok()? as usize;
            let (v, off) = read_vertices(body, header_size, nv, vertex_size).ok()?;
            let (f, _) = read_faces(body, off, nf, face_size).ok()?;
            (v, f)
        }
        "3.00" | "3.01" => {
            let mut r = Reader::new(body);
            let header_size = r.u16().ok()? as usize;
            let vertex_size = r.u8().ok()? as usize;
            let face_size = r.u8().ok()? as usize;
            let lod_size = r.u16().ok()? as usize;
            let nl = r.u16().ok()? as usize;
            let nv = r.u32().ok()? as usize;
            let nf = r.u32().ok()? as usize;
            let (v, off) = read_vertices(body, header_size, nv, vertex_size).ok()?;
            let (f, off) = read_faces(body, off, nf, face_size).ok()?;
            let lods = read_lods(body, off, nl, lod_size).ok()?;
            let f = lod0_faces(&f, &lods).to_vec();
            (v, f)
        }
        "4.00" | "4.01" | "5.00" => {
            let mut r = Reader::new(body);
            let header_size = r.u16().ok()? as usize;
            let _ = r.u16().ok()?;
            let nv = r.u32().ok()? as usize;
            let nf = r.u32().ok()? as usize;
            let nl = r.u16().ok()? as usize;
            let nb = r.u16().ok()? as usize;
            let (v, mut off) = read_vertices(body, header_size, nv, 40).ok()?;
            if nb > 0 {
                off = span_end(body, off, nv, 8, "skinning data").ok()?;
            }
            let (f, off) = read_faces(body, off, nf, 12).ok()?;
            let lods = read_lods(body, off, nl, 4).ok()?;
            let f = lod0_faces(&f, &lods).to_vec();
            (v, f)
        }
        "6.00" | "7.00" => {
            let mut r = Reader::new(body);
            let mut core = None;
            let mut lods = Vec::new();
            while r.pos < body.len() {
                let header = r.take(16).ok()?;
                let version = u32_at(header, 8);
                let data = r.take(u32_at(header, 12) as usize).ok()?;
                match &header[..8] {
                    b"COREMESH" if version == 1 => {
                        let mut c = Reader::new(data);
                        let nv = c.u32().ok()? as usize;
                        let (v, off) = read_vertices(data, c.pos, nv, 40).ok()?;
                        let mut c = Reader { data, pos: off };
                        let nf = c.u32().ok()? as usize;
                        let (f, _) = read_faces(data, c.pos, nf, 12).ok()?;
                        core = Some((v, f));
                    }
                    b"COREMESH" if version == 2 => core = Some(decode_draco_core(data).ok()?),
                    b"LODS\0\0\0\0" if version == 1 => {
                        let mut c = Reader::new(data);
                        let _ = c.u16().ok()?;
                        let _ = c.u8().ok()?;
                        let nl = c.u32().ok()? as usize;
                        lods = read_lods(data, c.pos, nl, 4).ok()?;
                    }
                    _ => {}
                }
            }
            let (v, f) = core?;
            let f = lod0_faces(&f, &lods).to_vec();
            (v, f)
        }
        _ => return None,
    };
    if faces.iter().flatten().any(|&i| i as usize >= verts.len()) {
        return None;
    }
    Some(Stored {
        major,
        pos: verts.iter().map(|v| v.pos).collect(),
        nrm: verts.iter().map(|v| v.nrm).collect(),
        uv: verts.iter().map(|v| v.uv).collect(),
        col: verts.iter().map(|v| v.col).collect(),
        faces,
    })
}

/// Splits off the `version X.YY` line and dispatches on the version string.
fn parse_roblox(bytes: &[u8], lods: Option<&mut MeshLods>) -> Result<MeshData, String> {
    let nl = bytes
        .iter()
        .position(|&b| b == b'\n')
        .ok_or("mesh: missing newline after version header")?;
    let line = std::str::from_utf8(&bytes[..nl]).map_err(|_| "mesh: version header is not text")?;
    let version = line["version ".len()..].trim();
    let body = &bytes[nl + 1..];
    match version {
        "1.00" => parse_v1(body, 0.5),
        "1.01" => parse_v1(body, 1.0),
        "2.00" => parse_v2(body),
        "3.00" | "3.01" => parse_v3(body, lods),
        "4.00" | "4.01" => parse_v4(body, 24, lods),
        "5.00" => parse_v4(body, 32, lods),
        "6.00" | "7.00" => parse_chunked(body, lods),
        other => Err(format!("mesh: unsupported version {other:?}")),
    }
}

/// Version 1.x: text. Line 1 (after the header) is the face count, the rest is
/// `[x,y,z]` groups: position, normal, uv for each of the 3 corners of each face.
fn parse_v1(body: &[u8], scale: f32) -> Result<MeshData, String> {
    let text = std::str::from_utf8(body).map_err(|_| "mesh v1: body is not UTF-8 text")?;
    let (count_line, rest) = text.split_once('\n').unwrap_or((text, ""));
    let face_count: usize = count_line
        .trim()
        .parse()
        .map_err(|_| format!("mesh v1: bad face count {:?}", count_line.trim()))?;
    let needed = face_count
        .checked_mul(9)
        .ok_or("mesh v1: face count overflow")?;

    // Collect bracketed groups; stop once we have enough so a bogus huge
    // face count can't make us allocate beyond what the text contains.
    let mut groups: Vec<Vec<f32>> = Vec::new();
    let mut s = rest;
    while groups.len() < needed {
        let Some(start) = s.find('[') else { break };
        let after = &s[start + 1..];
        let end = after.find(']').ok_or("mesh v1: unterminated '['")?;
        let vals = after[..end]
            .split(',')
            .map(|p| p.trim().parse::<f32>())
            .collect::<Result<Vec<f32>, _>>()
            .map_err(|_| format!("mesh v1: bad number in [{}]", &after[..end]))?;
        groups.push(vals);
        s = &after[end + 1..];
    }
    if groups.len() < needed {
        return Err(format!(
            "mesh v1: truncated, expected {needed} vector groups, found {}",
            groups.len()
        ));
    }

    let vec3 = |g: &Vec<f32>| -> Result<Vec3, String> {
        match g.as_slice() {
            [x, y, z, ..] => Ok(Vec3::new(*x, *y, *z)),
            _ => Err("mesh v1: vector with fewer than 3 components".into()),
        }
    };
    let mut out = TriBuilder::with_capacity(face_count);
    for face in groups.chunks_exact(9) {
        let mut p = [Vec3::ZERO; 3];
        let mut n = [None; 3];
        let mut uv = [Vec2::ZERO; 3];
        for k in 0..3 {
            p[k] = vec3(&face[k * 3])? * scale;
            n[k] = Some(vec3(&face[k * 3 + 1])?);
            // v1 stores v upwards; flip to the image convention.
            let t = vec3(&face[k * 3 + 2])?;
            uv[k] = Vec2::new(t.x, 1.0 - t.y);
        }
        out.push(p, n, uv);
    }
    Ok(out.finish())
}

/// Version 2.00: u16 header size, u8 vertex size, u8 face size, u32 vertex
/// count, u32 face count; then vertices and faces.
fn parse_v2(body: &[u8]) -> Result<MeshData, String> {
    let mut r = Reader::new(body);
    let header_size = r.u16()? as usize;
    let vertex_size = r.u8()? as usize;
    let face_size = r.u8()? as usize;
    let num_verts = r.u32()? as usize;
    let num_faces = r.u32()? as usize;
    check_header(header_size, 12, body.len())?;

    let (verts, off) = read_vertices(body, header_size, num_verts, vertex_size)?;
    let (faces, _) = read_faces(body, off, num_faces, face_size)?;
    build_indexed(&verts, &faces)
}

/// Version 3.00/3.01: u16 header size, u8 vertex size, u8 face size, u16 LOD
/// entry size, u16 LOD count, u32 vertex count, u32 face count; then vertices,
/// faces, LOD offsets.
fn parse_v3(body: &[u8], render_lods: Option<&mut MeshLods>) -> Result<MeshData, String> {
    let mut r = Reader::new(body);
    let header_size = r.u16()? as usize;
    let vertex_size = r.u8()? as usize;
    let face_size = r.u8()? as usize;
    let lod_size = r.u16()? as usize;
    let num_lods = r.u16()? as usize;
    let num_verts = r.u32()? as usize;
    let num_faces = r.u32()? as usize;
    check_header(header_size, 16, body.len())?;

    let (verts, off) = read_vertices(body, header_size, num_verts, vertex_size)?;
    let (faces, off) = read_faces(body, off, num_faces, face_size)?;
    let lods = read_lods(body, off, num_lods, lod_size)?;
    build_lods(&verts, &faces, lods, render_lods, 0, 0).map(|(mesh, _)| mesh)
}

/// Versions 4.00/4.01 (header 24 bytes) and 5.00 (header 32 bytes, adding
/// FACS format/size u32s). Header: u16 size, u16 LOD type, u32 vertex count,
/// u32 face count, u16 LOD count, u16 bone count, u32 bone-name bytes, u16
/// subset count, u8 HQ LOD count, u8 padding, [u32 FACS format, u32 FACS size].
/// Body: 40-byte vertices, skinning (8 bytes/vertex, only if bones > 0), faces,
/// LOD offsets, then bones/names/subsets/FACS (ignored).
fn parse_v4(body: &[u8], min_header: usize, render_lods: Option<&mut MeshLods>) -> Result<MeshData, String> {
    let mut r = Reader::new(body);
    let header_size = r.u16()? as usize;
    let lod_type = r.u16()?;
    let num_verts = r.u32()? as usize;
    let num_faces = r.u32()? as usize;
    let num_lods = r.u16()? as usize;
    let num_bones = r.u16()? as usize;
    check_header(header_size, min_header, body.len())?;

    let (verts, mut off) = read_vertices(body, header_size, num_verts, 40)?;
    let envelopes = off;
    if num_bones > 0 {
        // Skinning envelopes: u8 bone indices[4], u8 weights[4] per vertex.
        off = span_end(body, off, num_verts, 8, "skinning data")?;
    }
    let (faces, off) = read_faces(body, off, num_faces, 12)?;
    let lods = read_lods(body, off, num_lods, 4)?;
    let (mut m, render_faces) = build_lods(&verts, &faces, lods, render_lods, lod_type, body[22])?;
    if num_bones > 0 && header_size >= 24 {
        // Header (v4+): …, u16 bones at 14, u32 bone-name bytes at 16, u16
        // subsets at 20. Bones, names and subsets follow the LOD offsets.
        let names_len = u32_at(body, 16) as usize;
        let subsets = u16::from_le_bytes([body[20], body[21]]) as usize;
        let bones_at = off + num_lods * 4;
        m.skin = read_skin(body, envelopes, num_verts, bones_at, num_bones, names_len, subsets, render_faces);
    }
    Ok(m)
}

/// Skinning from the v4/v5 layout or the v6/v7 SKINNING chunk: bones (60
/// bytes: u32 name offset, u16 parent, u16 LOD parent, f32 culling, 3×3
/// rotation row-major, position), the name table, subsets (72 bytes: faces
/// begin/length, verts begin/length, u32 bone count, u16[26] bone table) and
/// per-vertex envelopes (u8 subset-local bone[4], u8 weight[4] summing 255),
/// laid out per corner of `faces`. None when anything is out of range.
#[allow(clippy::too_many_arguments)]
fn read_skin(
    data: &[u8],
    envelopes: usize,
    num_verts: usize,
    bones_at: usize,
    num_bones: usize,
    names_len: usize,
    num_subsets: usize,
    faces: &[[u32; 3]],
) -> Option<Skin> {
    let names_at = bones_at.checked_add(num_bones.checked_mul(60)?)?;
    let subsets_at = names_at.checked_add(names_len)?;
    let subsets_end = subsets_at.checked_add(num_subsets.checked_mul(72)?)?;
    if subsets_end > data.len() || envelopes.checked_add(num_verts.checked_mul(8)?)? > data.len() {
        return None;
    }
    let names = &data[names_at..subsets_at];
    let mut bones = Vec::with_capacity(num_bones);
    for b in 0..num_bones {
        let rec = &data[bones_at + b * 60..bones_at + b * 60 + 60];
        let name_off = u32_at(rec, 0) as usize;
        let name = names
            .get(name_off..)
            .map(|s| String::from_utf8_lossy(s.split(|c| *c == 0).next().unwrap_or(&[])).into_owned())
            .unwrap_or_default();
        let parent = u16::from_le_bytes([rec[4], rec[5]]);
        let r = |i: usize| f32_at(rec, 12 + i * 4);
        // Row-major R00 R01 R02 R10 … → columns.
        let rot = glam::Mat3::from_cols(
            Vec3::new(r(0), r(3), r(6)),
            Vec3::new(r(1), r(4), r(7)),
            Vec3::new(r(2), r(5), r(8)),
        );
        let pos = Vec3::new(f32_at(rec, 48), f32_at(rec, 52), f32_at(rec, 56));
        bones.push(SkinBone {
            name,
            parent: (parent != 0xFFFF && (parent as usize) < num_bones).then_some(parent as usize),
            rot,
            pos,
        });
    }
    // Vertex → its subset's bone table.
    let mut table: Vec<Option<usize>> = vec![None; num_verts];
    for s in 0..num_subsets {
        let rec = &data[subsets_at + s * 72..subsets_at + s * 72 + 72];
        let begin = u32_at(rec, 8) as usize;
        let len = u32_at(rec, 12) as usize;
        for v in begin..begin.saturating_add(len).min(num_verts) {
            table[v] = Some(s);
        }
    }
    let subset_bone = |s: usize, local: u8| -> u16 {
        let rec = &data[subsets_at + s * 72..subsets_at + s * 72 + 72];
        let count = u32_at(rec, 16) as usize;
        if (local as usize) < count.min(26) {
            u16::from_le_bytes([rec[20 + local as usize * 2], rec[21 + local as usize * 2]])
        } else {
            0xFFFF
        }
    };
    let mut vertex_bones = Vec::with_capacity(num_verts);
    let mut vertex_weights = Vec::with_capacity(num_verts);
    for v in 0..num_verts {
        let e = &data[envelopes + v * 8..envelopes + v * 8 + 8];
        let mut ids = [0xFFFFu16; 4];
        for k in 0..4 {
            let id = match table.get(v).copied().flatten() {
                Some(s) => subset_bone(s, e[k]),
                None => e[k] as u16,
            };
            if (id as usize) < num_bones {
                ids[k] = id;
            }
        }
        vertex_bones.push(ids);
        vertex_weights.push([e[4], e[5], e[6], e[7]]);
    }
    let mut corner_bones = Vec::with_capacity(faces.len() * 3);
    let mut corner_weights = Vec::with_capacity(faces.len() * 3);
    let mut corner_vertex = Vec::with_capacity(faces.len() * 3);
    for f in faces {
        for &v in f {
            corner_vertex.push(v);
            let v = v as usize;
            let e = &data[envelopes + v * 8..envelopes + v * 8 + 8];
            let mut ids = [0u16; 4];
            let mut ws = [0f32; 4];
            let mut sum = 0.0;
            for k in 0..4 {
                let w = e[4 + k] as f32 / 255.0;
                let id = match table.get(v).copied().flatten() {
                    Some(s) => subset_bone(s, e[k]),
                    None => e[k] as u16,
                };
                if w > 0.0 && (id as usize) < num_bones {
                    ids[k] = id;
                    ws[k] = w;
                    sum += w;
                }
            }
            // Studio uses the u8 weights / 255 as they are (no renormalising:
            // a vertex short of 255 is pulled toward the world origin, skin.rs).
            let _ = sum;
            corner_bones.push(ids);
            corner_weights.push(ws);
        }
    }
    Some(Skin { bones, corner_bones, corner_weights, corner_vertex, vertex_bones, vertex_weights })
}

/// Versions 6.00/7.00: a sequence of chunks, each an 8-byte ASCII type, u32
/// chunk version, u32 data size, then the data. Geometry lives in `COREMESH`
/// (v1: u32 vertex count, 40-byte vertices, u32 face count, u32x3 faces; v2 is
/// Draco-compressed and unsupported). `LODS` v1 holds u16 LOD type, u8 HQ LOD
/// count, u32 LOD count, u32 face offsets. Other chunk types are skipped.
fn parse_chunked(body: &[u8], render_lods: Option<&mut MeshLods>) -> Result<MeshData, String> {
    let mut r = Reader::new(body);
    let mut core: Option<(Vec<Vertex>, Vec<[u32; 3]>)> = None;
    let mut lods: Vec<u32> = Vec::new();
    let mut lod_type = 0;
    let mut high_quality_count = 0;
    let mut skinning: Option<&[u8]> = None;
    while r.pos < body.len() {
        let header = r.take(16).map_err(|_| "mesh: truncated chunk header")?;
        let kind = &header[..8];
        let version = u32_at(header, 8);
        let size = u32_at(header, 12) as usize;
        let name = String::from_utf8_lossy(kind);
        let name = name.trim_end_matches('\0');
        let data = r
            .take(size)
            .map_err(|_| format!("mesh: truncated {name} chunk ({size} bytes declared)"))?;
        match kind {
            b"COREMESH" => match version {
                1 => {
                    if core.is_some() {
                        return Err("mesh: duplicate COREMESH chunk".into());
                    }
                    let mut c = Reader::new(data);
                    let num_verts = c.u32()? as usize;
                    let (verts, off) = read_vertices(data, c.pos, num_verts, 40)?;
                    let mut c = Reader { data, pos: off };
                    let num_faces =
                        c.u32().map_err(|_| "mesh: truncated COREMESH face count")? as usize;
                    let (faces, _) = read_faces(data, c.pos, num_faces, 12)?;
                    core = Some((verts, faces));
                }
                2 => {
                    if core.is_some() {
                        return Err("mesh: duplicate COREMESH chunk".into());
                    }
                    core = Some(decode_draco_core(data)?);
                }
                v => return Err(format!("mesh: unsupported COREMESH chunk version {v}")),
            },
            b"LODS\0\0\0\0" if version == 1 => {
                let mut c = Reader::new(data);
                lod_type = c.u16()?;
                high_quality_count = c.u8()?;
                let num_lods = c.u32()? as usize;
                lods = read_lods(data, c.pos, num_lods, 4)?;
            }
            b"SKINNING" if version == 1 => skinning = Some(data),
            // FACS, HSRAVIS, other LODS versions, unknown types.
            _ => {}
        }
    }
    let (verts, faces) = core.ok_or("mesh: no COREMESH chunk")?;
    let (mut m, render_faces) = build_lods(&verts, &faces, lods, render_lods, lod_type, high_quality_count)?;
    // SKINNING v1: u32 envelope count, envelopes, u32 bone count, bones,
    // u32 name bytes, names, u32 subset count, subsets.
    if let Some(d) = skinning {
        let n_env = u32_at(d, 0) as usize;
        let bones_count_at = 4 + n_env.saturating_mul(8);
        if n_env == verts.len() && bones_count_at + 4 <= d.len() {
            let num_bones = u32_at(d, bones_count_at) as usize;
            let bones_at = bones_count_at + 4;
            let names_count_at = bones_at.saturating_add(num_bones.saturating_mul(60));
            if names_count_at + 4 <= d.len() {
                let names_len = u32_at(d, names_count_at) as usize;
                let subsets_count_at = (names_count_at + 4).saturating_add(names_len);
                if subsets_count_at + 4 <= d.len() && num_bones > 0 {
                    let subsets = u32_at(d, subsets_count_at) as usize;
                    // read_skin wants names then subsets contiguous after the
                    // bones; here each is preceded by its count, so copy.
                    let mut flat = Vec::new();
                    flat.extend_from_slice(&d[4..bones_count_at]);
                    let env = 0;
                    let b_at = flat.len();
                    flat.extend_from_slice(d.get(bones_at..names_count_at).unwrap_or(&[]));
                    flat.extend_from_slice(d.get(names_count_at + 4..subsets_count_at).unwrap_or(&[]));
                    flat.extend_from_slice(d.get(subsets_count_at + 4..(subsets_count_at + 4).saturating_add(subsets.saturating_mul(72)).min(d.len())).unwrap_or(&[]));
                    m.skin = read_skin(&flat, env, n_env, b_at, num_bones, names_len, subsets, render_faces);
                }
            }
        }
    }
    Ok(m)
}

/// Validates a declared header size against the minimum the version needs.
fn check_header(declared: usize, min: usize, body_len: usize) -> Result<(), String> {
    if declared < min {
        return Err(format!(
            "mesh: header size {declared} smaller than required {min}"
        ));
    }
    if declared > body_len {
        return Err("mesh: truncated header".into());
    }
    Ok(())
}

/// Returns the end offset of `count * stride` bytes starting at `off`,
/// erroring (without allocating) if that runs past the data.
fn span_end(
    data: &[u8],
    off: usize,
    count: usize,
    stride: usize,
    what: &str,
) -> Result<usize, String> {
    count
        .checked_mul(stride)
        .and_then(|len| off.checked_add(len))
        .filter(|&end| end <= data.len())
        .ok_or_else(|| format!("mesh: truncated {what} ({count} x {stride} bytes at offset {off})"))
}

/// Position, normal, UV and RGBA colour (white when the format has none) of
/// one indexed vertex.
#[derive(Clone, Copy)]
struct Vertex {
    pos: Vec3,
    nrm: Vec3,
    uv: Vec2,
    col: [u8; 4],
}

const WHITE: [u8; 4] = [255; 4];

/// COREMESH v2: a u32 length, then a Draco bitstream holding the vertices
/// (Position, Normal, TexCoord attributes) and triangles, decoded with
/// draco-core (a pure-Rust decoder of Google's Draco format).
fn decode_draco_core(data: &[u8]) -> Result<(Vec<Vertex>, Vec<[u32; 3]>), String> {
    // Studio: a chunk under 4 bytes "is too small to hold the
    // compressed mesh data size"; a size past the chunk "exceeds" it.
    let head = crate::mech::COREMESH_V2_SIZE_BYTES;
    let mut c = Reader::new(data);
    let len = c.u32().map_err(|_| {
        "mesh: truncated Draco length (COREMESH chunk too small to hold the compressed mesh data size)"
    })? as usize;
    let bytes = data.get(head..head + len).ok_or(
        "mesh: truncated Draco data (Compressed mesh data size exceeds COREMESH chunk size)",
    )?;
    let mut buf = draco_core::decoder_buffer::DecoderBuffer::new(bytes);
    let mut mesh = draco_core::mesh::Mesh::new();
    draco_core::mesh_decoder::MeshDecoder::new()
        .decode(&mut buf, &mut mesh)
        .map_err(|e| format!("mesh: Draco decode failed: {e:?}"))?;
    // Studio's rule (, attributes looked up by unique id through
    //): id 0 position 3 × float32, 1 normal 3 × float32, 2 uv
    // 2 × float32, 3 tangent 4 × uint8, 4 colour 4 × uint8, all required.
    // Values are copied as they are (no flip) into its 40-byte vertex.
    use draco_core::draco_types::DataType as T;
    let n = mesh.num_points();
    let shapes = [
        (3u8, T::Float32),
        (3, T::Float32),
        (2, T::Float32),
        (4, T::Uint8),
        (4, T::Uint8),
    ];
    let mut attrs = Vec::with_capacity(crate::mech::DRACO_ATTRIBUTES);
    for (id, (k, t)) in shapes.iter().enumerate() {
        match mesh.attribute_by_unique_id(id as u32) {
            Some(a) if a.num_components() == *k && a.data_type() == *t => attrs.push(a),
            _ => {
                return Err(
                    "mesh: Decoded Draco mesh is missing or has malformed attributes".into(),
                )
            }
        }
    }
    let pos = attrs[0].read_f32s(n, 3);
    let nrm = attrs[1].read_f32s(n, 3);
    let uv = attrs[2].read_f32s(n, 2);
    let col = attrs[4].read_f32s(n, 4);
    let verts = (0..n)
        .map(|i| Vertex {
            pos: Vec3::new(pos[i * 3], pos[i * 3 + 1], pos[i * 3 + 2]),
            nrm: Vec3::new(nrm[i * 3], nrm[i * 3 + 1], nrm[i * 3 + 2]),
            uv: Vec2::new(uv[i * 2], uv[i * 2 + 1]),
            col: [0, 1, 2, 3].map(|k| col[i * 4 + k] as u8),
        })
        .collect();
    let mut faces = Vec::with_capacity(mesh.num_faces());
    for f in 0..mesh.num_faces() {
        let face = mesh
            .face(draco_core::geometry_indices::FaceIndex(f as u32))
            .map(|p| p.0);
        if face.iter().any(|&i| i as usize >= n) {
            return Err("mesh: Decoded Draco attribute value out of range".into());
        }
        faces.push(face);
    }
    Ok((verts, faces))
}

/// Reads position, normal, (when the record is >= 32 bytes) UV and (when it
/// is >= 40 bytes: pos, normal, uv, u8×4 tangent, u8×4 RGBA) colour from each
/// vertex record of `stride` bytes. UVs are kept as stored (v points down).
fn read_vertices(
    data: &[u8],
    off: usize,
    count: usize,
    stride: usize,
) -> Result<(Vec<Vertex>, usize), String> {
    if stride < 24 {
        return Err(format!("mesh: vertex size {stride} too small (need >= 24)"));
    }
    let end = span_end(data, off, count, stride, "vertices")?;
    let verts = data[off..end]
        .chunks_exact(stride)
        .map(|rec| Vertex {
            pos: Vec3::new(f32_at(rec, 0), f32_at(rec, 4), f32_at(rec, 8)),
            nrm: Vec3::new(f32_at(rec, 12), f32_at(rec, 16), f32_at(rec, 20)),
            uv: if stride >= 32 {
                Vec2::new(f32_at(rec, 24), f32_at(rec, 28))
            } else {
                Vec2::ZERO
            },
            col: if stride >= 40 {
                [rec[36], rec[37], rec[38], rec[39]]
            } else {
                WHITE
            },
        })
        .collect();
    Ok((verts, end))
}

/// Reads triangles (3 x u32 indices) from face records of `stride` bytes.
fn read_faces(
    data: &[u8],
    off: usize,
    count: usize,
    stride: usize,
) -> Result<(Vec<[u32; 3]>, usize), String> {
    if stride < 12 {
        return Err(format!("mesh: face size {stride} too small (need >= 12)"));
    }
    let end = span_end(data, off, count, stride, "faces")?;
    let faces = data[off..end]
        .chunks_exact(stride)
        .map(|rec| [u32_at(rec, 0), u32_at(rec, 4), u32_at(rec, 8)])
        .collect();
    Ok((faces, end))
}

/// Reads LOD face offsets (u32, first 4 bytes of each `stride`-byte entry).
fn read_lods(data: &[u8], off: usize, count: usize, stride: usize) -> Result<Vec<u32>, String> {
    if count == 0 {
        return Ok(Vec::new());
    }
    if stride < 4 {
        return Err(format!(
            "mesh: LOD entry size {stride} too small (need >= 4)"
        ));
    }
    let end = span_end(data, off, count, stride, "LOD offsets")?;
    Ok(data[off..end]
        .chunks_exact(stride)
        .map(|rec| u32_at(rec, 0))
        .collect())
}

/// Picks the highest-detail LOD's faces: `[lods[0], lods[1])` when there are
/// at least two LOD entries and that range is sane, otherwise all faces.
fn lod0_faces<'a>(faces: &'a [[u32; 3]], lods: &[u32]) -> &'a [[u32; 3]] {
    if let [a, b, ..] = *lods {
        let start = (a as usize).min(faces.len());
        let end = (b as usize).min(faces.len());
        if start < end {
            return &faces[start..end];
        }
    }
    faces
}

/// Match the ordinary LOD0 bounds even when lower levels include vertices
/// beyond the full-detail silhouette. An invalid table retains the original
/// LOD0 parser's compatibility behavior.
fn build_lods<'a>(
    verts: &[Vertex],
    faces: &'a [[u32; 3]],
    offsets: Vec<u32>,
    render_lods: Option<&mut MeshLods>,
    lod_type: u16,
    high_quality_count: u8,
) -> Result<(MeshData, &'a [[u32; 3]]), String> {
    if let Some(render_lods) = render_lods {
        if offsets.len() >= 3
            && offsets.first() == Some(&0)
            && offsets.last().is_some_and(|&end| end as usize == faces.len())
            && offsets.windows(2).all(|pair| pair[0] < pair[1])
        {
            let mut mesh = build_indexed(verts, faces)?;
            (mesh.min, mesh.max) = bounds(&mesh.positions[..offsets[1] as usize * 3]);
            *render_lods = MeshLods {
                face_offsets: offsets,
                lod_type,
                high_quality_count,
            };
            return Ok((mesh, faces));
        }
    }
    let lod0 = lod0_faces(faces, &offsets);
    Ok((build_indexed(verts, lod0)?, lod0))
}

/// De-indexes faces against vertex arrays; out-of-range indices are an error.
fn build_indexed(verts: &[Vertex], faces: &[[u32; 3]]) -> Result<MeshData, String> {
    let mut out = TriBuilder::with_capacity(faces.len());
    for f in faces {
        let i = f.map(|i| i as usize);
        if let Some(bad) = i.iter().find(|&&i| i >= verts.len()) {
            return Err(format!(
                "mesh: face index {bad} out of range ({} vertices)",
                verts.len()
            ));
        }
        let v = i.map(|i| verts[i]);
        out.push(v.map(|v| v.pos), v.map(|v| Some(v.nrm)), v.map(|v| v.uv));
        out.push_colors(v.map(|v| glam::Vec4::from_array(v.col.map(f32::from)) / 255.0));
    }
    Ok(out.finish())
}

/// Bounds-checked little-endian cursor over the binary header.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.data.len());
        let end = end.ok_or("mesh: truncated header")?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64, String> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes(b.try_into().unwrap()))
    }
}

/// Little-endian u32 at `off`; callers guarantee `off + 4 <= rec.len()`.
fn u32_at(rec: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([rec[off], rec[off + 1], rec[off + 2], rec[off + 3]])
}

/// Little-endian f32 at `off`; callers guarantee `off + 4 <= rec.len()`.
fn f32_at(rec: &[u8], off: usize) -> f32 {
    f32::from_bits(u32_at(rec, off))
}

// ---------------------------------------------------------------------------
// SolidMesh (unions: PartOperation.SolidMeshHolder)
// ---------------------------------------------------------------------------

/// Where a `SolidMesh` blob starts: at 0, or after the SolidMeshHolder's
/// header (14 bytes `03 01 <u32 size> … <u32 size>` in the places seen).
fn solid_mesh_start(bytes: &[u8]) -> Option<usize> {
    let head = &bytes[..bytes.len().min(64)];
    head.windows(9).position(|w| w == b"SolidMesh")
}

/// Studio's SolidMesh reader (Studio measurements
/// "Unions"): `SolidMesh` + u32 version 0, then
/// positions (u64 n, n × vec3), normals (vec3[]), UVs (u64 n, n × 2 f32),
/// per-corner colours (vec3[], sRGB 0..1: the child parts' colours), then
/// four delta-coded u32 lists: each triangle corner's position, normal, UV and
/// colour index.
fn parse_solid_mesh(b: &[u8]) -> Result<MeshData, String> {
    let mut r = Reader::new(b);
    r.take(9)?;
    let version = r.u32()?;
    if version > 1 {
        return Err(format!("SolidMesh: version {version} isn't read yet"));
    }
    let vec3s = |r: &mut Reader| -> Result<Vec<Vec3>, String> {
        let n = r.u64()? as usize;
        let raw = r.take(n.checked_mul(12).ok_or("SolidMesh: bad count")?)?;
        Ok(raw
            .chunks_exact(12)
            .map(|c| Vec3::new(f32_at(c, 0), f32_at(c, 4), f32_at(c, 8)))
            .collect())
    };
    let positions = vec3s(&mut r)?;
    let normals = vec3s(&mut r)?;
    let n_uv = r.u64()? as usize;
    let uv_raw = r.take(n_uv.checked_mul(8).ok_or("SolidMesh: bad count")?)?;
    let uvs: Vec<Vec2> = uv_raw
        .chunks_exact(8)
        .map(|c| Vec2::new(f32_at(c, 0), f32_at(c, 4)))
        .collect();
    let colors = vec3s(&mut r)?;
    let corners = delta_u32s(&mut r)?;
    let normal_ix = delta_u32s(&mut r)?;
    let uv_ix = delta_u32s(&mut r)?;
    let color_ix = delta_u32s(&mut r)?;
    if corners.len() % 3 != 0 {
        return Err("SolidMesh: corner count isn't a multiple of 3".into());
    }
    let mut out = TriBuilder::with_capacity(corners.len() / 3);
    for (t, tri) in corners.chunks_exact(3).enumerate() {
        let mut p = [Vec3::ZERO; 3];
        let mut nrm = [None; 3];
        let mut uv = [Vec2::ZERO; 3];
        for k in 0..3 {
            let c = t * 3 + k;
            p[k] = *positions
                .get(tri[k] as usize)
                .ok_or("SolidMesh: position index out of range")?;
            nrm[k] = normal_ix.get(c).and_then(|&i| normals.get(i as usize)).copied();
            uv[k] = uv_ix.get(c).and_then(|&i| uvs.get(i as usize)).copied().unwrap_or(Vec2::ZERO);
        }
        out.push(p, nrm, uv);
    }
    let mut m = out.finish();
    if m.positions.is_empty() || !m.positions.iter().all(|p| p.is_finite()) {
        return Err("SolidMesh: empty or non-finite geometry".into());
    }
    // Modern SolidMesh generates a plane for each triangle,
    // from its geometric normal, not the smooth corner normals.
    for tri in m.positions.chunks_exact(3) {
        let plane = solid_mesh_projection_plane(tri[0], tri[1], tri[2]);
        // 9..14 distinguish generated modern planes from CSGMDL's 1..6.
        m.projection_tags.extend([plane as u8 + 9; 3]);
    }
    if !colors.is_empty() && color_ix.len() == corners.len() {
        m.colors = color_ix
            .iter()
            .map(|&i| colors.get(i as usize).map(|c| c.extend(1.0)).unwrap_or(glam::Vec4::ZERO))
            .collect();
    }
    Ok(m)
}

/// Studio normalizes the triangle normal with FLT_MIN;
/// then adds X=.01/Y=.02 before choosing the first maximum.
/// The bias applies to unit normals, so it must not depend on triangle area.
fn solid_mesh_projection_plane(a: Vec3, b: Vec3, c: Vec3) -> usize {
    let cross = (b - a).cross(c - a);
    let n = cross / (cross.length() + f32::MIN_POSITIVE);
    let biased = n.abs() + Vec3::new(0.01, 0.02, 0.0);
    let axis = if biased.x >= biased.y && biased.x >= biased.z {
        0
    } else if biased.y >= biased.z {
        1
    } else {
        2
    };
    axis + if n[axis] < 0.0 { 3 } else { 0 }
}

/// The key that hides a CSGMDL header: MSVC `rand` seeded
/// with 1337, each value mod 127, 31 bytes, repeated.
fn csgmdl_key() -> [u8; 31] {
    let mut x: u32 = 1337;
    let mut k = [0u8; 31];
    for b in k.iter_mut() {
        x = x.wrapping_mul(0x343fd).wrapping_add(0x269ec3);
        *b = (((x >> 16) & 0x7fff) % 127) as u8;
    }
    k
}

/// A legacy union mesh (PartOperation.MeshData2 / MeshData): its first 10
/// bytes, un-hidden, read `CSGMDL` + u32 version.
fn csgmdl_header(bytes: &[u8]) -> Option<u32> {
    let k = csgmdl_key();
    let h: Vec<u8> = bytes.get(..10)?.iter().enumerate().map(|(i, b)| b ^ k[i % 31]).collect();
    (&h[..6] == b"CSGMDL").then(|| u32::from_le_bytes([h[6], h[7], h[8], h[9]]))
}

fn is_csgmdl(bytes: &[u8]) -> bool {
    csgmdl_header(bytes).is_some()
}

// Legacy cloud PartOperationAsset meshes encrypt the entire stream. Version 2
// has a 32-byte identifier, then fixed-stride vertices and u32 triangle indices.
fn parse_csgmdl_legacy(bytes: &[u8], version: u32) -> Result<MeshData, String> {
    let key = csgmdl_key();
    let decoded: Vec<u8> = bytes.iter().enumerate().map(|(i, b)| b ^ key[i % key.len()]).collect();
    let mut r = Reader::new(&decoded);
    r.take(42)?;
    let count = r.u32()? as usize;
    if count > 60000 { return Err("CSGMDL: vertex count over 60000".into()); }
    let stride = r.u32()? as usize;
    if stride != 84 { return Err(format!("CSGMDL v2: unsupported vertex stride {stride}")); }
    let raw = r.take(count.checked_mul(stride).ok_or("CSGMDL v2: vertex count")?)?;
    let ni = r.u32()? as usize;
    if ni > 120000 || ni % 3 != 0 { return Err("CSGMDL: index count".into()); }
    let indices = r.take(ni.checked_mul(4).ok_or("CSGMDL v2: index count")?)?;
    // Studio v4 branch: raw u32 indices, followed by
    // a u32-counted LOD offset array, not v5 delta coding.
    let indices = if version == 4 {
        let nl = r.u32()? as usize;
        if !(2..=20).contains(&nl) { return Err("CSGMDL v4: LOD count".into()); }
        let mut lods = Vec::with_capacity(nl);
        for _ in 0..nl { lods.push(r.u32()? as usize); }
        if lods.iter().any(|&i| i > ni || i % 3 != 0)
            || lods.windows(2).any(|w| w[0] > w[1]) {
            return Err("CSGMDL v4: invalid LOD bounds".into());
        }
        for ix in indices.chunks_exact(4) {
            if u32_at(ix, 0) as usize >= count { return Err("CSGMDL v4: index out of range".into()); }
        }
        &indices[lods[0] * 4..lods[1] * 4]
    } else { indices };
    let mut out = TriBuilder::with_capacity(indices.len() / 12);
    let mut colors = Vec::with_capacity(ni);
    let mut tags = Vec::with_capacity(ni);
    for tri in indices.chunks_exact(12) {
        let mut p = [Vec3::ZERO; 3];
        let mut n = [None; 3];
        let mut uv = [Vec2::ZERO; 3];
        for k in 0..3 {
            let ix = u32_at(tri, k * 4) as usize;
            if ix >= count { return Err("CSGMDL v2: index out of range".into()); }
            let v = &raw[ix * stride..(ix + 1) * stride];
            p[k] = Vec3::new(f32_at(v, 0), f32_at(v, 4), f32_at(v, 8));
            n[k] = Some(Vec3::new(f32_at(v, 12), f32_at(v, 16), f32_at(v, 20)));
            uv[k] = Vec2::new(f32_at(v, 32), f32_at(v, 36));
            if !p[k].is_finite() || !n[k].unwrap().is_finite() || !uv[k].is_finite() { return Err("CSGMDL: non-finite vertex".into()); }
            colors.push(glam::Vec4::new(v[24] as f32, v[25] as f32, v[26] as f32, v[27] as f32) / 255.0);
            tags.push(u32_at(v, 28).min(6) as u8);
        }
        out.push(p, n, uv);
    }
    let mut mesh = out.finish();
    mesh.colors = colors;
    mesh.projection_tags = tags;
    Ok(mesh)
}

/// CSGMDL version 5 (Studio 0.746, Studio; the implementation "Unions"),
/// after the 10-byte header, all per vertex and u16-counted (< 60001):
/// positions (vec3), normals (u32 byte count, then 3 × u16 each: (v − 0x7fff)
/// / 32767), colours (RGBA8), projection plane IDs (u8), UVs (2 × f32),
/// tangents (packed like normals, unused); then an i32 index count, a u32
/// byte length and the indices delta-coded as SolidMesh's; then a u8 LOD
/// count and that many u32 offsets: LOD 0 is indices[lod0..lod1].
/// Version 4 uses the legacy reader with an explicit LOD array.
fn parse_csgmdl(bytes: &[u8]) -> Result<MeshData, String> {
    let version = csgmdl_header(bytes).ok_or("CSGMDL: bad header")?;
    if version == 2 || version == 3 || version == 4 {
        return parse_csgmdl_legacy(bytes, version);
    }
    if version != 5 && version != 6 {
        return Err(format!("CSGMDL version {version} isn't read yet"));
    }
    let mut r = Reader::new(&bytes[10..]);
    let count = |r: &mut Reader| -> Result<usize, String> {
        let n = r.u16()? as usize;
        if n > 60000 {
            return Err("CSGMDL: count over 60000".into());
        }
        Ok(n)
    };
    let packed = |r: &mut Reader, n: usize| -> Result<Vec<Vec3>, String> {
        let nb = r.u32()? as usize;
        if nb != n * 6 {
            return Err("CSGMDL: packed vector size".into());
        }
        let raw = r.take(nb)?;
        Ok(raw
            .chunks_exact(6)
            .map(|c| {
                let g = |i: usize| (u16::from_le_bytes([c[i], c[i + 1]]) as i32 - 0x7fff) as f32 / 32767.0;
                Vec3::new(g(0), g(2), g(4))
            })
            .collect())
    };
    let n = count(&mut r)?;
    let positions: Vec<Vec3> = r
        .take(n * 12)?
        .chunks_exact(12)
        .map(|c| Vec3::new(f32_at(c, 0), f32_at(c, 4), f32_at(c, 8)))
        .collect();
    let nn = count(&mut r)?;
    let normals = if nn > 0 { packed(&mut r, nn)? } else { Vec::new() };
    let nc = count(&mut r)?;
    let colors: Vec<glam::Vec4> = r
        .take(nc * 4)?
        .chunks_exact(4)
        .map(|c| glam::Vec4::new(c[0] as f32, c[1] as f32, c[2] as f32, 255.0) / 255.0)
        .collect();
    let nd = count(&mut r)?;
    let tags = r.take(nd)?.to_vec();
    let nu = count(&mut r)?;
    let uvs: Vec<Vec2> = r
        .take(nu * 8)?
        .chunks_exact(8)
        .map(|c| Vec2::new(f32_at(c, 0), f32_at(c, 4)))
        .collect();
    let nt = count(&mut r)?;
    if nt > 0 {
        packed(&mut r, nt)?;
    }
    let ni = r.u32()? as usize;
    if ni == 0 || ni > 120000 {
        return Err("CSGMDL: index count".into());
    }
    let nb = r.u32()? as usize;
    let end = r.pos + nb;
    let mut idx = Vec::with_capacity(ni);
    let mut prev: u32 = 0;
    for i in 0..ni {
        let d = delta_value(&mut r)?;
        prev = if i == 0 { d as u32 } else { prev.wrapping_add(d as u32) };
        idx.push(prev);
    }
    if r.pos != end {
        return Err("CSGMDL: index bytes".into());
    }
    let nl = r.u8()? as usize;
    let mut lods = Vec::with_capacity(nl);
    for _ in 0..nl {
        lods.push(r.u32()? as usize);
    }
    let (a, b) = match lods.as_slice() {
        [a, b, ..] if a <= b && *b <= idx.len() => (*a, *b),
        _ => (0, idx.len()),
    };
    let tris = &idx[a..b - (b - a) % 3];
    let mut out = TriBuilder::with_capacity(tris.len() / 3);
    let mut corner_colors = Vec::with_capacity(tris.len());
    let mut corner_tags = Vec::with_capacity(tris.len());
    for t in tris.chunks_exact(3) {
        let mut p = [Vec3::ZERO; 3];
        let mut nrm = [None; 3];
        let mut uv = [Vec2::ZERO; 3];
        for k in 0..3 {
            let i = t[k] as usize;
            p[k] = *positions.get(i).ok_or("CSGMDL: index out of range")?;
            nrm[k] = normals.get(i).copied();
            uv[k] = uvs.get(i).copied().unwrap_or(Vec2::ZERO);
            corner_tags.push(tags.get(i).copied().unwrap_or(0));
            corner_colors.push(colors.get(i).copied().unwrap_or(glam::Vec4::ZERO));
        }
        out.push(p, nrm, uv);
    }
    let mut m = out.finish();
    if m.positions.is_empty() || !m.positions.iter().all(|p| p.is_finite()) {
        return Err("CSGMDL: empty or non-finite geometry".into());
    }
    m.projection_tags = corner_tags;
    if !colors.is_empty() {
        m.colors = corner_colors;
    }
    Ok(m)
}

/// One value of the 1-or-3-byte signed delta coding.
fn delta_value(r: &mut Reader) -> Result<i32, String> {
    let c = r.u8()?;
    let hi = ((c << 1) as i8 as i32) >> 1;
    Ok(if c & 0x80 == 0 {
        hi
    } else {
        let b1 = r.u8()? as i32;
        let b2 = r.u8()? as i32;
        (((hi << 8) | b1) << 8) | b2
    })
}

/// A delta-coded u32 list: u64 count, then per value one byte
/// (high bit clear: a 7-bit signed delta) or three (high bit set: a 23-bit
/// signed delta, big-endian); the first value is taken from 0.
fn delta_u32s(r: &mut Reader) -> Result<Vec<u32>, String> {
    let n = r.u64()? as usize;
    if n > r.data.len() - r.pos {
        return Err("SolidMesh: index list longer than the data".into());
    }
    let mut out = Vec::with_capacity(n);
    let mut prev: u32 = 0;
    for i in 0..n {
        let c = r.u8()?;
        let hi = ((c << 1) as i8 as i32) >> 1; // c's low 7 bits, sign-extended
        let d = if c & 0x80 == 0 {
            hi
        } else {
            let b1 = r.u8()? as i32;
            let b2 = r.u8()? as i32;
            (((hi << 8) | b1) << 8) | b2
        };
        prev = if i == 0 { d as u32 } else { prev.wrapping_add(d as u32) };
        out.push(prev);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Wavefront OBJ
// ---------------------------------------------------------------------------

/// Parses `v`, `vt`, `vn` and `f` records; other statements are ignored.
/// Polygons are fan-triangulated; corners without a normal get the flat face
/// normal, corners without a texture coordinate get (0,0). OBJ v points up, so
/// it is flipped to `1 - v`.
fn parse_obj(bytes: &[u8]) -> Result<MeshData, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut verts: Vec<Vec3> = Vec::new();
    // `v x y z r g b [a]` (the common vertex-colour extension), 0..1.
    let mut vcols: Vec<glam::Vec4> = Vec::new();
    let mut vnorms: Vec<Vec3> = Vec::new();
    let mut vtex: Vec<Vec2> = Vec::new();
    let mut out = TriBuilder::with_capacity(0);

    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let mut it = line.split_whitespace();
        let err = |msg: &str| format!("obj line {}: {msg}", lineno + 1);
        match it.next() {
            Some("v") => {
                verts.push(obj_vec3(&mut it).ok_or_else(|| err("bad vertex"))?);
                let rest: Vec<f32> = it.map_while(|s| s.parse::<f32>().ok()).collect();
                vcols.push(match rest.as_slice() {
                    [r, g, b, a, ..] => glam::Vec4::new(*r, *g, *b, *a),
                    [r, g, b] => glam::Vec4::new(*r, *g, *b, 1.0),
                    // `v x y z w` (rational weight) or nothing: no colour.
                    _ => glam::Vec4::ONE,
                }.clamp(glam::Vec4::ZERO, glam::Vec4::ONE));
            }
            Some("vn") => vnorms.push(obj_vec3(&mut it).ok_or_else(|| err("bad normal"))?),
            Some("vt") => {
                let mut f = || it.next().map(str::parse::<f32>);
                let u = f()
                    .and_then(Result::ok)
                    .ok_or_else(|| err("bad texture coordinate"))?;
                // v is optional in OBJ (1D textures); default 0.
                let v = f()
                    .unwrap_or(Ok(0.0))
                    .map_err(|_| err("bad texture coordinate"))?;
                vtex.push(Vec2::new(u, 1.0 - v));
            }
            Some("f") => {
                let mut corners: Vec<(Vec3, Option<Vec3>, Vec2, glam::Vec4)> = Vec::new();
                for tok in it {
                    let mut parts = tok.split('/');
                    let vi = parts.next().unwrap_or("");
                    let vt = parts.next().filter(|s| !s.is_empty());
                    let vn = parts.next().filter(|s| !s.is_empty());
                    let pi = obj_index(vi, verts.len())
                        .ok_or_else(|| err(&format!("bad vertex index {tok:?}")))?;
                    let (p, col) = (verts[pi], vcols[pi]);
                    let n = match vn {
                        Some(s) => Some(
                            obj_index(s, vnorms.len())
                                .map(|i| vnorms[i])
                                .ok_or_else(|| err(&format!("bad normal index {tok:?}")))?,
                        ),
                        None => None,
                    };
                    let t = match vt {
                        Some(s) => obj_index(s, vtex.len())
                            .map(|i| vtex[i])
                            .ok_or_else(|| err(&format!("bad texture index {tok:?}")))?,
                        None => Vec2::ZERO,
                    };
                    corners.push((p, n, t, col));
                }
                if corners.len() < 3 {
                    return Err(err("face with fewer than 3 vertices"));
                }
                for i in 1..corners.len() - 1 {
                    let c = [corners[0], corners[i], corners[i + 1]];
                    out.push(c.map(|c| c.0), c.map(|c| c.1), c.map(|c| c.2));
                    out.push_colors(c.map(|c| c.3));
                }
            }
            _ => {}
        }
    }
    if out.positions.is_empty() {
        return Err("not a Roblox mesh, and no OBJ faces found".into());
    }
    Ok(out.finish())
}

/// Reads the first three floats of a `v`/`vn` record (extra values ignored).
fn obj_vec3<'a>(it: &mut impl Iterator<Item = &'a str>) -> Option<Vec3> {
    let mut f = || it.next()?.parse::<f32>().ok();
    Some(Vec3::new(f()?, f()?, f()?))
}

/// Resolves a 1-based (or negative, relative-to-end) OBJ index to 0-based.
fn obj_index(s: &str, len: usize) -> Option<usize> {
    let i: i64 = s.parse().ok()?;
    let idx = if i > 0 {
        i - 1
    } else if i < 0 {
        len as i64 + i
    } else {
        return None;
    };
    (idx >= 0 && (idx as usize) < len).then_some(idx as usize)
}

// ---------------------------------------------------------------------------
// Shared output
// ---------------------------------------------------------------------------

/// Accumulates de-indexed triangles, repairing missing/degenerate normals.
struct TriBuilder {
    positions: Vec<Vec3>,
    normals: Vec<Vec3>,
    uvs: Vec<Vec2>,
    /// File vertex colours per corner (push_colors after each push); kept
    /// only when some corner is not opaque white.
    colors: Vec<glam::Vec4>,
}

fn bounds(positions: &[Vec3]) -> (Vec3, Vec3) {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for &position in positions {
        if position.is_finite() {
            min = min.min(position);
            max = max.max(position);
        }
    }
    if min.is_finite() && max.is_finite() {
        (min, max)
    } else {
        (Vec3::ZERO, Vec3::ZERO)
    }
}

impl TriBuilder {
    fn with_capacity(tris: usize) -> Self {
        // Cap the up-front reservation; the real size is bounded by input anyway.
        let n = tris.saturating_mul(3).min(1 << 20);
        Self {
            positions: Vec::with_capacity(n),
            normals: Vec::with_capacity(n),
            uvs: Vec::with_capacity(n),
            colors: Vec::new(),
        }
    }

    /// The vertex colours (RGBA 0..1) of the triangle just pushed.
    fn push_colors(&mut self, c: [glam::Vec4; 3]) {
        self.colors.extend(c);
    }

    /// Adds one triangle. A corner normal that is absent, zero or non-finite is
    /// replaced by the flat face normal (+Y if the triangle is degenerate).
    fn push(&mut self, p: [Vec3; 3], n: [Option<Vec3>; 3], uv: [Vec2; 3]) {
        let face = (p[1] - p[0])
            .cross(p[2] - p[0])
            .try_normalize()
            .unwrap_or(Vec3::Y);
        for k in 0..3 {
            self.positions.push(p[k]);
            self.normals
                .push(n[k].and_then(Vec3::try_normalize).unwrap_or(face));
            self.uvs.push(uv[k]);
        }
    }

    /// Computes bounds (ignoring non-finite components) and returns the mesh.
    fn finish(self) -> MeshData {
        let (min, max) = bounds(&self.positions);
        // All-white (or absent / partial) colours change nothing: leave them
        // out so the mesh draws exactly as before.
        let colors = if self.colors.len() == self.positions.len()
            && self.colors.iter().any(|c| *c != glam::Vec4::ONE)
        {
            self.colors
        } else {
            Vec::new()
        };
        MeshData {
            colors_tint: !colors.is_empty(),
            positions: self.positions,
            normals: self.normals,
            uvs: self.uvs,
            projection_tags: Vec::new(),
            colors,
            min,
            max,
            skin: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    // Public PartOperationAsset 428497732, referenced by Village v63 Leaves.
    #[test]
    fn village_cloud_union_leaves() {
        let bytes = include_bytes!("../../../tests/fixtures/village-leaves.asset.gz");
        let m = super::parse(bytes).unwrap();
        assert_eq!(m.positions.len(), 834);
        assert!((m.max - m.min - glam::Vec3::splat(8.0)).abs().max_element() < 0.001);
        assert!(m.positions.iter().all(|p| p.is_finite()));
        assert!(m.normals.iter().all(|n| n.is_finite() && (n.length() - 1.0).abs() < 0.001));
        assert_eq!(m.colors.len(), m.positions.len());
    }

    use super::*;

    /// Little-endian byte builder for synthetic binary meshes.
    #[derive(Default)]
    struct Buf(Vec<u8>);

    impl Buf {
        fn new(header: &str) -> Self {
            Buf(header.as_bytes().to_vec())
        }
        fn u8(&mut self, v: u8) -> &mut Self {
            self.0.push(v);
            self
        }
        fn u16(&mut self, v: u16) -> &mut Self {
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }
        fn u32(&mut self, v: u32) -> &mut Self {
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }
        fn f32(&mut self, v: f32) -> &mut Self {
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }
        fn zeros(&mut self, n: usize) -> &mut Self {
            self.0.resize(self.0.len() + n, 0);
            self
        }
        /// Vertex record: pos, normal, uv(2), tangent(4 x i8), then padding
        /// up to `size` (e.g. rgba for 40-byte vertices).
        fn vertex(&mut self, size: usize, p: [f32; 3], n: [f32; 3]) -> &mut Self {
            let start = self.0.len();
            for v in p.into_iter().chain(n) {
                self.f32(v);
            }
            self.f32(0.25).f32(0.75); // uv
            self.0.extend_from_slice(&[0, 0, 127, 127]); // tangent
            let written = self.0.len() - start;
            self.zeros(size - written)
        }
        fn face(&mut self, a: u32, b: u32, c: u32) -> &mut Self {
            self.u32(a).u32(b).u32(c)
        }
    }

    const UP: [f32; 3] = [0.0, 1.0, 0.0];

    /// Four vertices of a unit quad in the XZ plane plus one far-away vertex.
    fn quad_verts(b: &mut Buf, size: usize) {
        b.vertex(size, [0.0, 0.0, 0.0], UP)
            .vertex(size, [0.0, 0.0, 1.0], UP)
            .vertex(size, [1.0, 0.0, 1.0], [0.0, 0.0, 0.0]) // zero normal -> repaired
            .vertex(size, [1.0, 0.0, 0.0], UP)
            .vertex(size, [5.0, 5.0, 5.0], UP);
    }

    fn v2_bytes() -> Vec<u8> {
        let mut b = Buf::new("version 2.00\n");
        b.u16(12).u8(40).u8(12).u32(5).u32(2);
        quad_verts(&mut b, 40);
        b.face(0, 1, 2).face(0, 2, 3);
        b.0
    }

    fn v3_bytes() -> Vec<u8> {
        let mut b = Buf::new("version 3.00\n");
        b.u16(16).u8(40).u8(12).u16(4).u16(2).u32(5).u32(2);
        quad_verts(&mut b, 40);
        b.face(0, 1, 2).face(2, 3, 4); // second face is LOD1, must be dropped
        b.u32(0).u32(1);
        b.0
    }

    fn v4_bytes() -> Vec<u8> {
        let mut b = Buf::new("version 4.00\n");
        let names = b"Root\0";
        b.u16(24)
            .u16(0)
            .u32(5)
            .u32(3)
            .u16(3)
            .u16(1)
            .u32(names.len() as u32)
            .u16(0)
            .u8(0)
            .u8(0);
        quad_verts(&mut b, 40);
        for _ in 0..5 {
            b.0.extend_from_slice(&[0, 0, 0, 0, 255, 0, 0, 0]); // skinning
        }
        b.face(0, 1, 2).face(0, 2, 3).face(2, 3, 4);
        b.u32(0).u32(2).u32(3); // LOD0 = faces 0..2
        b.zeros(60); // one bone record (ignored)
        b.0.extend_from_slice(names);
        b.0
    }

    #[test]
    fn parse_all_render_lods_keeps_lod0_bounds_and_skin() {
        let bytes = v4_bytes();
        let full = parse(&bytes).unwrap();
        let (mesh, lods) = parse_with_lods(&bytes).unwrap();
        assert_eq!(lods.face_offsets, [0, 2, 3]);
        assert_eq!(mesh.positions.len(), 9);
        assert_eq!(mesh.positions[..6], full.positions);
        assert_eq!(mesh.positions[8], Vec3::splat(5.0));
        assert_eq!((mesh.min, mesh.max), (full.min, full.max));
        assert_eq!(mesh.skin.unwrap().corner_vertex, [0, 1, 2, 0, 2, 3, 2, 3, 4]);
    }

    #[test]
    fn render_lods_with_missing_end_preserve_lod0() {
        let bytes = v3_bytes();
        let (mesh, lods) = parse_with_lods(&bytes).unwrap();
        assert!(lods.face_offsets.is_empty());
        assert_eq!(mesh, parse(&bytes).unwrap());
    }

    fn v5_bytes() -> Vec<u8> {
        let mut b = Buf::new("version 5.00\r\n");
        b.u16(32)
            .u16(0)
            .u32(5)
            .u32(2)
            .u16(0)
            .u16(0)
            .u32(0)
            .u16(0)
            .u8(0)
            .u8(0);
        b.u32(1).u32(0); // FACS format, size
        quad_verts(&mut b, 40);
        b.face(0, 1, 2).face(0, 2, 3);
        b.0
    }

    fn assert_quad(m: &MeshData) {
        assert_eq!(m.positions.len(), 6);
        assert_eq!(m.normals.len(), 6);
        assert_eq!(m.min, Vec3::ZERO);
        assert_eq!(m.max, Vec3::new(1.0, 0.0, 1.0));
        // Winding (0,1,2) in XZ gives a +Y face normal, so the zero normal
        // of vertex 2 becomes +Y as well.
        for n in &m.normals {
            assert!((*n - Vec3::Y).length() < 1e-6, "normal {n:?}");
        }
    }

    #[test]
    fn v1_text() {
        let src = "version 1.00\r\n1\n\
            [2,0,0][0,0,1][0,0,0]\
            [0,2,0][0,0,0][1,0,0]\
            [0,0,2][nan,0,0][0,1,0]";
        let m = parse(src.as_bytes()).unwrap();
        assert_eq!(m.positions, vec![Vec3::X, Vec3::Y, Vec3::Z]); // scaled by 0.5
        assert_eq!(m.normals[0], Vec3::Z);
        let face = Vec3::ONE.normalize();
        assert!((m.normals[1] - face).length() < 1e-6); // zero -> face normal
        assert!((m.normals[2] - face).length() < 1e-6); // NaN -> face normal
        assert_eq!(m.min, Vec3::ZERO);
        assert_eq!(m.max, Vec3::ONE);

        let v101 = src.replace("1.00", "1.01");
        let m = parse(v101.as_bytes()).unwrap();
        assert_eq!(m.positions[0], Vec3::new(2.0, 0.0, 0.0)); // no scaling
    }

    #[test]
    fn v1_truncated() {
        let src =
            "version 1.00\n2\n[1,0,0][0,0,1][0,0,0][0,1,0][0,0,1][0,0,0][0,0,1][0,0,1][0,0,0]";
        assert!(parse(src.as_bytes()).is_err());
        assert!(parse(b"version 1.01\n999999999999999999\n[1,2,3]").is_err());
        assert!(parse(b"version 1.01\n1\n[1,2,3").is_err());
    }

    #[test]
    fn v2_binary() {
        assert_quad(&parse(&v2_bytes()).unwrap());
    }

    #[test]
    fn v2_36_byte_vertices_and_long_header() {
        // Header declares 16 bytes (4 unknown trailing bytes) and 36-byte vertices.
        let mut b = Buf::new("version 2.00\n");
        b.u16(16).u8(36).u8(12).u32(5).u32(2).u32(0xDEADBEEF);
        quad_verts(&mut b, 36);
        b.face(0, 1, 2).face(0, 2, 3);
        assert_quad(&parse(&b.0).unwrap());
    }

    #[test]
    fn v3_uses_lod0_only() {
        let m = parse(&v3_bytes()).unwrap();
        assert_eq!(m.positions.len(), 3);
        assert_eq!(m.positions[2], Vec3::new(1.0, 0.0, 1.0));
        assert_eq!(m.max, Vec3::new(1.0, 0.0, 1.0)); // vertex 4 (5,5,5) unused
    }

    #[test]
    fn v3_single_lod_uses_all_faces() {
        let mut b = Buf::new("version 3.01\n");
        b.u16(16).u8(40).u8(12).u16(4).u16(1).u32(5).u32(2);
        quad_verts(&mut b, 40);
        b.face(0, 1, 2).face(2, 3, 4);
        b.u32(0);
        let m = parse(&b.0).unwrap();
        assert_eq!(m.positions.len(), 6);
        assert_eq!(m.max, Vec3::splat(5.0));
    }

    #[test]
    fn v4_with_skinning() {
        assert_quad(&parse(&v4_bytes()).unwrap());
    }

    #[test]
    fn v5_with_facs_header() {
        assert_quad(&parse(&v5_bytes()).unwrap());
    }

    #[test]
    fn obj_quad() {
        let src = "# quad\nv 0 0 0\nv 0 0 1\nv 1 0 1\nv 1 0 0\nf 1 2 3 4\n";
        assert_quad(&parse(src.as_bytes()).unwrap());
    }

    #[test]
    fn obj_index_forms() {
        let src = "v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nvn 0 0 1\n\
                   f 1/1/1 2//1 -1\n\
                   f -3/1 -2 3/1/-1\n";
        let m = parse(src.as_bytes()).unwrap();
        assert_eq!(m.positions.len(), 6);
        assert_eq!(m.positions[1], Vec3::X);
        assert_eq!(m.positions[2], Vec3::Y);
        for n in &m.normals {
            assert!((*n - Vec3::Z).length() < 1e-6);
        }
        assert!(parse(b"v 0 0 0\nf 1 2 3\n").is_err()); // index out of range
        assert!(parse(b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 0 1 2\n").is_err()); // zero index
    }

    #[test]
    fn truncated_files_error() {
        for full in [v2_bytes(), v3_bytes()] {
            assert!(parse(&full).is_ok());
            for len in 0..full.len() {
                assert!(parse(&full[..len]).is_err(), "prefix {len} parsed");
            }
        }
        // Formats with unread trailing data: must at least never panic.
        for full in [v4_bytes(), v5_bytes()] {
            for len in 0..full.len() {
                let _ = parse(&full[..len]);
            }
        }
    }

    #[test]
    fn bad_indices_and_huge_counts() {
        let mut b = Buf::new("version 2.00\n");
        b.u16(12).u8(40).u8(12).u32(3).u32(1);
        quad_verts(&mut b, 40); // 5 written, header says 3: extra bytes are fine
        b.0.truncate(b.0.len() - 80);
        b.face(0, 1, 7);
        assert!(parse(&b.0).is_err());

        let mut b = Buf::new("version 4.01\n");
        b.u16(24)
            .u16(0)
            .u32(u32::MAX)
            .u32(u32::MAX)
            .u16(u16::MAX)
            .u16(u16::MAX)
            .u32(0)
            .u16(0)
            .u8(0)
            .u8(0);
        assert!(parse(&b.0).is_err());

        let mut b = Buf::new("version 2.00\n");
        b.u16(4).u8(40).u8(12).u32(0).u32(0); // header size below minimum
        assert!(parse(&b.0).is_err());
    }

    #[test]
    fn unsupported_versions() {
        let mut b = Buf::new("version 8.00\n");
        b.u16(0).zeros(64);
        let e = parse(&b.0).unwrap_err();
        assert!(e.contains("unsupported"), "{e}");
        // Chunked header bytes that don't form a whole chunk.
        let mut b = Buf::new("version 6.00\n");
        b.u16(0).zeros(64);
        assert!(parse(&b.0).is_err());
        assert!(parse(b"version 7.00\nCOREMESH\x00\x00").is_err());
        assert!(parse(b"version 6.00").is_err());
        assert!(parse(b"version 6.00\n")
            .unwrap_err()
            .contains("no COREMESH"));
    }

    #[test]
    fn v2_uvs_as_stored() {
        let mut b = Buf::new("version 2.00\n");
        b.u16(12).u8(40).u8(12).u32(3).u32(1);
        for (i, p) in [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]
            .into_iter()
            .enumerate()
        {
            let i = i as f32;
            b.vertex(40, p, UP);
            let uv_at = b.0.len() - 16; // uv sits 16 bytes before the record end
            b.0[uv_at..uv_at + 8].copy_from_slice(
                &[(i * 0.5).to_le_bytes(), (1.0 - i * 0.25).to_le_bytes()].concat(),
            );
        }
        b.face(0, 1, 2);
        let m = parse(&b.0).unwrap();
        assert_eq!(
            m.uvs,
            vec![
                Vec2::new(0.0, 1.0),
                Vec2::new(0.5, 0.75),
                Vec2::new(1.0, 0.5)
            ]
        );
        // Default helper uvs for the other binary versions.
        for bytes in [v3_bytes(), v4_bytes(), v5_bytes()] {
            let m = parse(&bytes).unwrap();
            assert_eq!(m.uvs.len(), m.positions.len());
            assert!(m.uvs.iter().all(|&t| t == Vec2::new(0.25, 0.75)));
        }
    }

    #[test]
    fn v1_and_obj_uvs_flip_v() {
        let src = "version 1.01\n1\n[0,0,0][0,1,0][0.25,0.25,0][1,0,0][0,1,0][1,0,0][0,0,1][0,1,0][0,1,0]";
        let m = parse(src.as_bytes()).unwrap();
        assert_eq!(
            m.uvs,
            vec![
                Vec2::new(0.25, 0.75),
                Vec2::new(1.0, 1.0),
                Vec2::new(0.0, 0.0)
            ]
        );

        let src = "v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nvt 1 0.25\nvt 0.5 1\n\
                   f 1/1 2/2/ 3/3\nf 1 2 3\n";
        let m = parse(src.as_bytes()).unwrap();
        assert_eq!(m.uvs.len(), 6);
        assert_eq!(
            &m.uvs[..3],
            &[
                Vec2::new(0.0, 1.0),
                Vec2::new(1.0, 0.75),
                Vec2::new(0.5, 0.0)
            ]
        );
        assert!(m.uvs[3..].iter().all(|&t| t == Vec2::ZERO)); // no vt -> (0,0)
        assert!(parse(b"v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nf 1/2 2/1 3/1\n").is_err());
        assert!(parse(b"v 0 0 0\nvt x 0\n").is_err());
    }

    /// Appends one v6/v7 chunk.
    fn chunk(b: &mut Buf, kind: &[u8; 8], version: u32, data: &[u8]) {
        b.0.extend_from_slice(kind);
        b.u32(version).u32(data.len() as u32);
        b.0.extend_from_slice(data);
    }

    /// COREMESH v1 payload: the five quad vertices and three faces.
    fn coremesh_v1() -> Vec<u8> {
        let mut c = Buf::default();
        c.u32(5);
        quad_verts(&mut c, 40);
        c.u32(3).face(0, 1, 2).face(0, 2, 3).face(2, 3, 4);
        c.0
    }

    /// v6 with LODS (LOD0 = faces 0..2), a SKINNING chunk, then COREMESH last
    /// so that every strict prefix is missing required data.
    fn v6_bytes() -> Vec<u8> {
        let mut b = Buf::new("version 6.00\n");
        let mut lods = Buf::default();
        lods.u16(0).u8(1).u32(3).u32(0).u32(2).u32(3);
        chunk(&mut b, b"LODS\0\0\0\0", 1, &lods.0);
        chunk(&mut b, b"SKINNING", 1, &[0; 12]);
        chunk(&mut b, b"COREMESH", 1, &coremesh_v1());
        b.0
    }

    #[test]
    fn v6_coremesh_with_lods() {
        let bytes = v6_bytes();
        let m = parse(&bytes).unwrap();
        assert_quad(&m);
        assert!(m.uvs.iter().all(|&t| t == Vec2::new(0.25, 0.75)));

        let (all, lods) = parse_with_lods(&bytes).unwrap();
        assert_eq!(lods.face_offsets, [0, 2, 3]);
        assert_eq!(lods.high_quality_count, 1);
        assert_eq!(all.positions.len(), 9);
        assert_eq!(all.positions[..6], m.positions);
        assert_eq!((all.min, all.max), (m.min, m.max));
    }

    #[test]
    fn v7_draco_bad_stream_is_an_error() {
        // A length past the chunk, then a stream that isn't Draco.
        let mut b = Buf::new("version 7.00\n");
        chunk(&mut b, b"COREMESH", 2, &[1, 2, 3, 4]);
        assert!(parse(&b.0).unwrap_err().contains("truncated Draco"));
        let mut b = Buf::new("version 7.00\n");
        chunk(
            &mut b,
            b"COREMESH",
            2,
            &[4, 0, 0, 0, b'N', b'O', b'P', b'E'],
        );
        assert!(parse(&b.0).unwrap_err().contains("Draco decode failed"));
    }

    #[test]
    fn v7_draco_decodes() {
        // A Draco triangle made with draco-core's encoder, in a COREMESH v2 chunk.
        // Roblox's layout: position, normal, uv (float32), tangent and colour
        // (4 × uint8), unique ids 0..4.
        use draco_core::draco_types::DataType as T;
        use draco_core::geometry_attribute::{GeometryAttributeType as G, PointAttribute};
        use draco_core::geometry_indices::{FaceIndex, PointIndex};
        let build = |all: bool| {
            let mut mesh = draco_core::mesh::Mesh::new();
            let layout: &[(G, u8, T)] = &[
                (G::Position, 3, T::Float32),
                (G::Normal, 3, T::Float32),
                (G::TexCoord, 2, T::Float32),
                (G::Generic, 4, T::Uint8),
                (G::Color, 4, T::Uint8),
            ];
            let tri = [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
            for (id, (g, k, t)) in layout.iter().enumerate().take(if all { 5 } else { 1 }) {
                let mut a = PointAttribute::new();
                a.init(*g, *k, *t, false, 3);
                for p in 0..3 {
                    let bytes: Vec<u8> = if *t == T::Float32 {
                        (0..*k as usize)
                            .flat_map(|c| {
                                match id {
                                    0 => tri[p][c],
                                    1 => [0.0, 0.0, 1.0][c],
                                    _ => tri[p][c] * 0.5,
                                }
                                .to_le_bytes()
                            })
                            .collect()
                    } else {
                        vec![128; *k as usize]
                    };
                    a.buffer_mut().write(p * bytes.len(), &bytes);
                }
                mesh.add_attribute(a);
            }
            mesh.set_num_faces(1);
            mesh.set_face(FaceIndex(0), [PointIndex(0), PointIndex(1), PointIndex(2)]);
            let stream = encode_draco(&mesh);
            let mut data = (stream.len() as u32).to_le_bytes().to_vec();
            data.extend_from_slice(&stream);
            let mut b = Buf::new("version 7.00\n");
            chunk(&mut b, b"COREMESH", 2, &data);
            b.0
        };
        let m = parse(&build(true)).unwrap();
        assert_eq!(m.positions.len(), 3);
        assert!((m.max - Vec3::new(1.0, 1.0, 0.0)).length() < 1e-3);
        assert!(m.normals.iter().all(|n| (n.z - 1.0).abs() < 1e-3));
        // Studio refuses a stream without all five.
        assert!(parse(&build(false))
            .unwrap_err()
            .contains("missing or has malformed attributes"));
    }

    /// draco-core's encoder (enabled for tests only, see Cargo.toml).
    fn encode_draco(mesh: &draco_core::mesh::Mesh) -> Vec<u8> {
        let mut enc = draco_core::mesh_encoder::MeshEncoder::new();
        enc.set_mesh(mesh.clone());
        let opts = draco_core::encoder_options::EncoderOptions::new();
        let mut out = draco_core::encoder_buffer::EncoderBuffer::new();
        enc.encode(&opts, &mut out).expect("draco encode");
        out.data().to_vec()
    }

    #[test]
    fn chunked_unknown_chunks_skipped() {
        let mut b = Buf::new("version 7.00\n");
        chunk(&mut b, b"HSRAVIS\0", 1, &[0xFF; 9]);
        chunk(&mut b, b"ZZZZZZZZ", 42, &[7; 5]);
        chunk(&mut b, b"COREMESH", 1, &coremesh_v1());
        chunk(&mut b, b"FACS\0\0\0\0", 1, &[]);
        chunk(&mut b, b"LODS\0\0\0\0", 9, &[0; 3]); // unknown LODS version: skipped
        let m = parse(&b.0).unwrap();
        assert_eq!(m.positions.len(), 9); // no usable LODS -> all faces
    }

    #[test]
    fn chunked_truncated_errors() {
        let full = v6_bytes();
        for len in "version 6.00\n".len() + 1..full.len() {
            assert!(parse(&full[..len]).is_err(), "prefix {len} parsed");
        }
        // Chunk size larger than the remaining data.
        let mut b = Buf::new("version 6.00\n");
        b.0.extend_from_slice(b"COREMESH");
        b.u32(1).u32(u32::MAX).u32(0);
        assert!(parse(&b.0).unwrap_err().contains("truncated"));
        // Counts inside COREMESH exceeding the chunk.
        let mut c = Buf::default();
        c.u32(u32::MAX);
        let mut b = Buf::new("version 6.00\n");
        chunk(&mut b, b"COREMESH", 1, &c.0);
        assert!(parse(&b.0).is_err());
    }

    #[test]
    fn garbage_never_panics() {
        let mut seed = 0x1234_5678u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..2000 {
            let len = (rnd() % 200) as usize;
            let mut data: Vec<u8> = (0..len).map(|_| rnd() as u8).collect();
            let prefix: &[u8] = match rnd() % 9 {
                0 => b"version 2.00\n",
                1 => b"version 3.00\n",
                2 => b"version 4.00\n",
                3 => b"version 5.00\n",
                4 => b"version 1.00\n",
                5 => b"version 6.00\nCOREMESH\x01\x00\x00\x00",
                6 => b"version 7.00\nLODS\0\0\0\0\x01\x00\x00\x00",
                _ => b"",
            };
            data.splice(0..0, prefix.iter().copied());
            let _ = parse(&data);
        }
    }

    /// A v2.00 triangle with 40-byte vertices whose RGBA (bytes 36..40) is
    /// `cols`, one per vertex.
    fn v2_colored(cols: [[u8; 4]; 3]) -> Vec<u8> {
        let mut b = Buf::new("version 2.00\n");
        b.u16(12).u8(40).u8(12).u32(3).u32(1);
        for (k, c) in cols.iter().enumerate() {
            b.vertex(36, [k as f32, (k == 2) as u8 as f32, 0.0], [0.0, 0.0, 1.0]);
            b.0.extend_from_slice(c);
        }
        b.face(0, 1, 2);
        b.0
    }

    #[test]
    fn mesh_vertex_colours() {
        let m = parse(&v2_colored([[255, 0, 0, 255], [0, 255, 0, 128], [255, 255, 255, 255]])).unwrap();
        assert!(m.colors_tint);
        assert_eq!(m.colors.len(), 3);
        assert_eq!(m.colors[0], glam::Vec4::new(1.0, 0.0, 0.0, 1.0));
        assert_eq!(m.colors[1], glam::Vec4::new(0.0, 1.0, 0.0, 128.0 / 255.0));
        assert_eq!(m.colors[2], glam::Vec4::ONE);
        // The renderer's encoding: tint alpha a → -1 - a.
        let g = m.gpu_colors();
        assert_eq!(g[0].w, -2.0);
        assert!((g[1].w + 1.0 + 128.0 / 255.0).abs() < 1e-6);
        // v4 / v5 / v6 COREMESH share the 40-byte layout; the v4 path too.
        let mut v4 = Buf::new("version 4.00\n");
        v4.u16(24).u16(0).u32(3).u32(1).u16(0).u16(0).u32(0).u16(0).u8(0).u8(0);
        v4.0.extend_from_slice(&v2_colored([[10, 20, 30, 255]; 3])[13 + 12..13 + 12 + 120]);
        v4.face(0, 1, 2);
        let m4 = parse(&v4.0).unwrap();
        assert_eq!(m4.colors[0], glam::Vec4::new(10.0, 20.0, 30.0, 255.0) / 255.0);
    }

    #[test]
    fn mesh_white_or_absent_colours_stay_unset() {
        let m = parse(&v2_colored([[255; 4]; 3])).unwrap();
        assert!(m.colors.is_empty() && !m.colors_tint);
        // 36-byte vertices carry no colour.
        let mut b = Buf::new("version 2.00\n");
        b.u16(12).u8(36).u8(12).u32(3).u32(1);
        for k in 0..3 {
            b.vertex(36, [k as f32, (k == 2) as u8 as f32, 0.0], [0.0, 0.0, 1.0]);
        }
        b.face(0, 1, 2);
        assert!(parse(&b.0).unwrap().colors.is_empty());
        // Union colours keep their replace semantics.
        assert_eq!(MeshData { colors_tint: false, ..m.clone() }.gpu_colors(), m.colors);
    }

    #[test]
    fn obj_vertex_colours() {
        let src = "v 0 0 0 1 0 0\nv 1 0 0 0 1 0 0.5\nv 0 1 0\nf 1 2 3\n";
        let m = parse(src.as_bytes()).unwrap();
        assert!(m.colors_tint);
        assert_eq!(m.colors, vec![
            glam::Vec4::new(1.0, 0.0, 0.0, 1.0),
            glam::Vec4::new(0.0, 1.0, 0.0, 0.5),
            glam::Vec4::ONE,
        ]);
        // Plain `v x y z` and `v x y z w`: no colours.
        let plain = parse(b"v 0 0 0 1\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        assert!(plain.colors.is_empty() && !plain.colors_tint);
    }
}

#[cfg(test)]
mod csg_projection_tests {
    use super::*;
    #[test]
    fn keeps_plane_ids_when_expanding_indexed_corners() {
        let mut b = b"CSGMDL".to_vec();
        b.extend(5u32.to_le_bytes());
        let key = csgmdl_key();
        for (i, v) in b.iter_mut().enumerate() { *v ^= key[i % key.len()]; }
        b.extend(3u16.to_le_bytes());
        for v in [0.0f32,0.0,0.0,1.0,0.0,0.0,0.0,1.0,0.0] { b.extend(v.to_le_bytes()); }
        b.extend(0u16.to_le_bytes()); // normals
        b.extend(0u16.to_le_bytes()); // colours
        b.extend(3u16.to_le_bytes()); b.extend([1,5,0]);
        b.extend(3u16.to_le_bytes());
        for v in [0.25f32,0.75,0.5,0.5,1.0,1.0] { b.extend(v.to_le_bytes()); }
        b.extend(0u16.to_le_bytes()); // tangents
        b.extend(3u32.to_le_bytes()); b.extend(3u32.to_le_bytes()); b.extend([0,1,1]);
        b.push(0); // LODs
        let m = parse(&b).unwrap();
        assert_eq!(m.projection_tags, [1,5,0]);
        assert_eq!(m.uvs[0], Vec2::new(0.25,0.75));
    }
}

#[cfg(test)]
mod solid_plane_bias_tests {
    use super::*;

    #[test]
    fn projection_bias_is_normalized_and_signed() {
        // Equal X/Y slopes prefer Y, even when the triangle area changes.
        for scale in [0.001, 1.0, 1000.0] {
            let a = Vec3::ZERO;
            let b = Vec3::Z * scale;
            let c = Vec3::new(1.0, -1.0, 0.0) * scale;
            assert_eq!(solid_mesh_projection_plane(a, b, c), 1);
            assert_eq!(solid_mesh_projection_plane(a, c, b), 4);
        }
        // The X bias beats Z for equal X/Z; degenerate triangles choose Y.
        assert_eq!(solid_mesh_projection_plane(Vec3::ZERO, Vec3::Y,
            Vec3::new(-1.0, 0.0, 1.0)), 0);
        assert_eq!(solid_mesh_projection_plane(Vec3::ZERO, Vec3::ZERO, Vec3::ZERO), 1);
    }
}

#[cfg(test)]
mod csg_v4_tests {
    use super::*;
    #[test]
    fn actual_laser_tag_asset() {
        let m = parse(include_bytes!("../../../tests/fixtures/laser-tag-9912496701.rbxm")).unwrap();
        assert!(m.positions.len() > 36);
        assert_eq!(m.positions.len() % 3, 0);
        assert!(m.min.is_finite() && m.max.is_finite());
        assert!((m.max - m.min).min_element() > 0.0);
        assert_eq!(m.colors.len(), m.positions.len());
        assert_eq!(m.uvs.len(), m.positions.len());
        assert!(m.normals.iter().all(|v| v.is_finite()));
        assert!(m.projection_tags.iter().all(|&v| v <= 6));
        eprintln!("LaserTag corners={} bounds={:?}..{:?}", m.positions.len(), m.min, m.max);
        let asset = include_bytes!("../../../tests/fixtures/laser-tag-9912496701.rbxm");
        let dom = rbx_binary::from_reader(std::io::Cursor::new(asset)).unwrap();
        let blob = dom.descendants().find_map(|i| match i.properties.get(&"MeshData".into()) {
            Some(rbx_dom_weak::types::Variant::BinaryString(b)) => Some(AsRef::<[u8]>::as_ref(b).to_vec()), _ => None
        }).unwrap();
        assert_eq!(csgmdl_header(&blob), Some(4));
        let key = csgmdl_key();
        let mut decoded: Vec<u8> = blob.iter().enumerate().map(|(i,b)| b ^ key[i%31]).collect();
        let index_at = 50 + u32_at(&decoded, 42) as usize * 84;
        let lod_at = index_at + 4 + u32_at(&decoded, index_at) as usize * 4;
        decoded[lod_at+8..lod_at+12].copy_from_slice(&u32::MAX.to_le_bytes());
        let bad: Vec<u8> = decoded.iter().enumerate().map(|(i,b)| b ^ key[i%31]).collect();
        assert!(parse(&bad).unwrap_err().contains("LOD bounds"));
        for n in [0, 9, 42, 49, index_at, lod_at, blob.len()-1] {
            assert!(parse(&blob[..n]).is_err());
        }

    }
}

// ------------------------------------------------------------------- FACS

/// A mesh's FACS control code (Roblox's head meshes name them c_JD, l_EC …)
/// → the FaceControls property. Full names pass through.
pub fn control_property(code: &str) -> &str {
    match code {
        "c_COR" => "Corrugator", "c_CR" => "ChinRaiser", "c_CRUL" => "ChinRaiserUpperLip",
        "c_ELD" => "EyesLookDown", "c_ELL" => "EyesLookLeft", "c_ELR" => "EyesLookRight",
        "c_ELU" => "EyesLookUp", "c_FN" => "Funneler", "c_FP" => "FlatPucker", "c_JD" => "JawDrop",
        "c_JL" => "JawLeft", "c_JR" => "JawRight", "c_LLS" => "LowerLipSuck", "c_LP" => "LipPresser",
        "c_LPT" => "LipsTogether", "c_ML" => "MouthLeft", "c_MR" => "MouthRight", "c_PK" => "Pucker",
        "c_TD" => "TongueDown", "c_TO" => "TongueOut", "c_TU" => "TongueUp", "c_ULS" => "UpperLipSuck",
        "l_BL" => "LeftBrowLowerer", "l_CHP" => "LeftCheekPuff", "l_CHR" => "LeftCheekRaiser",
        "l_DM" => "LeftDimpler", "l_EC" => "LeftEyeClosed", "l_EULR" => "LeftEyeUpperLidRaiser",
        "l_IBR" => "LeftInnerBrowRaiser", "l_LCD" => "LeftLipCornerDown", "l_LCP" => "LeftLipCornerPuller",
        "l_LLD" => "LeftLowerLipDepressor", "l_LS" => "LeftLipStretcher", "l_NW" => "LeftNoseWrinkler",
        "l_OBR" => "LeftOuterBrowRaiser", "l_ULR" => "LeftUpperLipRaiser",
        "r_BL" => "RightBrowLowerer", "r_CHP" => "RightCheekPuff", "r_CHR" => "RightCheekRaiser",
        "r_DM" => "RightDimpler", "r_EC" => "RightEyeClosed", "r_EULR" => "RightEyeUpperLidRaiser",
        "r_IBR" => "RightInnerBrowRaiser", "r_LCD" => "RightLipCornerDown", "r_LCP" => "RightLipCornerPuller",
        "r_LLD" => "RightLowerLipDepressor", "r_LS" => "RightLipStretcher", "r_NW" => "RightNoseWrinkler",
        "r_OBR" => "RightOuterBrowRaiser", "r_ULR" => "RightUpperLipRaiser",
        other => other,
    }
}

/// A mesh's FACS rig: bone names, control names, per-bone per-column pose
/// (position, rotation in degrees), correctives as control-index tuples.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facs {
    pub bones: Vec<String>,
    pub controls: Vec<String>,
    /// [6][rows * cols]: px, py, pz, rx, ry, rz; column-major per row.
    pub mats: [Vec<f32>; 6],
    pub cols: usize,
    pub two: Vec<[u16; 2]>,
    pub three: Vec<[u16; 3]>,
}

struct Rd<'a> {
    b: &'a [u8],
    o: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.o..self.o.checked_add(n)?)?;
        self.o += n;
        Some(s)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
}

fn names(b: &[u8]) -> Vec<String> {
    b.split(|c| *c == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Parses a FACS data block (the format both mesh layouts share).
pub fn parse_facs_block(b: &[u8]) -> Option<Facs> {
    let mut r = Rd { b, o: 0 };
    let bone_names = r.u32()? as usize;
    let control_names = r.u32()? as usize;
    let quant = r.u64()? as usize;
    let two = r.u32()? as usize;
    let three = r.u32()? as usize;
    let bones = names(r.take(bone_names)?);
    let controls = names(r.take(control_names)?);
    let qb = r.take(quant)?;
    let mut q = Rd { b: qb, o: 0 };
    let mut mats: [Vec<f32>; 6] = Default::default();
    let mut cols = 0;
    for m in mats.iter_mut() {
        let version = q.u16()?;
        let rows = q.u32()? as usize;
        let c = q.u32()? as usize;
        cols = c;
        let n = rows.checked_mul(c)?;
        if n > 1 << 24 {
            return None;
        }
        match version {
            1 => {
                for _ in 0..n {
                    m.push(q.f32()?);
                }
            }
            2 => {
                let lo = q.f32()?;
                let hi = q.f32()?;
                for _ in 0..n {
                    let v = q.u16()? as f32;
                    m.push(lo + v * (hi - lo) / 65535.0);
                }
            }
            _ => return None,
        }
    }
    let tb = r.take(two)?;
    let two = tb
        .chunks_exact(4)
        .map(|c| [u16::from_le_bytes([c[0], c[1]]), u16::from_le_bytes([c[2], c[3]])])
        .collect();
    let hb = r.take(three)?;
    let three = hb
        .chunks_exact(6)
        .map(|c| {
            [
                u16::from_le_bytes([c[0], c[1]]),
                u16::from_le_bytes([c[2], c[3]]),
                u16::from_le_bytes([c[4], c[5]]),
            ]
        })
        .collect();
    Some(Facs { bones, controls, mats, cols, two, three })
}

/// Encodes a `Facs` rig into the binary FACS block format shared by v5.00
/// trailing FACS blocks and v6/v7 `FACS` chunks (uncompressed f32 matrices,
/// version 1).
pub fn encode_facs_block(f: &Facs) -> Vec<u8> {
    let mut bone_names = Vec::new();
    for b in &f.bones {
        bone_names.extend_from_slice(b.as_bytes());
        bone_names.push(0);
    }
    let mut control_names = Vec::new();
    for c in &f.controls {
        control_names.extend_from_slice(c.as_bytes());
        control_names.push(0);
    }
    let rows = f.bones.len();
    let cols = f.cols;
    let n = rows * cols;
    let mut quant = Vec::with_capacity(6 * (10 + n * 4));
    for m in &f.mats {
        quant.extend_from_slice(&1u16.to_le_bytes());
        quant.extend_from_slice(&(rows as u32).to_le_bytes());
        quant.extend_from_slice(&(cols as u32).to_le_bytes());
        for i in 0..n {
            let v = m.get(i).copied().unwrap_or(0.0);
            quant.extend_from_slice(&v.to_le_bytes());
        }
    }
    let mut two_bytes = Vec::with_capacity(f.two.len() * 4);
    for pair in &f.two {
        two_bytes.extend_from_slice(&pair[0].to_le_bytes());
        two_bytes.extend_from_slice(&pair[1].to_le_bytes());
    }
    let mut three_bytes = Vec::with_capacity(f.three.len() * 6);
    for triple in &f.three {
        three_bytes.extend_from_slice(&triple[0].to_le_bytes());
        three_bytes.extend_from_slice(&triple[1].to_le_bytes());
        three_bytes.extend_from_slice(&triple[2].to_le_bytes());
    }
    let mut out = Vec::with_capacity(
        24 + bone_names.len() + control_names.len() + quant.len() + two_bytes.len() + three_bytes.len(),
    );
    out.extend_from_slice(&(bone_names.len() as u32).to_le_bytes());
    out.extend_from_slice(&(control_names.len() as u32).to_le_bytes());
    out.extend_from_slice(&(quant.len() as u64).to_le_bytes());
    out.extend_from_slice(&(two_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&(three_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&bone_names);
    out.extend_from_slice(&control_names);
    out.extend_from_slice(&quant);
    out.extend_from_slice(&two_bytes);
    out.extend_from_slice(&three_bytes);
    out
}

/// The FACS rig of a mesh file, if it has one.
pub fn parse_mesh_facs(bytes: &[u8]) -> Option<Facs> {
    let owned;
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        use std::io::Read;
        let mut d = flate2::read::GzDecoder::new(bytes);
        let mut v = Vec::new();
        d.read_to_end(&mut v).ok()?;
        owned = v;
        &owned[..]
    } else {
        bytes
    };
    let nl = bytes.iter().position(|c| *c == b'\n')?;
    let ver = std::str::from_utf8(&bytes[..nl]).ok()?.trim().strip_prefix("version ")?.to_string();
    let body = &bytes[nl + 1..];
    if ver.starts_with("6.") || ver.starts_with("7.") {
        let mut r = Rd { b: body, o: 0 };
        while r.o + 16 <= body.len() {
            let kind = r.take(8)?;
            let _v = r.u32()?;
            let size = r.u32()? as usize;
            let data = r.take(size)?;
            if kind.starts_with(b"FACS") {
                let mut d = Rd { b: data, o: 0 };
                let n = d.u32()? as usize;
                return parse_facs_block(d.take(n)?);
            }
        }
        return None;
    }
    if !(ver.starts_with("4.") || ver.starts_with("5.")) {
        return None;
    }
    let mut r = Rd { b: body, o: 0 };
    let header = r.u16()? as usize;
    let _lod_type = r.u16()?;
    let verts = r.u32()? as usize;
    let faces = r.u32()? as usize;
    let lods = r.u16()? as usize;
    let bones = r.u16()? as usize;
    let bone_names = r.u32()? as usize;
    let subsets = r.u16()? as usize;
    let _hq = r.take(2)?;
    let (facs_format, facs_size) = if header >= 32 { (r.u32()?, r.u32()? as usize) } else { (0, 0) };
    if facs_size == 0 || facs_format == 0 {
        return None;
    }
    let mut off = header;
    off += verts * 40;
    if bones > 0 {
        off += verts * 8;
    }
    off += faces * 12 + lods * 4 + bones * 60 + bone_names + subsets * 72;
    parse_facs_block(body.get(off..off + facs_size)?)
}

/// Each face bone's pose for the given control values: (position, Euler
/// XYZ degrees).
pub fn pose(f: &Facs, value: &dyn Fn(&str) -> f32) -> Vec<(String, [f32; 3], [f32; 3])> {
    let n = f.controls.len();
    let mut w: Vec<f32> = f.controls.iter().map(|c| value(control_property(c))).collect();
    for t in &f.two {
        w.push(t.iter().map(|i| w.get(*i as usize).copied().unwrap_or(0.0)).product());
    }
    for t in &f.three {
        w.push(t.iter().map(|i| w.get(*i as usize).copied().unwrap_or(0.0)).product());
    }
    let cols = f.cols.max(1);
    let _ = n;
    // Only the columns with weight (a face usually moves a few controls).
    let live: Vec<(usize, f32)> = w.iter().copied().enumerate().take(cols).filter(|(_, x)| *x != 0.0).collect();
    f.bones
        .iter()
        .enumerate()
        .map(|(row, name)| {
            let mut acc = [0.0f32; 6];
            for (k, m) in f.mats.iter().enumerate() {
                for &(c, wc) in &live {
                    acc[k] += wc * m.get(row * cols + c).copied().unwrap_or(0.0);
                }
            }
            (name.clone(), [acc[0], acc[1], acc[2]], [acc[3], acc[4], acc[5]])
        })
        .collect()
}

#[cfg(test)]
mod facs_tests {
    use super::*;

    fn block() -> Vec<u8> {
        // 1 bone ("JawBone"), 2 controls (JawDrop, Pucker), one corrective.
        let bones = b"JawBone\0".to_vec();
        let controls = b"JawDrop\0Pucker\0".to_vec();
        let mut quant = Vec::new();
        for k in 0..6 {
            quant.extend(1u16.to_le_bytes());
            quant.extend(1u32.to_le_bytes());
            quant.extend(3u32.to_le_bytes()); // 2 controls + 1 corrective
            let vals: [f32; 3] = if k == 1 { [-0.5, 0.0, 0.25] } else if k == 3 { [20.0, 0.0, 0.0] } else { [0.0; 3] };
            for v in vals {
                quant.extend(v.to_le_bytes());
            }
        }
        let two: Vec<u8> = [0u16, 1u16].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut b = Vec::new();
        b.extend((bones.len() as u32).to_le_bytes());
        b.extend((controls.len() as u32).to_le_bytes());
        b.extend((quant.len() as u64).to_le_bytes());
        b.extend((two.len() as u32).to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend(bones);
        b.extend(controls);
        b.extend(quant);
        b.extend(two);
        b
    }

    #[test]
    fn facs_block_poses_bones_with_correctives() {
        let f = parse_facs_block(&block()).unwrap();
        assert_eq!(f.bones, vec!["JawBone"]);
        assert_eq!(f.controls, vec!["JawDrop", "Pucker"]);
        let p = pose(&f, &|c| if c == "JawDrop" { 1.0 } else if c == "Pucker" { 0.5 } else { 0.0 });
        // y: -0.5·1 + 0·0.5 + 0.25·(1·0.5); rx: 20·1
        assert!((p[0].1[1] - (-0.375)).abs() < 1e-6, "{p:?}");
        assert!((p[0].2[0] - 20.0).abs() < 1e-6);
    }

    #[test]
    fn chunked_mesh_finds_facs() {
        let blk = block();
        let mut m = b"version 7.00\n".to_vec();
        m.extend(b"COREMESH");
        m.extend(1u32.to_le_bytes());
        m.extend(0u32.to_le_bytes());
        m.extend(b"FACS\0\0\0\0");
        m.extend(1u32.to_le_bytes());
        m.extend(((blk.len() + 4) as u32).to_le_bytes());
        m.extend((blk.len() as u32).to_le_bytes());
        m.extend(&blk);
        assert_eq!(parse_mesh_facs(&m).unwrap().controls.len(), 2);
    }

    #[test]
    fn encode_facs_block_round_trips() {
        let orig = parse_facs_block(&block()).unwrap();
        let encoded = encode_facs_block(&orig);
        let decoded = parse_facs_block(&encoded).unwrap();
        assert_eq!(decoded, orig);
    }

    #[test]
    fn union_mesh_ignores_orphan_csgk_key_and_resolves_csg_dictionary() {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let key = b"CSGK62b5db54ca4f52fce1ca958f91edfb5c".to_vec();
        let u = InstanceBuilder::new("UnionOperation")
            .with_property("MeshData", rbx_dom_weak::types::BinaryString::from(key.clone()));
        let ur = u.referent();
        let doc = Document::from_play_dom(
            WeakDom::new(InstanceBuilder::new("DataModel").with_child(u)),
            "csgk-orphan".into(),
        );
        assert!(union_mesh(&doc, ur).is_none());

        // Minimal valid 1-triangle SolidMesh blob (version 0).
        let mut blob = Vec::new();
        blob.extend_from_slice(b"SolidMesh");
        blob.extend_from_slice(&0u32.to_le_bytes()); // version 0
        blob.extend_from_slice(&3u64.to_le_bytes()); // 3 positions
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for c in p {
                blob.extend_from_slice(&c.to_le_bytes());
            }
        }
        blob.extend_from_slice(&0u64.to_le_bytes()); // normals
        blob.extend_from_slice(&0u64.to_le_bytes()); // uvs
        blob.extend_from_slice(&0u64.to_le_bytes()); // colors
        blob.extend_from_slice(&3u64.to_le_bytes()); // 3 corner indices: 0, +1, +1
        blob.extend_from_slice(&[0u8, 1u8, 1u8]);
        blob.extend_from_slice(&0u64.to_le_bytes()); // normal_ix
        blob.extend_from_slice(&0u64.to_le_bytes()); // uv_ix
        blob.extend_from_slice(&0u64.to_le_bytes()); // color_ix

        let u2 = InstanceBuilder::new("UnionOperation")
            .with_property("MeshData", rbx_dom_weak::types::BinaryString::from(key));
        let u2r = u2.referent();
        let entry = InstanceBuilder::new("BinaryStringValue")
            .with_name("CSGK62b5db54ca4f52fce1ca958f91edfb5c")
            .with_property("Value", rbx_dom_weak::types::BinaryString::from(blob));
        let dict = InstanceBuilder::new("CSGDictionaryService").with_child(entry);
        let doc2 = Document::from_play_dom(
            WeakDom::new(InstanceBuilder::new("DataModel").with_child(dict).with_child(u2)),
            "csgk-dict".into(),
        );
        let asset = union_mesh(&doc2, u2r).expect("CSGDictionaryService lookup");
        assert!(asset.id.starts_with("rbxtemp://rustudio/union/"));

        // Unparseable embedded MeshData must fall back to AssetId / SolidModelContent
        // instead of poisoning the part with a failing rbxtemp:// mesh id.
        let u3 = InstanceBuilder::new("UnionOperation")
            .with_property("MeshData", rbx_dom_weak::types::BinaryString::from(b"SolidMesh\x99\x00\x00\x00".to_vec()))
            .with_property("AssetId", rbx_dom_weak::types::ContentId::from("rbxassetid://123456"));
        let u3r = u3.referent();
        let doc3 = Document::from_play_dom(
            WeakDom::new(InstanceBuilder::new("DataModel").with_child(u3)),
            "union-fallback".into(),
        );
        let fallback = union_mesh(&doc3, u3r).expect("AssetId fallback");
        assert_eq!(fallback.id, "rbxassetid://123456");
    }
    #[test]
    fn apply_smoothing_angle_dihedral_creases_and_angle_weighting() {
        // 1. Unit cube (12 tris, 90-degree edges): crisp at 45 deg, smoothed at 95 deg.
        let cube_tris = [
            // +Y face
            (Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 1.0, 1.0), Vec3::new(1.0, 1.0, 1.0)),
            (Vec3::new(0.0, 1.0, 0.0), Vec3::new(1.0, 1.0, 1.0), Vec3::new(1.0, 1.0, 0.0)),
            // +X face
            (Vec3::new(1.0, 0.0, 0.0), Vec3::new(1.0, 1.0, 0.0), Vec3::new(1.0, 1.0, 1.0)),
            (Vec3::new(1.0, 0.0, 0.0), Vec3::new(1.0, 1.0, 1.0), Vec3::new(1.0, 0.0, 1.0)),
        ];
        let mut positions = Vec::new();
        for (a, b, c) in cube_tris {
            positions.extend_from_slice(&[a, b, c]);
        }
        let make_mesh = |pos: &[Vec3]| MeshData {
            positions: pos.to_vec(),
            normals: vec![Vec3::Y; pos.len()],
            uvs: vec![Vec2::ZERO; pos.len()],
            colors: Vec::new(),
            colors_tint: false,
            projection_tags: Vec::new(),
            min: Vec3::ZERO,
            max: Vec3::ONE,
            skin: None,
        };
        let mut crisp = make_mesh(&positions);
        apply_smoothing_angle(&mut crisp, 45.0);
        // +Y face keeps pure +Y normal; +X face keeps pure +X normal.
        assert!((crisp.normals[0] - Vec3::Y).length() < 1e-4, "{:?}", crisp.normals[0]);
        assert!((crisp.normals[6] - Vec3::X).length() < 1e-4, "{:?}", crisp.normals[6]);

        let mut smooth = make_mesh(&positions);
        apply_smoothing_angle(&mut smooth, 95.0);
        // Shared corner (1, 1, 0) blends +Y and +X equally (90 deg corner angle on each face).
        let n_shared = smooth.normals[5];
        let expected = (Vec3::Y + Vec3::X).normalize();
        assert!((n_shared - expected).length() < 1e-4, "got {n_shared:?}, want {expected:?}");

        // 2. Angle-weighting invariance: splitting the +Y face into a fan of 4 thin slivers
        // at corner (1,1,0) must still yield the exact same 45-deg bisector with +X!
        let mut fan_pos = Vec::new();
        let p0 = Vec3::new(1.0, 1.0, 0.0);
        let ring = [
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.3),
            Vec3::new(0.0, 1.0, 0.7),
            Vec3::new(0.0, 1.0, 1.0),
            Vec3::new(1.0, 1.0, 1.0),
        ];
        for w in ring.windows(2) {
            fan_pos.extend_from_slice(&[p0, w[0], w[1]]);
        }
        // Single +X triangle meeting at edge (p0, (1,1,1)) with 90-deg corner angle at p0.
        fan_pos.extend_from_slice(&[p0, Vec3::new(1.0, 1.0, 1.0), Vec3::new(1.0, 0.0, 0.0)]);
        let mut fan_mesh = make_mesh(&fan_pos);
        apply_smoothing_angle(&mut fan_mesh, 95.0);
        assert!(
            (fan_mesh.normals[0] - expected).length() < 1e-3,
            "sliver fan skewed normal: {:?} vs {:?}",
            fan_mesh.normals[0],
            expected
        );

        // 3. Pinch vertex: two faces touching ONLY at a single vertex (no shared edge)
        // must NOT smooth across the pinch even when their face normals are within angle.
        let mut pinch_pos = Vec::new();
        // Face A in XY plane with normal +Z, corner at origin
        pinch_pos.extend_from_slice(&[Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)]);
        // Face B tilted 20 deg from +Z, touching ONLY at origin (negative quadrant)
        let tilt = Vec3::new(-1.0, 0.0, 0.36).normalize();
        pinch_pos.extend_from_slice(&[Vec3::ZERO, tilt, Vec3::new(0.0, -1.0, 0.0)]);
        let mut pinch = make_mesh(&pinch_pos);
        apply_smoothing_angle(&mut pinch, 45.0);
        assert!(
            (pinch.normals[0] - Vec3::Z).length() < 1e-4,
            "pinch vertex bled normal: {:?}",
            pinch.normals[0]
        );
    }
}

// ------------------------------------------------------------------ unions

/// Recomputes per-corner normals on `mesh` using dihedral-edge connected
/// smoothing groups with interior corner-angle weighting (invariant to BSP
/// sliver/T-junction fan density and immune to pinch-vertex normal bleeding).
pub fn apply_smoothing_angle(mesh: &mut MeshData, deg: f32) {
    let deg = deg.clamp(0.0, 180.0);
    if mesh.positions.len() < 3 {
        return;
    }
    let tri_count = mesh.positions.len() / 3;
    if mesh.normals.len() != mesh.positions.len() {
        mesh.normals.resize(mesh.positions.len(), Vec3::Y);
    }
    if deg <= 1e-3 {
        for t in 0..tri_count {
            let a = mesh.positions[t * 3];
            let b = mesh.positions[t * 3 + 1];
            let c = mesh.positions[t * 3 + 2];
            let n = (b - a).cross(c - a).normalize_or_zero();
            if n.length_squared() >= 1e-12 {
                mesh.normals[t * 3] = n;
                mesh.normals[t * 3 + 1] = n;
                mesh.normals[t * 3 + 2] = n;
            }
        }
        return;
    }

    let cos_thresh = deg.to_radians().cos() - 1e-5;
    let key = |p: Vec3| -> (i64, i64, i64) {
        (
            (p.x as f64 * 1e4).round() as i64,
            (p.y as f64 * 1e4).round() as i64,
            (p.z as f64 * 1e4).round() as i64,
        )
    };

    // Assign quantized position IDs for connectivity only (preserving exact float coords).
    let mut pos_map: std::collections::HashMap<(i64, i64, i64), u32> =
        std::collections::HashMap::with_capacity(mesh.positions.len());
    let mut corner_pid = Vec::with_capacity(tri_count * 3);
    let mut pos_tris: Vec<Vec<(usize, u8)>> = Vec::new();
    let mut face_nrm = Vec::with_capacity(tri_count);
    let mut corner_ang = Vec::with_capacity(tri_count);
    let mut edges: std::collections::HashMap<(u32, u32), Vec<usize>> =
        std::collections::HashMap::with_capacity(tri_count * 3);

    for t in 0..tri_count {
        let p = [mesh.positions[t * 3], mesh.positions[t * 3 + 1], mesh.positions[t * 3 + 2]];
        let n = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
        face_nrm.push(n);

        // Interior corner angles via atan2(|u x v|, u . v) in f64.
        let mut ang = [0.0f32; 3];
        for k in 0..3 {
            let u = (p[(k + 1) % 3] - p[k]).as_dvec3();
            let v = (p[(k + 2) % 3] - p[k]).as_dvec3();
            let a = u.cross(v).length().atan2(u.dot(v));
            ang[k] = if a.is_finite() && a > 0.0 { a as f32 } else { 0.0 };
        }
        corner_ang.push(ang);

        let mut pids = [0u32; 3];
        for k in 0..3 {
            let id = *pos_map.entry(key(p[k])).or_insert_with(|| {
                let next = pos_tris.len() as u32;
                pos_tris.push(Vec::new());
                next
            });
            pids[k] = id;
            corner_pid.push(id);
            pos_tris[id as usize].push((t, k as u8));
        }
        if n.length_squared() >= 1e-12 {
            for k in 0..3 {
                let u = pids[k];
                let v = pids[(k + 1) % 3];
                if u != v {
                    let e = if u < v { (u, v) } else { (v, u) };
                    edges.entry(e).or_default().push(t);
                }
            }
        }
    }

    // For each unique position, partition incident triangles into dihedral-smooth
    // connected components traversing only shared incident edges within `deg`.
    let mut visited: Vec<bool> = Vec::new();
    let mut queue: Vec<usize> = Vec::new();
    let mut comp: Vec<usize> = Vec::new();

    for (pid_u, incident) in pos_tris.iter().enumerate() {
        let pid = pid_u as u32;
        if incident.is_empty() {
            continue;
        }
        if incident.len() == 1 {
            let (t, k) = incident[0];
            let nt = face_nrm[t];
            if nt.length_squared() >= 1e-12 {
                mesh.normals[t * 3 + k as usize] = nt;
            }
            continue;
        }
        visited.clear();
        visited.resize(incident.len(), false);

        for start in 0..incident.len() {
            if visited[start] {
                continue;
            }
            visited[start] = true;
            let (t0, _) = incident[start];
            let n0 = face_nrm[t0];
            if n0.length_squared() < 1e-12 {
                continue;
            }
            queue.clear();
            comp.clear();
            queue.push(start);
            comp.push(start);

            let mut qi = 0;
            while qi < queue.len() {
                let cur_idx = queue[qi];
                qi += 1;
                let (ct, ck) = incident[cur_idx];
                let nc = face_nrm[ct];
                let base = ct * 3;
                let other_a = corner_pid[base + ((ck as usize + 1) % 3)];
                let other_b = corner_pid[base + ((ck as usize + 2) % 3)];

                for other in [other_a, other_b] {
                    if other == pid {
                        continue;
                    }
                    let e = if pid < other { (pid, other) } else { (other, pid) };
                    let Some(adj) = edges.get(&e) else { continue };
                    for &nt_idx in adj {
                        if nt_idx == ct {
                            continue;
                        }
                        let nn = face_nrm[nt_idx];
                        if nn.length_squared() < 1e-12 || nc.dot(nn) < cos_thresh {
                            continue;
                        }
                        for (j, &(it, _)) in incident.iter().enumerate() {
                            if it == nt_idx && !visited[j] {
                                visited[j] = true;
                                queue.push(j);
                                comp.push(j);
                            }
                        }
                    }
                }
            }

            let mut weighted = Vec3::ZERO;
            let mut fallback = Vec3::ZERO;
            for &idx in &comp {
                let (t, k) = incident[idx];
                let nt = face_nrm[t];
                let w = corner_ang[t][k as usize];
                weighted += nt * w;
                fallback += nt;
            }
            let avg = if weighted.length_squared() >= 1e-12 {
                weighted.normalize()
            } else {
                fallback.normalize_or(n0)
            };
            for &idx in &comp {
                let (t, k) = incident[idx];
                mesh.normals[t * 3 + k as usize] = avg;
            }
        }
    }
}

fn csg_dictionary_blob_in(doc: &Document, service: &str, key: &[u8]) -> Option<Vec<u8>> {
    let name = std::str::from_utf8(key).ok()?;
    let dict = doc.find_child(doc.dom.root_ref(), service)?;
    let entry = doc
        .dom
        .get_by_ref(dict)?
        .children()
        .iter()
        .copied()
        .find(|&c| doc.dom.get_by_ref(c).is_some_and(|i| i.name == name))?;
    match doc.prop(entry, "Value") {
        Some(Variant::BinaryString(b)) if !AsRef::<[u8]>::as_ref(&b).is_empty() => {
            Some(AsRef::<[u8]>::as_ref(&b).to_vec())
        }
        _ => None,
    }
}

fn csg_dictionary_blob(doc: &Document, key: &[u8]) -> Option<Vec<u8>> {
    csg_dictionary_blob_in(doc, "CSGDictionaryService", key)
        .or_else(|| csg_dictionary_blob_in(doc, "NonReplicatedCSGDictionaryService", key))
}

/// Resolves a `PartOperation`'s stored source-part RBXM (`ChildData2`, else
/// legacy `ChildData`, including `CSGK` dictionary keys in
/// `NonReplicatedCSGDictionaryService` / `CSGDictionaryService`).
pub fn csg_child_data(doc: &Document, r: Ref) -> Option<Vec<u8>> {
    let raw_bytes = |prop: &str| -> Option<Vec<u8>> {
        match doc.prop(r, prop) {
            Some(Variant::SharedString(s)) if !s.data().is_empty() => Some(s.data().to_vec()),
            Some(Variant::BinaryString(b)) if !AsRef::<[u8]>::as_ref(&b).is_empty() => {
                Some(AsRef::<[u8]>::as_ref(&b).to_vec())
            }
            _ => None,
        }
    };
    let bytes = raw_bytes("ChildData2").or_else(|| raw_bytes("ChildData"))?;
    if bytes.starts_with(b"CSGK") && bytes.len() <= 64 {
        csg_dictionary_blob_in(doc, "NonReplicatedCSGDictionaryService", &bytes)
            .or_else(|| csg_dictionary_blob_in(doc, "CSGDictionaryService", &bytes))
    } else {
        Some(bytes)
    }
}

/// A short content hash for a mesh blob without its own (MeshData).
fn blake3_hex(data: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    format!("{:016x}{:08x}", h.finish(), data.len())
}

fn union_suffix(doc: &Document, r: Ref) -> String {
    let mut s = String::new();
    if matches!(doc.prop(r, "UsePartColor"), Some(Variant::Bool(true))) {
        s.push_str("#partcolor");
    }
    let smooth = match doc.prop(r, "SmoothingAngle") {
        Some(Variant::Float32(v)) if v.is_finite() => v.clamp(0.0, 180.0),
        Some(Variant::Float64(v)) if v.is_finite() => (v as f32).clamp(0.0, 180.0),
        _ => 0.0,
    };
    if smooth > 0.05 {
        let tenths = (smooth * 10.0).round() as u32;
        s.push_str(&format!("#smooth={tenths}"));
    }
    s
}

/// A union's solved geometry (its SolidMeshHolder: the implementation "Unions"),
/// registered as generated content under an id from the blob's hash. With
/// UsePartColor the id includes `#partcolor` and the loader drops the child
/// colours, so the union's own Color shows. With SmoothingAngle > 0 the id
/// includes `#smooth=<tenths>` so normals smooth live.
pub fn union_mesh(doc: &Document, r: Ref) -> Option<MeshAsset> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static VALID_BLOB: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);

    let suffix = union_suffix(doc, r);

    // Check one embedded blob candidate lazily: fast-path if already registered,
    // cache parse validity by hash so `crate::mesh::parse` runs at most once per
    // unique blob, and only copy bytes when registering for the first time.
    let try_candidate = |raw: &[u8], pre_hash: Option<String>| -> Option<MeshAsset> {
        if raw.is_empty() {
            return None;
        }
        let (bytes, hash): (std::borrow::Cow<'_, [u8]>, String) =
            if raw.starts_with(b"CSGK") && raw.len() <= 64 {
                // Legacy CSG dictionary key (`CSGK<md5>`), not raw mesh bytes:
                // resolve via CSGDictionaryService / NonReplicatedCSGDictionaryService.
                let data = csg_dictionary_blob(doc, raw)?;
                let h = blake3_hex(&data);
                (std::borrow::Cow::Owned(data), h)
            } else {
                let h = pre_hash.unwrap_or_else(|| blake3_hex(raw));
                (std::borrow::Cow::Borrowed(raw), h)
            };

        let base = format!("rbxtemp://rustudio/union/{hash}");
        if let Some(existing) = crate::assets::generated(&base) {
            let id = if suffix.is_empty() {
                base
            } else {
                let id = format!("{base}{suffix}");
                if crate::assets::generated(&id).is_none() {
                    crate::assets::register_generated(&id, (*existing).clone());
                }
                id
            };
            return Some(MeshAsset {
                id,
                fit_to_part: true,
                scale: Vec3::ONE,
                offset: Vec3::ZERO,
                vertex_colors: true,
                origin: false,
            });
        }

        let cached_valid = VALID_BLOB
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|m| m.get(&hash).copied()));
        let valid = match cached_valid {
            Some(v) => v,
            None => {
                let v = crate::mesh::parse(&bytes).is_ok_and(|m| !m.positions.is_empty());
                if let Ok(mut g) = VALID_BLOB.lock() {
                    g.get_or_insert_with(HashMap::new).insert(hash.clone(), v);
                }
                v
            }
        };
        if !valid {
            return None;
        }

        if std::env::var_os("RUSTUDIO_UNION_DENSITY_TRACE").is_some() {
            static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
                std::sync::OnceLock::new();
            if SEEN.get_or_init(Default::default).lock().unwrap().insert(hash.clone()) {
                if let Ok(m) = crate::mesh::parse(&bytes) {
                    eprintln!(
                        "UNION_DENSITY {hash} size={:?} initial={:?} mesh_size={:?} bounds={:?}..{:?} tags={:?} (UV: signed projection of normalized_position * Size; material multiplier=pack.tiling / studs_per_tile)",
                        doc.prop(r, "Size"),
                        doc.prop(r, "InitialSize"),
                        doc.prop(r, "MeshSize"),
                        m.min,
                        m.max,
                        {
                            let mut counts = [0usize; 16];
                            for &t in &m.projection_tags {
                                counts[t as usize] += 1;
                            }
                            counts
                        }
                    );
                }
            }
        }

        let data = bytes.into_owned();
        if suffix.is_empty() {
            crate::assets::register_generated(&base, data);
            return Some(MeshAsset {
                id: base,
                fit_to_part: true,
                scale: Vec3::ONE,
                offset: Vec3::ZERO,
                vertex_colors: true,
                origin: false,
            });
        }
        crate::assets::register_generated(&base, data.clone());
        let id = format!("{base}{suffix}");
        if crate::assets::generated(&id).is_none() {
            crate::assets::register_generated(&id, data);
        }
        Some(MeshAsset {
            id,
            fit_to_part: true,
            scale: Vec3::ONE,
            offset: Vec3::ZERO,
            vertex_colors: true,
            origin: false,
        })
    };

    // Try embedded blobs in priority order (SolidMeshHolder -> MeshData2 -> MeshData),
    // verifying each parses to non-empty geometry so an unreadable/placeholder blob
    // cleanly falls through to older embedded blobs or the cloud AssetId / SolidModelContent.
    if let Some(Variant::NetAssetRef(h)) = doc.prop(r, "SolidMeshHolder") {
        let hash = h.hash().as_bytes().iter().take(16).map(|b| format!("{b:02x}")).collect();
        if let Some(asset) = try_candidate(h.data(), Some(hash)) {
            return Some(asset);
        }
    }
    match doc.prop(r, "MeshData2") {
        Some(Variant::SharedString(s)) => {
            let hash = s.hash().as_bytes().iter().take(16).map(|b| format!("{b:02x}")).collect();
            if let Some(asset) = try_candidate(s.data(), Some(hash)) {
                return Some(asset);
            }
        }
        Some(Variant::BinaryString(b)) => {
            if let Some(asset) = try_candidate(AsRef::<[u8]>::as_ref(&b), None) {
                return Some(asset);
            }
        }
        _ => {}
    }
    match doc.prop(r, "MeshData") {
        Some(Variant::BinaryString(b)) => {
            if let Some(asset) = try_candidate(AsRef::<[u8]>::as_ref(&b), None) {
                return Some(asset);
            }
        }
        Some(Variant::SharedString(s)) => {
            let hash = s.hash().as_bytes().iter().take(16).map(|b| format!("{b:02x}")).collect();
            if let Some(asset) = try_candidate(s.data(), Some(hash)) {
                return Some(asset);
            }
        }
        _ => {}
    }

    let mut id = content_string(doc.prop(r, "AssetId"))
        .or_else(|| content_string(doc.prop(r, "SolidModelContent")))
        .or_else(|| content_string(doc.prop(r, "Content")))?;
    id.push_str(&suffix);
    Some(MeshAsset {
        id,
        fit_to_part: true,
        scale: Vec3::ONE,
        offset: Vec3::ZERO,
        vertex_colors: true,
        origin: false,
    })
}

/// A MeshPart's mesh (stretched to the part's Size) or a SpecialMesh file mesh
/// (drawn at its own size times Scale, shifted by Offset).
#[derive(Debug, Clone)]
pub struct MeshAsset {
    pub id: String,
    pub fit_to_part: bool,
    pub scale: Vec3,
    pub offset: Vec3,
    /// The mesh's own vertex colours are drawn. False for a SpecialMesh
    /// FileMesh: Studio 0.747 never draws a SpecialMesh's mesh colours
    /// (textured or not, any VertexColor, world and ViewportFrames; a
    /// MeshPart of the same mesh shows them: checks/viewport-frame-render/
    /// studio/specialmesh). Applied by the mesh cache (MeshCache::get_colored)
    /// only to meshes in a Roblox format; see the exception there.
    pub vertex_colors: bool,
    /// Placed by the mesh's own origin, not its bounds' centre (a
    /// CharacterMesh: Studio 0.747 hangs the Boy torso's crotch below the
    /// Torso box, its top flush with the box top).
    pub origin: bool,
}
