//! Editor-only OBJ and glTF export. Never changes the document; optional permitted asset prefetch.
use std::{collections::{HashMap, HashSet}, fmt::Write as _, io::Write as _};
#[cfg(not(target_arch = "wasm32"))]
use std::{fs::{self, OpenOptions}, path::{Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}};
use glam::{Vec2, Vec3};
#[cfg(not(target_arch = "wasm32"))]
use crate::export_progress as progress;
#[cfg(target_arch = "wasm32")]
mod progress {
    pub(super) fn check() -> Result<(), String> { Ok(()) }
    pub(super) fn phase(_label: &str, _detail: &str) {}
    pub(super) fn item(_label: &str, _detail: &str, _done: usize, _total: usize) {}
    pub(super) fn active() -> bool { false }
}
use rbx_dom_weak::types::{Ref, Variant};
use rustudio_core::{assets, doc::{self, Document}, mesh};
use rustudio_render::{render::{self, MeshKind}, scene, skin};

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const DEFAULT_METERS_PER_STUD: f32 = 0.28;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) trait MeshExporter {
    fn export(&self, doc: &Document, roots: &[Ref], path: &Path) -> Result<ExportReport, String>;
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ExportReport { pub count: usize, pub skipped: usize, pub path: PathBuf }

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ObjExporter { pub meters_per_stud: f32 }

// OBJ and glTF use the original Roblox Y-up, -Z-forward convention.
// Blender applies its own Y-up to Z-up conversion at import time.
fn safe_name(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn sanitized_base_name(base_name: &str) -> String {
    let stem = safe_name(base_name.trim());
    if stem.is_empty() { "model".to_string() } else { stem }
}
#[derive(Clone, Copy)]
struct Corner { p: Vec3, n: Vec3, uv: Vec2 }

fn primitive(kind: MeshKind) -> Vec<Corner> {
    let mut out = Vec::new();
    for t in render::outline_triangles(kind) {
        let face = (t[1]-t[0]).cross(t[2]-t[0]).normalize_or_zero();
        let side = scene::decal_face_of(face).unwrap_or(1);
        for &p in t {
            let n = match kind {
                MeshKind::Ball => p.normalize_or_zero(),
                MeshKind::Cylinder if face.x.abs() < 0.5 => Vec3::new(0.0,p.y,p.z).normalize_or_zero(),
                _ => face,
            };
            out.push(Corner { p, n, uv: scene::decal_face_uv(side,p) });
        }
    }
    out
}
fn color(doc: &Document, r: Ref) -> [f32;3] {
    match doc.prop(r,"Color").or_else(|| doc.prop(r,"BrickColor")) {
        Some(Variant::Color3(c)) => [c.r,c.g,c.b],
        Some(Variant::Color3uint8(c)) => [c.r,c.g,c.b].map(|v| v as f32/255.0),
        Some(Variant::BrickColor(c)) => { let c=c.to_color3uint8(); [c.r,c.g,c.b].map(|v|v as f32/255.0) },
        _ => [0.64;3],
    }
}
// Cache first; optionally ask the existing asset manager to fetch an authorized
// Roblox asset in the background. No network wait in the export UI. Retry the
// export after Pending settles. Never fetch a different asset version.
#[cfg(not(target_arch = "wasm32"))]
fn export_asset_bytes(doc:&Document,id:&str)->Result<Arc<Vec<u8>>,String>{
    progress::check()?;
    progress::phase("Assets", id);
    if !assets::place_content_ok(id){return Err(format!("asset access denied: {id}"));}
    if let Some(bytes)=assets::cached_bytes(id,doc.path.as_deref().and_then(Path::parent)){return Ok(Arc::new(bytes));}
    let allow_fetch = progress::active() || std::env::var_os("RUSTUDIO_EXPORT_FETCH").as_deref()==Some(std::ffi::OsStr::new("1"));
    if assets::offline() || !allow_fetch {
        return Err(format!("asset not cached: {id} (enable RUSTUDIO_EXPORT_FETCH=1 to queue downloads)"));
    }
    let a=assets::asset_ref(id).ok_or_else(||format!("missing local asset: {id}"))?;
    if a.version.is_some(){return Err(format!("requested asset version is not cached: {id}"));}
    if progress::active() {
        return assets::public_cached(a.id).map_err(|e| format!("asset unavailable: {id}: {e}"));
    }
    match assets::public_prefetch(a.id){
        assets::Fetch::Ready(bytes)=>Ok(bytes),
        assets::Fetch::Pending=>Err(format!("asset downloading: {id}; export again after loading")),
        assets::Fetch::Unavailable(e)=>Err(format!("asset unavailable: {id}: {e}")),
    }
}
#[cfg(target_arch = "wasm32")]
fn export_asset_bytes(_doc:&Document,id:&str)->Result<Arc<Vec<u8>>,String>{
    progress::check()?;
    progress::phase("Assets", id);
    if !assets::place_content_ok(id){return Err(format!("asset access denied: {id}"));}
    if let Some(bytes)=assets::generated(id){return Ok(bytes);}
    if let Some(bytes)=rustudio_core::studio_vfs::read_uri(id){return Ok(bytes);}
    if let Some(a)=assets::asset_ref(id){
        if a.version.is_some(){return Err(format!("requested asset version is not cached: {id}"));}
        if let Some(bytes)=rustudio_core::studio_vfs::read_rbx_asset(a.id){return Ok(bytes);}
        return Err(format!("asset not cached in browser: {id}"));
    }
    Err(format!("asset not cached: {id}"))
}

use rustudio_core::texture::Rgba;
use std::sync::Arc;

#[derive(Clone)]
struct ExportImage { key: String, rgba: Arc<Rgba> }
#[derive(Default)]
struct ExportImageCache {
    images: HashMap<String, Result<Arc<Rgba>, String>>,
    packs: HashMap<u64, Result<rustudio_core::texture_pack::Pack, String>>,
}
impl ExportImageCache {
    fn native_pack(&mut self, doc: &Document, id: u64) -> Result<rustudio_core::texture_pack::Pack, String> {
        self.packs.entry(id).or_insert_with(|| {
            let uri = format!("rbxassetid://{id}");
            let bytes = export_asset_bytes(doc, &uri)
                .map_err(|e| format!("material pack {id}: {e}"))?;
            rustudio_core::texture_pack::parse_pack(&String::from_utf8_lossy(&bytes))
                .map_err(|e| format!("material pack {id}: {e}"))
        }).clone()
    }
    fn load(&mut self, doc: &Document, id: &str) -> Result<ExportImage, String> {
        let key = format!("source:{id}");
        let rgba = self.images.entry(key.clone()).or_insert_with(|| {
            let bytes = assets::TextureResolver::default().resolve(id, |uri| {
                match export_asset_bytes(doc, uri) {
                    Ok(bytes) => assets::Fetch::Ready(bytes),
                    Err(e) => assets::Fetch::Unavailable(e),
                }
            }).map_err(|e| e.to_string())?
                .ok_or_else(|| format!("texture still loading: {id}; export again after loading"))?;
            let rgba = rustudio_core::texture::decode(&bytes)?;
            if rgba.width == 0 || rgba.height == 0 || rgba.width > 8192 || rgba.height > 8192
                || (rgba.width as usize).checked_mul(rgba.height as usize).and_then(|n| n.checked_mul(4)) != Some(rgba.pixels.len()) {
                return Err("invalid or oversized export texture".into());
            }
            Ok(Arc::new(rgba))
        }).clone()?;
        Ok(ExportImage { key, rgba })
    }
    fn derived(&mut self, key: String, make: impl FnOnce() -> Rgba) -> ExportImage {
        let rgba = self.images.entry(key.clone()).or_insert_with(|| Ok(Arc::new(make())))
            .as_ref().expect("derived image cache entry").clone();
        ExportImage { key, rgba }
    }
}
fn srgb_linear(v: f32) -> f32 { if v <= 0.04045 { v / 12.92 } else { ((v+0.055)/1.055).powf(2.4) } }
fn linear_srgb(v: f32) -> f32 { let v=v.clamp(0.0,1.0); if v<=0.0031308 {v*12.92} else {1.055*v.powf(1.0/2.4)-0.055} }
fn pixel_byte(v:f32)->u8 { (v.clamp(0.0,1.0)*255.0).round() as u8 }
fn image_png(image: &Rgba) -> Result<Vec<u8>, String> {
    progress::check()?;
    progress::phase("Textures", "Encoding PNG");
    use image::ImageEncoder;
    let mut bytes=Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(&image.pixels,image.width,image.height,image::ExtendedColorType::Rgba8)
        .map_err(|e|format!("PNG encode: {e}"))?;
    progress::check()?;
    Ok(bytes)
}
#[derive(Clone)]
struct ExportMaterial {
    color: [f32;3], alpha: f32, roughness: f32, metallic: f32,
    base: Option<ExportImage>, normal: Option<ExportImage>, rough: Option<ExportImage>, metal: Option<ExportImage>,
    packed: Option<ExportImage>, opacity: Option<ExportImage>, emissive: Option<ExportImage>, emission: [f32;3],
    texture_alpha: bool, name: String, variant_tiles: Option<f32>,
    native_tile: Option<f32>,
}
impl Default for ExportMaterial {
    fn default()->Self { Self {color:[1.0;3],alpha:1.0,roughness:1.0,metallic:0.0,base:None,normal:None,rough:None,metal:None,packed:None,opacity:None,emissive:None,emission:[0.0;3],texture_alpha:false,name:String::new(),variant_tiles:None,native_tile:None} }
}
fn scalar_image(cache: &mut ExportImageCache, image: &ExportImage, channel: usize) -> ExportImage {
    cache.derived(format!("scalar:{channel}:{}",image.key), || {
        let mut rgba=(*image.rgba).clone();
        for p in rgba.pixels.chunks_exact_mut(4) { let v=p[channel]; p.copy_from_slice(&[v,v,v,255]); }
        rgba
    })
}
fn packed_pbr(cache: &mut ExportImageCache, rough: Option<&ExportImage>, metal: Option<&ExportImage>) -> Option<ExportImage> {
    if rough.is_none() && metal.is_none() {return None;}
    let width=rough.map_or(1,|i|i.rgba.width).max(metal.map_or(1,|i|i.rgba.width));
    let height=rough.map_or(1,|i|i.rgba.height).max(metal.map_or(1,|i|i.rgba.height));
    let key=format!("pbr:{:?}:{:?}",rough.map(|i|&i.key),metal.map(|i|&i.key));
    Some(cache.derived(key, || {
        let sample=|img:Option<&ExportImage>, x:u32,y:u32, fallback:u8| -> u8 {
            let Some(img)=img else{return fallback;}; let a=&img.rgba;
            let sx=(x as u64*a.width as u64/width as u64) as usize;
            let sy=(y as u64*a.height as u64/height as u64) as usize;
            a.pixels[(sy*a.width as usize+sx)*4]
        };
        let mut pixels=Vec::with_capacity(width as usize*height as usize*4);
        for y in 0..height {for x in 0..width {pixels.extend_from_slice(&[255,sample(rough,x,y,255),sample(metal,x,y,255),255]);}}
        Rgba{width,height,pixels}
    }))
}
// Resolve the same explicit/MaterialService override as scene.rs, read-only.
fn export_variant_maps(doc:&Document, part:Ref, material:u32)->Option<[Option<String>;4]> {
    let service=doc.find_child(doc.dom.root_ref(),"MaterialService")?;
    let mat_name=doc::enum_item_name("Material",material)?;
    let name=match doc.prop(part,"MaterialVariant") {
        Some(Variant::String(s)) if !s.is_empty()=>s,
        _=>match doc.prop(service,&format!("{mat_name}Name")) {Some(Variant::String(s)) if !s.is_empty()=>s,_=>return None},
    };
    let variant=doc.dom.descendants_of(service).find(|i|i.class=="MaterialVariant" && i.name==name
        && doc::enum_u32(doc.prop(i.referent(),"BaseMaterial")).unwrap_or(256)==material)?.referent();
    Some(["ColorMap","NormalMap","RoughnessMap","MetalnessMap"].map(|key|
        doc::content_string(doc.prop(variant,key)).or_else(||doc::content_string(doc.prop(variant,&format!("{key}Content"))))))
}
fn variant_uvs(corners:&mut [Corner],size:Vec3,tile:f32){
    for tri in corners.chunks_exact_mut(3){
        let n=(tri[1].p-tri[0].p).cross(tri[2].p-tri[0].p);
        let face=scene::decal_face_of(n).unwrap_or(1);
        let repeat=match face {0|3=>Vec2::new(size.z,size.y),1|4=>Vec2::new(size.x,size.z),_=>Vec2::new(size.x,size.y)}/tile;
        for v in tri {v.uv=scene::decal_face_uv(face,v.p)*repeat;}
    }
}
// Match the native material shader's raw colour multiplication and square,
// then encode as sRGB for the standard diffuse texture. Alpha is a tint mask,
// NOT object opacity. Keep transparency in the material factor.
fn native_tinted_image(cache: &mut ExportImageCache, source: &ExportImage,
    color: [f32; 3], tint_mask: bool) -> ExportImage {
    cache.derived(format!("native-tint:{color:?}:{tint_mask}:{}", source.key), || {
        let mut rgba = (*source.rgba).clone();
        for px in rgba.pixels.chunks_exact_mut(4) {
            let mask = if tint_mask { px[3] as f32 / 255.0 } else { 1.0 };
            for k in 0..3 {
                let raw = (px[k] as f32 / 255.0) * (1.0 - mask + mask * color[k]);
                px[k] = pixel_byte(linear_srgb(raw * raw));
            }
            px[3] = 255;
        }
        rgba
    })
}

// The renderer reads only the red/green channels and reconstructs Z. Export
// a conventional RGB normal texture rather than the packed Roblox channels.
fn native_normal_image(cache: &mut ExportImageCache, source: &ExportImage) -> ExportImage {
    cache.derived(format!("native-normal:{}", source.key), || {
        let mut rgba = (*source.rgba).clone();
        for px in rgba.pixels.chunks_exact_mut(4) {
            let x = px[0] as f32 / 255.0 * 2.0 - 1.0;
            let y = px[1] as f32 / 255.0 * 2.0 - 1.0;
            let z = (1.0 - x*x - y*y).max(0.0).sqrt();
            let n = Vec3::new(x, y, z).normalize_or_zero();
            px.copy_from_slice(&[pixel_byte(n.x*0.5+0.5), pixel_byte(n.y*0.5+0.5), pixel_byte(n.z*0.5+0.5), 255]);
        }
        rgba
    })
}

// Native material UVs are based on object-local stud coordinates, not on the
// normalized 0..1 Decal projection. Match shader.wgsl face_studs for flat faces.
fn native_material_uvs(corners: &mut [Corner], size: Vec3, tile: f32, offset: Vec2, tiling: f32) {
    let half = size * 0.5;
    for tri in corners.chunks_exact_mut(3) {
        let n = (tri[1].p - tri[0].p).cross(tri[2].p - tri[0].p).abs();
        for v in tri {
            let c = v.p * size + half;
            let uv = if n.x >= n.y && n.x >= n.z { Vec2::new(c.z, size.y-c.y) }
                else if n.y >= n.z { Vec2::new(c.x, c.z) }
                else { Vec2::new(c.x, size.y-c.y) };
            v.uv = (uv / tile + offset) * tiling;
        }
    }
}

// Only use built-in packs on untextured primitives. Authored mesh UVs,
// SurfaceAppearance and variants keep their existing path. The native shader's
// Wang/detiling/detail-normal effects are not portable as standard PBR maps.
fn export_native_material(doc: &Document, r: Ref, sp: &scene::ScenePart,
    color: [f32; 3], m: &mut ExportMaterial, cache: &mut ExportImageCache,
    gltf: bool, notes: &mut Vec<String>) -> bool {
    use rustudio_render::matpack;
    if sp.variant || sp.texture_id.is_some() || sp.emissive.is_some()
        || scene::surface_maps(doc, r).is_some() || sp.draw.placeholder || sp.draw.material >= 0.5 {
        return false;
    }
    let use2022 = doc::use_2022_materials(doc);
    let Some(entry) = matpack::entry(sp.draw.material_id, use2022) else { return false; };
    if entry.pack == 0 { return false; }
    if sp.mesh_asset.is_some() {
        notes.push(format!("{r:?}: native {} material on custom mesh needs mesh-specific UV projection", m.name));
        return false;
    }
    let pack = match cache.native_pack(doc, entry.pack) {
        Ok(p) => p,
        Err(e) => { notes.push(format!("{r:?}: {}: {e}", m.name)); return true; }
    };
    let constants = matpack::consts(entry.material, use2022);
    let tile = constants[5];
    if !tile.is_finite() || tile <= 0.0 { notes.push(format!("{r:?}: invalid native material tile size")); return true; }
    let full = matpack::full_consts(entry.pack);
    let tint_mask = full.is_some_and(|c| c[16] > 0.5 && c[0] != 10.0 && c[0] != 11.0);
    let mut load = |id: Option<u64>| -> Option<ExportImage> {
        let id = id?;
        match cache.load(doc, &format!("rbxassetid://{id}")) {
            Ok(img) => Some(img),
            Err(e) => { notes.push(format!("{r:?}: native material map {id}: {e}")); None }
        }
    };
    let base = load(pack.color);
    let normal = load(pack.normal);
    m.rough = load(pack.roughness);
    m.metal = load(pack.metalness);
    drop(load);
    if let Some(base) = base {
        m.base = Some(native_tinted_image(cache, &base, color, tint_mask));
        m.color = [1.0; 3];
    } else if pack.color.is_none() {
        let rgb = matpack::rgb(entry.color);
        m.color = [0,1,2].map(|k| linear_srgb((rgb[k] as f32 / 255.0 * color[k]).powi(2)));
    }
    m.normal = normal.as_ref().map(|i| native_normal_image(cache, i));
    // Scalar defaults match the render pack's missing channels (rough=1, metal=0).
    m.roughness = 1.0;
    m.metallic = if m.metal.is_some() { 1.0 } else { 0.0 };
    if m.base.is_some() || m.normal.is_some() || m.rough.is_some() || m.metal.is_some() {
        m.native_tile = Some(tile);
    }
    if gltf { m.packed = packed_pbr(cache, m.rough.as_ref(), m.metal.as_ref()); }
    else {
        m.rough = m.rough.as_ref().map(|i| scalar_image(cache, i, 0));
        m.metal = m.metal.as_ref().map(|i| scalar_image(cache, i, 0));
    }
    if full.is_some_and(|c| c[0] == 6.0 || c[0] == 21.0) || constants[4] > 0.5 || constants[2] != 0.0 {
        notes.push(format!("{}: native shader variation/detail normals approximated by repeating PBR maps", m.name));
    }
    true
}

fn export_material(doc:&Document, r:Ref, sp:&scene::ScenePart, color:[f32;3], alpha:f32,
    cache:&mut ExportImageCache, gltf:bool, notes:&mut Vec<String>) -> ExportMaterial {
    use render::TexMode;
    let name=doc::enum_item_name("Material",sp.draw.material_id).unwrap_or_else(||"Material".into());
    let (metallic,roughness)=match name.as_str() {
        "Metal"=>(1.0,0.35), "DiamondPlate"=>(1.0,0.45), "CorrodedMetal"=>(0.7,0.85),
        "Foil"=>(1.0,0.25), "Glass"|"Ice"=>(0.0,0.12), "SmoothPlastic"=>(0.0,0.4),
        "Plastic"=>(0.0,0.55), _=>(0.0,0.9),
    };
    let mut m=ExportMaterial {color,alpha,metallic,roughness,name,..Default::default()};
    if export_native_material(doc, r, sp, color, &mut m, cache, gltf, notes) { return m; }
    let variant=if sp.variant && sp.mesh_asset.is_none(){export_variant_maps(doc,r,sp.draw.material_id)}else{None};
    let tile=if variant.is_some(){sp.decals.iter().find(|d|d.base_surface).and_then(|d|d.tiling).map(|t|t[0]).filter(|v|v.is_finite()&&*v>0.0)}else{None};
    if sp.variant && tile.is_none(){notes.push(format!("{r:?}: MaterialVariant projection unavailable for this mesh"));}
    let sa_pack = (tile.is_none() && sp.draw.surface_tint.is_some())
        .then(|| scene::surface_appearance_pack(doc, r))
        .flatten()
        .and_then(|pack_id| match cache.native_pack(doc, pack_id) {
            Ok(p) => Some(p),
            Err(e) => {
                if sp.texture_id.is_none() {
                    notes.push(format!("{r:?}: {e}"));
                }
                None
            }
        });
    let pack_uri = |id: Option<u64>| id.map(|n| format!("rbxassetid://{n}"));
    let mut load=|id:&str| match cache.load(doc,id) {Ok(i)=>Some(i),Err(e)=>{notes.push(format!("{r:?}: {e}"));None}};
    let variant_base=tile.and_then(|_|variant.as_ref().and_then(|v|v[0].as_deref()));
    let pack_color = sa_pack.as_ref().and_then(|p| pack_uri(p.color));
    let source=sp.texture_id.as_deref().or(pack_color.as_deref()).or(variant_base).and_then(&mut load);
    let mut maps=if tile.is_some(){variant.as_ref().map(|v|[v[1].clone(),v[2].clone(),v[3].clone()]).unwrap_or_default()}else{scene::surface_maps(doc,r).unwrap_or_default()};
    if let Some(p) = &sa_pack {
        if maps[0].is_none() { maps[0] = pack_uri(p.normal); }
        if maps[1].is_none() { maps[1] = pack_uri(p.roughness); }
        if maps[2].is_none() { maps[2] = pack_uri(p.metalness); }
    }
    m.normal=maps[0].as_deref().and_then(&mut load);
    m.rough=maps[1].as_deref().and_then(&mut load);
    m.metal=maps[2].as_deref().and_then(&mut load);
    if let Some((id,tint))=&sp.emissive {m.emissive=load(id);if m.emissive.is_some(){m.emission=tint.map(|v|if v.is_finite(){v.max(0.0)}else{0.0});}}
    else if let Some(em_uri) = sa_pack.as_ref().and_then(|p| pack_uri(p.emissive)) {
        m.emissive = load(&em_uri);
        if m.emissive.is_some() { m.emission = [1.0; 3]; }
    }
    drop(load);
    if m.name=="Neon" && m.emissive.is_none() {m.emission=color.map(srgb_linear);}
    if tile.is_some() && (source.is_some() || m.normal.is_some() || m.rough.is_some() || m.metal.is_some()) {m.variant_tiles=tile;}
    if let Some(src)=source {
        let tint=sp.draw.surface_tint.unwrap_or([1.0;3]).map(|v|if v.is_finite(){v.clamp(0.0,1.0)}else{1.0});
        let vertex=sp.draw.color.map(|v|if v.is_finite(){v.max(0.0).sqrt().clamp(0.0,1.0)}else{1.0});
        let mode=if variant_base.is_some(){TexMode::Opaque}else{sp.tex_kind};
        let key=if variant_base.is_some(){format!("variant:{color:?}:{}",src.key)}else{match mode {
            TexMode::Over=>format!("base:{mode:?}:{color:?}:{tint:?}:{}",src.key),
            TexMode::TintMask|TexMode::Cutout=>format!("base:{mode:?}:{tint:?}:{}",src.key),
            TexMode::OpaqueTinted=>format!("base:{mode:?}:{vertex:?}:{}",src.key),
            _=>format!("base:{mode:?}:{}",src.key),
        }};
        let img=if variant_base.is_none() && mode==TexMode::Opaque && src.rgba.pixels.chunks_exact(4).all(|p|p[3]==255){src.clone()}else{cache.derived(key,||{
            let mut out=(*src.rgba).clone();
            for px in out.pixels.chunks_exact_mut(4) {
                let a=px[3] as f32/255.0;
                for k in 0..3 {
                    let tex=srgb_linear(px[k] as f32/255.0);
                    let value=if variant_base.is_some(){tex*srgb_linear(color[k])}else{match mode {
                        TexMode::Over => srgb_linear(color[k])*(1.0-a)+tex*srgb_linear(tint[k])*a,
                        TexMode::TintMask => tex*((1.0-a)+srgb_linear(tint[k])*a),
                        TexMode::OpaqueTinted => tex*srgb_linear(vertex[k]),
                        TexMode::Cutout => tex*srgb_linear(tint[k]),
                        _ => tex,
                    }};
                    px[k]=pixel_byte(linear_srgb(value));
                }
                if mode!=TexMode::Cutout && mode!=TexMode::Decal {px[3]=255;}
            }
            out
        })};
        m.texture_alpha=img.rgba.pixels.chunks_exact(4).any(|p|p[3]!=255);
        if m.texture_alpha && !gltf {
            m.opacity=Some(cache.derived(format!("alpha:{}:{alpha}",img.key),||{
                let mut rgba=(*img.rgba).clone();for p in rgba.pixels.chunks_exact_mut(4){let v=pixel_byte(p[3] as f32/255.0*alpha);p.copy_from_slice(&[v,v,v,255]);}rgba
            }));
        }
        m.base=Some(img);m.color=[1.0;3];
    }
    if maps.iter().any(Option::is_some) || sp.draw.surface_tint.is_some() {m.metallic=0.0;m.roughness=1.0;}
    if m.rough.is_some(){m.roughness=1.0;}
    if m.metal.is_some(){m.metallic=1.0;}
    if gltf {m.packed=packed_pbr(cache,m.rough.as_ref(),m.metal.as_ref());}
    else {
        m.rough=m.rough.as_ref().map(|i|scalar_image(cache,i,0));
        m.metal=m.metal.as_ref().map(|i|scalar_image(cache,i,0));
    }
    m
}
#[derive(Default)]
struct ObjImages { folder:String, files:Vec<Vec<u8>>, ids:HashMap<String,usize> }
impl ObjImages {
    fn reference(&mut self,img:&ExportImage)->Result<String,String>{
        let i=if let Some(&i)=self.ids.get(&img.key){i}else{let i=self.files.len();self.files.push(image_png(&img.rgba)?);self.ids.insert(img.key.clone(),i);i};
        Ok(format!("{}/tex_{i}.png",self.folder))
    }
    fn material(&mut self,out:&mut String,mat:&ExportMaterial,count:usize)->Result<(),String>{
        let [r,g,b]=mat.color;let a=if mat.opacity.is_some(){1.0}else{mat.alpha};
        writeln!(out,"newmtl mat_{count}\n# Roblox material: {}\nKd {r} {g} {b}\nd {a}\nillum 2\nPr {}\nPm {}",mat.name,mat.roughness,mat.metallic).unwrap();
        let [r,g,b]=mat.emission.map(linear_srgb);
        if mat.emission.iter().any(|&v|v>0.0){writeln!(out,"Ke {r} {g} {b}").unwrap();}
        for (tag,map) in [("map_Kd",&mat.base),("map_d",&mat.opacity),("norm",&mat.normal),("map_Pr",&mat.rough),("map_Pm",&mat.metal),("map_Ke",&mat.emissive)] {
            if let Some(img)=map {writeln!(out,"{tag} {}",self.reference(img)?).unwrap();}
        }
        out.push('\n');Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn write(&self,path:&Path)->Result<Option<PathBuf>,String>{
        if self.files.is_empty(){return Ok(None);}
        let folder=path.with_file_name(&self.folder);
        fs::create_dir_all(&folder).map_err(|e|io_error(&folder,e))?;
        for (i,data) in self.files.iter().enumerate(){progress::item("Writing textures",&self.folder,i,self.files.len());if let Err(e)=write_atomic(&folder.join(format!("tex_{i}.png")),data){let _=fs::remove_dir_all(&folder);return Err(e);}}
        Ok(Some(folder))
    }
}

// Classic clothing only: retain geometry and weights, replace UVs and bake the
// body color underneath the template. R15 uses the existing atlas compositor.
fn classic_clothing(doc:&Document, sp:&scene::ScenePart, corners:&mut [Corner], c:[f32;3], alpha:f32,
    material:&mut ExportMaterial, cache:&mut ExportImageCache, notes:&mut Vec<String>) {
    use assets::ClothingLayer;
    let Some((name,shirt,pants))=&sp.clothing else{return;};
    let Some(role)=assets::clothing_role(name) else{return;};
    let mut load=|id:&Option<String>| id.as_deref().and_then(|id|match cache.load(doc,id){
        Ok(img)=>Some(img),Err(e)=>{notes.push(format!("{name}: clothing: {e}"));None}
    });
    let s=load(shirt);let p=load(pants);drop(load);
    if s.is_none()&&p.is_none(){return;}
    let key=format!("clothing:{:?}:{:?}:{c:?}:{}",s.as_ref().map(|i|&i.key),p.as_ref().map(|i|&i.key),name);
    let img=if let Some(look)=sp.r15_look.as_ref().filter(|_|sp.mesh_asset.is_some()) {
        let uv:Vec<_>=corners.iter().map(|v|v.uv).collect();
        let Some(mapped)=assets::r15_atlas_uvs(name,&uv) else{return;};
        let key=format!("r15:{:?}:{:?}:{}",s.as_ref().map(|i|&i.key),p.as_ref().map(|i|&i.key),look.key());
        let result=cache.images.entry(key.clone()).or_insert_with(||
            assets::r15_composite(look,s.as_ref().map(|i|i.rgba.as_ref()),p.as_ref().map(|i|i.rgba.as_ref()))
                .map(Arc::new).ok_or_else(||"R15 atlas unavailable".to_string())).clone();
        let rgba=match result{Ok(rgba)=>rgba,Err(e)=>{notes.push(format!("{name}: {e}"));return;}};
        for (v,uv) in corners.iter_mut().zip(mapped){v.uv=uv;}
        ExportImage{key,rgba}
    } else {
        let rgba=match role.layer {
            ClothingLayer::Torso=>assets::composite_over(p.as_ref().map(|i|i.rgba.as_ref()),s.as_ref().map(|i|i.rgba.as_ref())),
            ClothingLayer::Shirt=>s.as_ref().map(|i|(*i.rgba).clone()),
            ClothingLayer::Pants=>p.as_ref().map(|i|(*i.rgba).clone()),
        };
        let Some(mut rgba)=rgba else{return;};
        let positions:Vec<_>=corners.iter().map(|v|v.p).collect();
        let Some(uvs)=assets::body_template_uvs(name,&positions) else{return;};
        for (v,uv) in corners.iter_mut().zip(uvs){v.uv=uv;}
        for pixel in rgba.pixels.chunks_exact_mut(4){let a=pixel[3] as f32/255.0;
            for k in 0..3{pixel[k]=pixel_byte(linear_srgb(srgb_linear(pixel[k] as f32/255.0)*a+srgb_linear(c[k])*(1.0-a)));}
            pixel[3]=255;
        }
        cache.derived(key,||rgba)
    };
    // Template UVs do not describe the old normal/roughness maps.
    *material=ExportMaterial{base:Some(img),color:[1.0;3],alpha,name:"ClassicClothing".into(),..Default::default()};
}

// Project authored face textures on the existing triangles rather than adding
// a cube proxy. Skin with arbitrary weights needs a separate UV set / bake.
fn decal_corners(corners:&[Corner], face:u32, size:Vec3, tiling:Option<[f32;4]>, mesh:bool, layer:usize)->Vec<Corner>{
    let mut out=Vec::new();
    let (w,h)=match face{0|3=>(size.z.abs(),size.y.abs()),1|4=>(size.x.abs(),size.z.abs()),_=>(size.x.abs(),size.y.abs())};
    let offset=(0.0005*(layer.min(32)+1) as f32).min(size.abs().min_element()*0.005);
    for t in corners.chunks_exact(3){
        let n=(t[1].p-t[0].p).cross(t[2].p-t[0].p);
        if scene::decal_face_of(n)!=Some(face){continue;}
        for v in t {
            let mut uv=scene::decal_face_uv(face,v.p);
            if let Some([su,sv,ou,ov])=tiling {
                if [su,sv,ou,ov].iter().all(|v|v.is_finite()){
                    let origin=if mesh{Vec2::new(w,h)*0.5}else{Vec2::ZERO};
                    uv=(uv*Vec2::new(w,h)+Vec2::new(ou,ov)-origin)/Vec2::new(su.max(0.01),sv.max(0.01));
                }
            }
            let normal=(v.n/size).normalize_or_zero();
            out.push(Corner{p:v.p+normal*offset/size,n:v.n,uv});
        }
    }out
}
fn decal_material(cache:&mut ExportImageCache,img:ExportImage,d:&scene::DecalDesc)->ExportMaterial{
    let alpha=if d.transparency.is_finite(){1.0-d.transparency.clamp(0.0,1.0)}else{1.0};
    let tint=d.color.map(|v|if v.is_finite(){linear_srgb(v)}else{1.0});
    let opacity=cache.derived(format!("decal-opacity:{}:{alpha}",img.key),||{
        let mut rgba=(*img.rgba).clone();for p in rgba.pixels.chunks_exact_mut(4){let v=pixel_byte(p[3] as f32/255.0*alpha);p.copy_from_slice(&[v,v,v,255]);}rgba
    });
    ExportMaterial{color:tint,alpha,base:Some(img),opacity:Some(opacity),texture_alpha:true,name:"Decal".into(),..Default::default()}
}

fn obj_geometry(corners:&[Corner], xf:Xform, size:Vec3, scale:f32, name:&str, group:&str,
    material:&ExportMaterial, start_index:usize, mut obj_images:Option<&mut ObjImages>)
    -> Result<(String,String,usize),String> {
    let mut obj=String::new(); let mut mtl=String::new(); let mut index=start_index;
        if let Some(images)=obj_images.as_deref_mut(){images.material(&mut mtl,material,start_index)?;}
        else {writeln!(mtl,"newmtl mat_{start_index}\nKd {} {} {}\nd {}\nillum 1\n",material.color[0],material.color[1],material.color[2],material.alpha).unwrap();}
        writeln!(obj,"o {start_index}_{name}\ng {group}\nusemtl mat_{start_index}").unwrap();
        for t in corners.chunks_exact(3) {
            let p = [t[0],t[1],t[2]].map(|v|xf.apply(v.p*size)*scale);
            let mut n = [t[0],t[1],t[2]].map(|v|(xf.rot*(v.n/size)).normalize_or_zero());
            let face=(p[1]-p[0]).cross(p[2]-p[0]).normalize_or_zero();
            if !p.iter().chain(n.iter()).all(|v|v.is_finite()) || !t.iter().all(|v|v.uv.is_finite()) { return Err(format!("Non-finite geometry: {}",name)); }
            if face==Vec3::ZERO { continue; }
            for v in &mut n { if *v==Vec3::ZERO { *v=face; } }
            for j in 0..3 {
                writeln!(obj,"v {} {} {}\nvt {} {}\nvn {} {} {}",p[j].x,p[j].y,p[j].z,t[j].uv.x,1.0-t[j].uv.y,n[j].x,n[j].y,n[j].z).unwrap();
            }
            let [a,b,c]=if face.dot(n[0]+n[1]+n[2])<0.0 {[index,index+2,index+1]}else{[index,index+1,index+2]};
            writeln!(obj,"f {a}/{a}/{a} {b}/{b}/{b} {c}/{c}/{c}").unwrap();
            index=index.checked_add(3).ok_or("Too many vertices")?;
        }
        if index == start_index { return Err("No non-degenerate triangles".into()); }
    Ok((obj,mtl,index))
}

// Extra static surfaces (decals/terrain). Rigid decals reuse their host's Motor6D.
fn extra_mesh(doc:&Document, r:Ref, roots:&[Ref], name:&str, group:&str, xf:Xform, size:Vec3,
    unit:f32, corners:&[Corner], material:ExportMaterial, index:usize,
    gltf:Option<&mut GltfScene>, images:Option<&mut ObjImages>) -> Result<(String,String,usize),String> {
    if let Some(scene)=gltf {
        let mut object=GltfObject::new(doc,r,roots,name,xf,size,unit,corners,material.color,material.alpha,None)?;
        object.material=Some(material);
        let next=index.checked_add(object.vertices.len()).ok_or("Too many vertices")?;
        if let Some(note)=scene.writer.object(doc,object,Some(r)){scene.notes.push(note);}
        Ok((String::new(),String::new(),next))
    } else { obj_geometry(corners,xf,size,unit,name,group,&material,index,images) }
}

fn terrain_corners(mesh:&rustudio_core::terrain::MaterialMesh, indices:&[u32])->Result<Vec<Corner>,String>{
    if mesh.positions.len()!=mesh.normals.len() || indices.len()%3!=0{return Err("Invalid terrain mesh".into());}
    let mut out=Vec::with_capacity(indices.len());
    for tri in indices.chunks_exact(3){
        let mut v=[Corner{p:Vec3::ZERO,n:Vec3::ZERO,uv:Vec2::ZERO};3];
        for (corner,&id) in v.iter_mut().zip(tri){
            let i=id as usize;
            corner.p=Vec3::from_array(*mesh.positions.get(i).ok_or("Invalid terrain index")?);
            corner.n=Vec3::from_array(*mesh.normals.get(i).ok_or("Invalid terrain normal index")?);
        }
        let normal=(v[1].p-v[0].p).cross(v[2].p-v[0].p);
        let face=scene::decal_face_of(normal).unwrap_or(1);
        for corner in &mut v{corner.uv=scene::decal_face_uv(face,corner.p/rustudio_core::terrain::VOXEL);}
        out.extend(v);
    }
    Ok(out)
}
fn terrain_material(doc:&Document,r:Ref,id:u8)->ExportMaterial{
    use rustudio_core::terrain;
    let water=terrain::is_water(id);
    let default=rustudio_core::terrain_mat::material(id,doc::use_2022_materials(doc)).map(|m|m.default_color).unwrap_or_else(||terrain::material_color(id)).map(|v|v as f32/255.0);
    let color=if water {
        match doc.prop(r,"WaterColor"){
            Some(Variant::Color3(c))=>[c.r,c.g,c.b],
            Some(Variant::Color3uint8(c))=>[c.r,c.g,c.b].map(|v|v as f32/255.0),_=>default,
        }
    }else{
        doc.prop(r,"MaterialColors").as_ref().and_then(rustudio_core::terrain_mat::material_colors_bytes)
            .and_then(|bytes|{let i=id as usize*3;bytes.get(i..i+3).map(|c|[c[0],c[1],c[2]].map(|v|v as f32/255.0))}).unwrap_or(default)
    }.map(|v|if v.is_finite(){v.clamp(0.0,1.0)}else{1.0});
    let t=doc::f32_of(doc.prop(r,"WaterTransparency")).unwrap_or(0.3);
    let alpha=if water&&t.is_finite(){1.0-t.clamp(0.0,1.0)}else{1.0};
    ExportMaterial{color,alpha,name:terrain::material_name(id).into(),roughness:if water{0.15}else{0.9},..Default::default()}
}

// Portable texture bake of the visual terrain triangles. A bounded atlas
// page stores one padded tile per triangle, including the three-way material
// blend. This preserves top/side/bottom textures without Blender-specific nodes.
#[derive(Clone, Default)]
struct TerrainMaps {
    base: Option<Arc<Rgba>>, normal: Option<Arc<Rgba>>, rough: Option<Arc<Rgba>>,
    metal: Option<Arc<Rgba>>, height: Option<Arc<Rgba>>, spec: Option<Arc<Rgba>>,
    acr: bool, ycocg: bool,
}
#[cfg(not(target_arch = "wasm32"))]
fn terrain_cached_acr(pack:u64, fidelity:&str)->Result<Arc<Rgba>,String>{
    let path=assets::cache_dir().join("assets").join(format!("{pack}_acr_ktx2-7rdo-{fidelity}.ktx2"));
    let data=fs::read(path).map_err(|e|e.to_string())?;
    // Same decoder as the renderer, but never issue an ACR network request.
    let read_u32=|o:usize| data.get(o..o+4).and_then(|b|b.try_into().ok()).map(u32::from_le_bytes);
    let width=read_u32(20).ok_or("short terrain KTX2 header")?;
    let levels=read_u32(40).ok_or("short terrain KTX2 header")?.max(1);
    if width==0 || width>4096 || !width.is_power_of_two() || read_u32(24)!=Some(width) || levels>width.ilog2()+1 {return Err("invalid terrain KTX2 dimensions".into());}
    let levels=rustudio_render::matpack::ktx2_levels(&data)?;
    let index=levels.iter().position(|(s,_)|*s==512).unwrap_or(0);
    let (size,pixels)=levels.into_iter().nth(index).ok_or("empty terrain texture")?;
    if size==0 || pixels.len()!=size as usize*size as usize*4{return Err("invalid terrain texture".into());}
    Ok(Arc::new(Rgba{width:size,height:size,pixels}))
}
fn terrain_maps(doc:&Document,pack:u64,cache:&mut ExportImageCache,notes:&mut Vec<String>)->TerrainMaps{
    use rustudio_core::texture_pack;
    if !texture_pack::is_variant_pack(pack) && !assets::place_content_ok(&format!("rbxassetid://{pack}")) {
        notes.push(format!("Terrain pack {pack}: asset access denied"));return TerrainMaps::default();
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !texture_pack::is_variant_pack(pack) && !std::env::var("RUSTUDIO_TERRAIN_ACR").is_ok_and(|v|v=="0") {
        if let (Ok(base),Ok(normal),Ok(spec))=(terrain_cached_acr(pack,"0240"),terrain_cached_acr(pack,"2240"),terrain_cached_acr(pack,"4240")) {
            return TerrainMaps{base:Some(base),normal:Some(normal),spec:Some(spec),acr:true,ycocg:rustudio_core::terrain_mat::pre2022_pack(pack),..Default::default()};
        }
    }
    let p=match texture_pack::variant_pack(pack).map(Ok).unwrap_or_else(||cache.native_pack(doc,pack)){
        Ok(p)=>p,Err(e)=>{notes.push(format!("Terrain: {e}"));return TerrainMaps::default();}
    };
    let mut load=|id:Option<u64>|id.and_then(|id|match cache.load(doc,&format!("rbxassetid://{id}")){
        Ok(i)=>Some(i.rgba),Err(e)=>{notes.push(format!("Terrain map {id}: {e}"));None}
    });
    TerrainMaps{base:load(p.color),normal:load(p.normal),rough:load(p.roughness),metal:load(p.metalness),height:load(p.height),..Default::default()}
}
#[derive(Clone)]
struct TerrainFace {
    tex:rustudio_core::terrain_mat::Tex, maps:TerrainMaps, color:[f32;3],
    avg:[f32;3], recolor:[f32;3], tint:bool,
}
fn terrain_faces(doc:&Document,r:Ref,cache:&mut ExportImageCache,notes:&mut Vec<String>,used:&HashSet<u8>,
    packs:&mut HashMap<u64,TerrainMaps>,faces:&mut HashMap<u8,TerrainFace>){
    use rustudio_core::terrain_mat as tm;
    let modern=doc::use_2022_materials(doc);
    for &pal in used {
        if faces.contains_key(&pal){continue;}
        let id=pal/3;
        let color=terrain_material(doc,r,id).color;
        let table=tm::material(id,modern);
        let override_tex=tm::terrain_override(doc,id,modern);
        let tint=modern||override_tex.is_some();
        let tex=override_tex.or_else(||table.and_then(|t|t.faces[(pal%3) as usize].clone())).unwrap_or_default();
        let maps=if tex.pack==0{TerrainMaps::default()}else{packs.entry(tex.pack).or_insert_with(||terrain_maps(doc,tex.pack,cache,notes)).clone()};
        let (avg,default)=table.map(|t|(t.avg_albedo.map(|v|v as f32/255.0),t.default_color.map(|v|v as f32/255.0))).unwrap_or((color,color));
        faces.insert(pal,TerrainFace{tex,maps,color,avg,recolor:tm::recolor(default,color),tint});
    }
}
fn terrain_sample_image(img:Option<&Arc<Rgba>>,uv:Vec2,default:[f32;4])->[f32;4]{
    let Some(img)=img else{return default;};
    // Bilinear, repeat addressing, matching textureSample on the terrain.
    let coord=Vec2::new(uv.x.rem_euclid(1.0)*img.width as f32-0.5,uv.y.rem_euclid(1.0)*img.height as f32-0.5);
    let x=coord.x.floor() as i32;let y=coord.y.floor() as i32;
    let f=coord-Vec2::new(x as f32,y as f32);
    let at=|x:i32,y:i32,k:usize|img.pixels[(y.rem_euclid(img.height as i32) as usize*img.width as usize+x.rem_euclid(img.width as i32) as usize)*4+k] as f32/255.0;
    std::array::from_fn(|k|{let a=at(x,y,k)*(1.0-f.x)+at(x+1,y,k)*f.x;let b=at(x,y+1,k)*(1.0-f.x)+at(x+1,y+1,k)*f.x;a*(1.0-f.y)+b*f.y})
}
fn terrain_uv(p:Vec3,axis:u8,rnd:u8,tex:&rustudio_core::terrain_mat::Tex)->Vec2{
    use rustudio_core::terrain::{AXIS_U,AXIS_V};
    let i=(axis as usize).min(17);
    let uv=Vec2::new(p.dot(Vec3::from_array(AXIS_U[i])),p.dot(Vec3::from_array(AXIS_V[i])))*tex.tiling;
    let r=(rnd as f32/128.0-1.0)*tex.rotation;
    let k=rnd as f32;
    uv*(1.0-r*r).max(0.0).sqrt()+Vec2::new(uv.y*r,-uv.x*r)+Vec2::new(k,(k*2.6651442).floor())*tex.detiling
}
#[derive(Clone,Copy)]
struct TerrainSample {color:Vec3,nxy:Vec2,rough:f32,metal:f32,height:f32}
fn terrain_sample(face:&TerrainFace,uv:Vec2)->TerrainSample{
    let m=&face.maps;
    let a=terrain_sample_image(m.base.as_ref(),uv,[face.avg[0],face.avg[1],face.avg[2],0.0]);
    let mut c=Vec3::new(a[0],a[1],a[2]);
    if m.ycocg {let (co,y,cg)=(a[0]-0.5,a[1],a[2]-0.5);c=Vec3::new(y-cg+co,y+cg,y-cg-co).clamp(Vec3::ZERO,Vec3::ONE);}
    if face.tint {c*=Vec3::ONE.lerp(Vec3::from_array(face.color),a[3]);}
    else {
        let [l,co,cg]=face.recolor;
        let y=(c.x+2.0*c.y+c.z)*0.25*l;let a=(c.x-c.z)*0.5;let b=(2.0*c.y-c.x-c.z)*0.25;
        let (a,b)=(co*a-cg*b,cg*a+co*b);c=Vec3::new(y-b+a,y+b,y-b-a);
    }
    let n=terrain_sample_image(m.normal.as_ref(),uv,[0.5,0.5,1.0,0.5]);
    let (nxy,rough,metal,height)=if m.acr{
        let s=terrain_sample_image(m.spec.as_ref(),uv,[0.0,1.0,0.0,0.5]);
        (Vec2::new(n[3],n[1]),s[1],s[0],s[3])
    }else{(Vec2::new(n[0],n[1]),terrain_sample_image(m.rough.as_ref(),uv,[1.0;4])[0],terrain_sample_image(m.metal.as_ref(),uv,[0.0;4])[0],terrain_sample_image(m.height.as_ref(),uv,[0.5;4])[0])};
    TerrainSample{color:c,nxy,rough,metal,height}
}
fn terrain_blend_weights(b:Vec3,s:[TerrainSample;3],f:[&TerrainFace;3])->Vec3{
    let h=b*Vec3::from_array(std::array::from_fn(|i|((s[i].height-f[i].tex.blend_min)/(f[i].tex.blend_max-f[i].tex.blend_min).max(1e-4)).clamp(0.0,1.0)));
    let soft=b.dot(Vec3::new(f[0].tex.blend_scale,f[1].tex.blend_scale,f[2].tex.blend_scale)).max(1e-4);
    let w=((h-Vec3::new(h.y.max(h.z),h.x.max(h.z),h.x.max(h.y))+Vec3::splat(soft*0.5))/soft).clamp(Vec3::ZERO,Vec3::ONE);
    let sum=w.x+w.y+w.z;if sum>1e-4 {w/sum}else{b}
}
// Each page is at most 512 tiles. Padding is filled by extending the nearest
// triangle edge; atlas images are owned by this batch, not the source cache.
fn terrain_bake(tris:&[rustudio_core::terrain::TerrainVertex],faces:&HashMap<u8,TerrainFace>,tile:u32,key:&str,gltf:bool)->Result<(Vec<Corner>,ExportMaterial),String>{
    progress::check()?;
    let count=tris.len()/3;let cols=(count as f32).sqrt().ceil().max(1.0) as u32;
    let rows=(count as u32).div_ceil(cols);let (width,height)=(cols*tile,rows*tile);
    let image=||Rgba{width,height,pixels:vec![0; width as usize*height as usize*4]};
    let mut base=image();let mut normal=image();let mut pbr=image();
    let mut corners=Vec::with_capacity(tris.len());
    let pad=2.0;let span=tile as f32-2.0*pad-1.0;
    for (i,tri) in tris.chunks_exact(3).enumerate(){
        progress::check()?;
        progress::item("Terrain texture baking",key,i,count);
        let f=[&faces[&tri[0].palette[0]],&faces[&tri[0].palette[1]],&faces[&tri[0].palette[2]]];
        let p=[0,1,2].map(|i|Vec3::from_array(tri[i].pos));
        let n=[0,1,2].map(|i|Vec3::new(tri[i].normal[0] as f32,tri[i].normal[1] as f32,tri[i].normal[2] as f32).normalize_or_zero());
        let axis=tri[0].axis;let rnd=tri[0].rand;
        let x0=i as u32%cols*tile;let y0=i as u32/cols*tile;
        let uv0=Vec2::new(x0 as f32+pad+0.5,y0 as f32+pad+0.5);
        let dims=Vec2::new(width as f32,height as f32);
        for j in 0..3 {let uv=(uv0+match j{0=>Vec2::ZERO,1=>Vec2::new(span,0.0),_=>Vec2::new(0.0,span)})/dims;corners.push(Corner{p:p[j],n:n[j],uv});}
        let one=tri[0].palette[0]==tri[0].palette[1]&&tri[0].palette[1]==tri[0].palette[2]&&axis[0]==axis[1]&&axis[1]==axis[2]&&((rnd[0]==rnd[1]&&rnd[1]==rnd[2])||(f[0].tex.detiling==0.0&&f[0].tex.rotation==0.0));
        // UV is affine in world position; calculate per triangle, not per texel.
        let uv:[[Vec2;3];3]=std::array::from_fn(|j|p.map(|p|terrain_uv(p,axis[j],rnd[j],&f[j].tex)));
        for y in 0..tile {for x in 0..tile {
            let a=((x as f32-pad)/span).max(0.0);let b=((y as f32-pad)/span).max(0.0);
            let sum=(a+b).max(1.0);let b=Vec3::new((1.0-a-b).max(0.0),a/sum,b/sum);
            let sample=|j:usize|terrain_sample(f[j],uv[j][0]*b.x+uv[j][1]*b.y+uv[j][2]*b.z);
            let s0=sample(0);let s=if one{[s0;3]}else{[s0,sample(1),sample(2)]};
            let w=if one{Vec3::X}else{terrain_blend_weights(b,s,f)};
            let c=s[0].color*w.x+s[1].color*w.y+s[2].color*w.z;
            let rgb=c.to_array().map(|v|pixel_byte(linear_srgb(v*v)));
            let rough=0.089+0.911*Vec3::new(s[0].rough,s[1].rough,s[2].rough).dot(w);
            let metal=Vec3::new(s[0].metal,s[1].metal,s[2].metal).dot(w);
            let n0=(n[0]*b.x+n[1]*b.y+n[2]*b.z).normalize_or_zero();
            let nt=(s[0].nxy*w.x+s[1].nxy*w.y+s[2].nxy*w.z)*2.0-Vec2::ONE;
            let nz=(1.0-nt.length_squared()).max(0.0).sqrt();
            let gain=if one{1.0}else{1.0/w.length_squared().max(1e-4).sqrt()};
            let nb=((Vec3::new(nt.x,nt.y,nz)-Vec3::Z)*gain+Vec3::Z).normalize_or_zero();
            let edge=Vec3::new((axis[0]>7) as u8 as f32,(axis[1]>7) as u8 as f32,(axis[2]>7) as u8 as f32).dot(w);
            let tan=Vec3::new(n0.z,0.0,-n0.x).lerp(Vec3::new(-n0.y,n0.x,0.0),edge);
            let bit=Vec3::Y.lerp(Vec3::new(0.0,-n0.z,n0.y),edge);
            let bump=(tan*nb.x+bit*nb.y+n0*nb.z).normalize_or_zero();
            // Transform the shader's world-space bump into this UV triangle's
            // tangent frame. OBJ flips V when writing; keep a single convention.
            let t=((p[1]-p[0])-n0*n0.dot(p[1]-p[0])).normalize_or_zero();
            let bt=n0.cross(t);let bt=if bt.dot(p[2]-p[0])<0.0{-bt}else{bt};
            let nn=if t==Vec3::ZERO||n0==Vec3::ZERO{Vec3::Z}else{Vec3::new(bump.dot(t),-bump.dot(bt),bump.dot(n0)).normalize_or_zero()};
            let off=((y0+y) as usize*width as usize+(x0+x) as usize)*4;
            base.pixels[off..off+4].copy_from_slice(&[rgb[0],rgb[1],rgb[2],255]);
            normal.pixels[off..off+4].copy_from_slice(&[pixel_byte(nn.x*0.5+0.5),pixel_byte(nn.y*0.5+0.5),pixel_byte(nn.z*0.5+0.5),255]);
            pbr.pixels[off..off+4].copy_from_slice(&[255,pixel_byte(rough),pixel_byte(metal),255]);
        }}
    }
    let img=|suffix:&str,rgba:Rgba|ExportImage{key:format!("terrain-bake:{key}:{suffix}"),rgba:Arc::new(rgba)};
    let mut mat=ExportMaterial{color:[1.0;3],roughness:1.0,metallic:1.0,name:"Terrain baked PBR".into(),base:Some(img("color",base)),normal:Some(img("normal",normal)),..Default::default()};
    if gltf{mat.packed=Some(img("pbr",pbr));}else{
        let mut rough=pbr.clone();let mut metal=pbr;
        for px in rough.pixels.chunks_exact_mut(4){let v=px[1];px.copy_from_slice(&[v,v,v,255]);}
        for px in metal.pixels.chunks_exact_mut(4){let v=px[2];px.copy_from_slice(&[v,v,v,255]);}
        mat.rough=Some(img("rough",rough));mat.metal=Some(img("metal",metal));
    }
    Ok((corners,mat))
}

fn build(doc: &Document, roots: &[Ref], scale: f32, mtl_name: &str, gltf: Option<&mut GltfScene>) -> Result<(String,String,usize,usize),String> {
    build_with_images(doc,roots,scale,mtl_name,gltf,None)
}
fn build_with_images(doc: &Document, roots: &[Ref], scale: f32, mtl_name: &str, mut gltf: Option<&mut GltfScene>, mut obj_images: Option<&mut ObjImages>) -> Result<(String,String,usize,usize),String> {
    progress::check()?;
    progress::phase("Preparing geometry", "Inspecting selection");
    if !scale.is_finite() || scale <= 0.0 { return Err("Invalid export scale".into()); }
    let mut obj = format!("# RusTudio OBJ; Y-up; -Z-forward; meters per stud: {scale}\nmtllib {mtl_name}\n");
    let mut mtl = String::from("# RusTudio materials\n");
    let selected: HashSet<_> = roots.iter().copied().collect();
    let roots: Vec<_> = roots.iter().copied().filter(|r| {
        let mut cursor = *r;
        while let Some(i) = doc.dom.get_by_ref(cursor) {
            let parent = i.parent();
            if parent == cursor { break; }
            if selected.contains(&parent) { return false; }
            cursor = parent;
        }
        true
    }).collect();
    // Count unique geometry candidates, including nested Models, without
    // changing the traversal or export result. Skip this pass for direct tests.
    let mut total = 0usize;
    if progress::active() {
        let mut pending = roots.clone();
        let mut visited = HashSet::new();
        while let Some(r) = pending.pop() {
            progress::check()?;
            if !visited.insert(r) { continue; }
            if let Some(inst) = doc.dom.get_by_ref(r) {
                pending.extend(inst.children().iter().copied());
                if inst.class == "Terrain" || doc::is_a(inst.class.as_str(), "BasePart") { total += 1; }
            }
        }
    }
    let mut done = 0usize;
    if let Some(scene) = gltf.as_deref_mut() {
        progress::phase("Geometry", "Preparing skeletal hierarchy");
        let (rigs, membership, notes) = motor_rigs(doc, &roots, scale);
        progress::check()?;
        scene.writer.motor_rigs = rigs;
        scene.writer.motor_membership = membership;
        for note in &notes { eprintln!("[glTF export] {note}"); }
        scene.notes.extend(notes);
    }
    let mut stack: Vec<_> = roots.iter().rev().copied().map(|r|(r,String::new())).collect();
    let mut seen = HashSet::new();
    let mut meshes: HashMap<String, (mesh::MeshData, Option<std::sync::Arc<skin::Base>>)> = HashMap::new();
    let mut mesh_failures:HashMap<String,String>=HashMap::new();
    let mut warnings = Vec::new();
    let mut material_notes = Vec::new();
    let mut texture_cache = ExportImageCache::default();
    let mut count = 0usize;
    let mut index = 1usize;
    while let Some((r, parent)) = stack.pop() {
        progress::check()?;
        if !seen.insert(r) { continue; }
        let Some(inst) = doc.dom.get_by_ref(r) else { warnings.push(format!("Missing instance: {r:?}")); continue; };
        let name = safe_name(&inst.name);
        let group = if parent.is_empty() { name.clone() } else { format!("{parent}_{name}") };
        stack.extend(inst.children().iter().rev().copied().map(|c|(c,group.clone())));
        let class = inst.class.as_str();
        if class == "Terrain" || doc::is_a(class, "BasePart") {
            progress::item("Geometry", &inst.name, done, total);
            done += 1;
        }
        if class=="Terrain" {
            use rustudio_core::terrain::{self,Voxels};
            // Only the selected Terrain instance is exported. Its SmoothGrid
            // is read directly; no voxel edits or renderer state changes.
            let voxels=match doc.prop(r,"SmoothGrid"){
                Some(Variant::BinaryString(b))=>Voxels::decode(b.as_ref()),
                Some(Variant::SharedString(b))=>Voxels::decode(b.data()),
                None=>Ok(Voxels::empty()),
                _=>Err("Unexpected Terrain.SmoothGrid type".into()),
            };
            let voxels=match voxels{Ok(v)=>v,Err(e)=>{warnings.push(format!("Terrain: {e}"));continue;}};
            let mut exported=false;
            // Use the visual mesher: palette, axis and per-corner randoms
            // are lost by the collision/material mesh builder.
            let modern=doc::use_2022_materials(doc);
            let cube=|id|rustudio_core::terrain_mat::material(id,modern).is_some_and(|m|m.cube);
            let mut keys=Vec::new();
            for k in voxels.chunk_keys(){keys.push(k);for a in 0..3{let mut n=k;n[a]-=1;keys.push(n);}}
            keys.sort_unstable();keys.dedup();
            #[cfg(not(target_arch = "wasm32"))]
            let tile=std::env::var("RUSTUDIO_TERRAIN_EXPORT_TILE").ok().and_then(|s|s.parse::<u32>().ok()).unwrap_or(32).clamp(16,64);
            #[cfg(target_arch = "wasm32")]
            let tile=32u32;
            let mut faces=HashMap::new();let mut packs=HashMap::new();let mut page=0usize;
            let chunks = keys.len();
            for (chunk, key) in keys.into_iter().enumerate() {
                progress::check()?;
                progress::item("Terrain geometry", &inst.name, chunk, chunks);
                let triangles=terrain::chunk_triangles(&voxels,key,&cube);
                for batch in triangles.chunks(512*3){
                    progress::check()?;
                    let used=batch.chunks_exact(3).flat_map(|t|t[0].palette[..3].iter().copied()).collect::<HashSet<_>>();
                    terrain_faces(doc,r,&mut texture_cache,&mut material_notes,&used,&mut packs,&mut faces);
                    let label=format!("Terrain_Surface_{page}");
                    let (vertices,material)=terrain_bake(batch,&faces,tile,&format!("{r:?}:{page}"),gltf.is_some())?;
                    page+=1;
                    match extra_mesh(doc,r,&roots,&label,&group,Xform{pos:Vec3::ZERO,rot:glam::Mat3::IDENTITY},Vec3::ONE,scale,
                        &vertices,material,index,gltf.as_deref_mut(),obj_images.as_deref_mut()){
                        Ok((o,m,next))=>{obj.push_str(&o);mtl.push_str(&m);index=next;exported=true;},
                        Err(e)=>warnings.push(format!("{label}: {e}")),
                    }
                }
            }
            // Water is still a static approximation; keep its existing path.
            progress::check()?;
            for mesh in terrain::build_water_meshes(&voxels){
                for (batch,indices) in mesh.indices.chunks(24_576).enumerate(){
                    progress::check()?;
                    let label=format!("Terrain_Water_{batch}");
                    let result=terrain_corners(&mesh,indices).and_then(|vertices|{
                        let material=terrain_material(doc,r,mesh.material);
                        extra_mesh(doc,r,&roots,&label,&group,Xform{pos:Vec3::ZERO,rot:glam::Mat3::IDENTITY},Vec3::ONE,scale,
                            &vertices,material,index,gltf.as_deref_mut(),obj_images.as_deref_mut())
                    });
                    match result{Ok((o,m,next))=>{obj.push_str(&o);mtl.push_str(&m);index=next;exported=true;},Err(e)=>warnings.push(format!("{label}: {e}"))}
                }
            }
            if exported{count+=1;material_notes.push("Terrain: baked near-field material blend; grass blades, emission and animated water not exported".into());}
            continue;
        }
        if !doc::is_a(class,"BasePart") { continue; }
        // Stage each object: a failure must not leave partial faces or materials.
        let result = (|| -> Result<(String, String, usize), String> {
        let mut obj = String::new();
        let mut mtl = String::new();
        let mut index = index;
        let sp = scene::part_draw(doc,inst).ok_or_else(||format!("Missing transform: {}",inst.name))?;
        let mut xf = sp.draw.xf;
        let mut size = sp.draw.size;
        let mut rig = None;
        let mut baked_skin = false;

        let mut corners = if let Some(a) = &sp.mesh_asset {
            if a.id.starts_with("rustudio-truss:") {
                if !size.is_finite() || size.min_element() <= 0.0 || size.max_element()/size.min_element() > 4096.0 { return Err("Invalid or excessive truss dimensions".into()); }
                let style = a.id.rsplit(':').next().and_then(|v|v.parse::<u32>().ok()).ok_or("Invalid truss style")?;
                let (p,n,uv) = rustudio_core::truss::generate(size,style);
                p.into_iter().zip(n).zip(uv).map(|((p,n),uv)|Corner{p,n,uv}).collect::<Vec<_>>()
            } else {
            if !meshes.contains_key(&a.id) {
                if let Some(e)=mesh_failures.get(&a.id){return Err(e.clone());}
                let bytes=match export_asset_bytes(doc,&a.id){Ok(b)=>b,Err(e)=>{mesh_failures.insert(a.id.clone(),e.clone());return Err(e);}};
                let data=match mesh::parse(&bytes){Ok(m)=>m,Err(e)=>{mesh_failures.insert(a.id.clone(),e.clone());return Err(e);}};
                let base = if data.skin.is_some() { skin::base(&a.id, &bytes) } else { None };
                meshes.insert(a.id.clone(),(data, base));
            }
            let (m, base) = &meshes[&a.id];
            if m.positions.len()!=m.normals.len() || m.positions.len()!=m.uvs.len() || m.positions.len()%3!=0 { return Err(format!("Invalid mesh attributes: {}",inst.name)); }
            let ext=(m.max-m.min).max(Vec3::splat(1e-4));
            let center=(m.max+m.min)*0.5;
            // Match game_view.rs: normalize by mesh bounds, then apply the
            // mesh's own scale/origin or MeshPart Size / InitialSize.
            if a.fit_to_part {
                if class == "MeshPart" {
                    if let Some(Variant::Vector3(v)) = doc.prop(r, "InitialSize") {
                        let initial = Vec3::new(v.x, v.y, v.z);
                        if initial.is_finite() && initial.min_element() > 1e-4 {
                            size *= ext / initial;
                        }
                    }
                }
            } else {
                size = ext * a.scale;
                xf.pos += xf.rot * a.offset;
                if a.origin { xf.pos += xf.rot * (center * a.scale); }
            }
            let try_skin = m.skin.is_some() && a.fit_to_part && (skin::part_has_bones(doc, r, &a.id)
                || skin::part_in_jointed_model(doc, r));
            if (try_skin || (gltf.is_some() && a.fit_to_part)) && m.skin.is_some() {
                let base = base.as_ref().ok_or("Invalid skin data")?;
                let len=base.positions.len();
                if len==0 || len%3!=0 || base.normals.len()!=len || base.uvs.len()!=len
                    || base.skin.corner_bones.len()!=len || base.skin.corner_weights.len()!=len
                    || base.corner_unique.len()!=len || base.firsts.iter().any(|&i|i as usize>=len)
                    || base.corner_unique.iter().any(|&i|i as usize>=base.firsts.len()) {
                    return Err("Malformed skin geometry".into());
                }
                // None means an undeformed rest pose, not a failed load.
                let pose = skin::pose(doc, r, base);
                let skin_scale = skin::scale_of(doc, r, base);
                let palette = pose.as_ref().map(|p| p.0.clone()).unwrap_or_else(|| vec![rustudio_core::math::Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY }; base.skin.bones.len()]);
                let valid_skin = gltf.is_some() && base.whole && valid_weights(base);
                size = base.extent * skin_scale;
                if valid_skin {
                    rig = Some(Rig { base: base.clone(), palette, scale: skin_scale });
                    base.positions.iter().zip(&base.normals).zip(&base.uvs)
                        .map(|((&p,&n),&uv)| Corner { p,n,uv }).collect::<Vec<_>>()
                } else {
                    if gltf.is_some() { baked_skin = true; }
                    let (p,n) = match pose {
                        Some((palette, scale, origin)) => skin::deform(base, &palette, scale, origin),
                        None => (base.positions.clone(), base.normals.clone()),
                    };
                    if p.len() != n.len() || p.len() != base.uvs.len() || p.len() % 3 != 0 {
                        return Err("Invalid deformed mesh attributes".into());
                    }
                    // The renderer stores posed normals multiplied by base.extent.
                    // The common writer divides by size; compensate for mesh scale
                    // so nonuniformly scaled skinned meshes keep the rendered normals.
                    p.into_iter().zip(n).zip(base.uvs.iter().copied())
                        .map(|((p,n),uv)| Corner { p,n: n * size / base.extent,uv }).collect::<Vec<_>>()
                }
            } else {
                m.positions.iter().zip(&m.normals).zip(&m.uvs).map(|((&p,&n),&uv)| Corner{p:(p-center)/ext,n:n*ext,uv}).collect::<Vec<_>>()
            }
            }
        } else {
            if sp.draw.placeholder || (!doc::is_a(class,"Part") && !matches!(class,"WedgePart"|"CornerWedgePart")) { return Err(format!("Missing or unsupported geometry: {} ({class})",inst.name)); }
            primitive(sp.draw.mesh)
        };
        if !size.is_finite() || size.abs().min_element()<=0.0 { return Err(format!("Invalid size: {}",inst.name)); }
        if corners.is_empty() { return Err(format!("Empty geometry: {}",inst.name)); }
        if corners.len()%3!=0 { return Err("Incomplete triangles".into()); }
        let c=color(doc,r).map(|v| if v.is_finite(){v.clamp(0.0,1.0)}else{1.0});
        let transparency=doc::f32_of(doc.prop(r,"Transparency")).unwrap_or(0.0);
        let alpha=if transparency.is_finite() {1.0-transparency.clamp(0.0,1.0)} else {1.0};
        progress::check()?;
        progress::item("Materials", &inst.name, done.saturating_sub(1), total);
        let mut material=if gltf.is_some() || obj_images.is_some() {
            export_material(doc,r,&sp,c,alpha,&mut texture_cache,gltf.is_some(),&mut material_notes)
        } else {ExportMaterial{color:c,alpha,..Default::default()}};
        if let Some(tile) = material.native_tile {
            let identity = u64::from_str_radix(&r.to_string()[16..], 16).unwrap_or(0);
            let offset = Vec2::from_array(rustudio_render::matpack::uv_offset(size.abs(), sp.draw.material_id, identity));
            let tiling = rustudio_render::matpack::consts(sp.draw.material_id, doc::use_2022_materials(doc))[0];
            native_material_uvs(&mut corners, size.abs(), tile, offset, tiling);
        }
        if let Some(tile)=material.variant_tiles{variant_uvs(&mut corners,size.abs(),tile);}
        classic_clothing(doc,&sp,&mut corners,c,alpha,&mut material,&mut texture_cache,&mut material_notes);
        let can_decal=rig.is_none() && !baked_skin && !sp.skinned;
        let mut overlays=Vec::new();
        if can_decal {
            for (layer,d) in sp.decals.iter().filter(|d|!d.base_surface).enumerate(){
                if d.transparency>=1.0{continue;}
                let overlay=decal_corners(&corners,d.face,size,d.tiling,sp.mesh_asset.is_some(),layer);
                if overlay.is_empty(){continue;}
                match texture_cache.load(doc,&d.id){
                    Ok(img)=>overlays.push((layer,overlay,decal_material(&mut texture_cache,img,d))),
                    Err(e)=>material_notes.push(format!("{}: decal: {e}",inst.name)),
                }
            }
        }else if sp.decals.iter().any(|d|!d.base_surface){material_notes.push(format!("{}: weighted mesh decals require UV baking",inst.name));}

        progress::check()?;
        progress::item("Geometry", &inst.name, done.saturating_sub(1), total);
        if let Some(gltf) = gltf.as_deref_mut() {
            // Stage each complete object before mutating the output scene.
            let mut object = GltfObject::new(doc, r, &roots, &inst.name, xf, size, scale, &corners, c, alpha, rig)?;
            object.material = Some(material);
            let next = index.checked_add(object.vertices.len()).ok_or("Too many vertices")?;
            if baked_skin {
                let message = format!("{}: incomplete or unsupported skin weights; exported static pose", inst.name);
                eprintln!("[glTF export] {message}");
                gltf.notes.push(message);
            }
            if let Some(note) = gltf.writer.object(doc, object, Some(r)) {
                eprintln!("[glTF export] {note}");
                gltf.notes.push(note);
            }
            index=next;
        } else {
        let (o,m,next)=obj_geometry(&corners,xf,size,scale,&name,&group,&material,index,obj_images.as_deref_mut())?;
        obj.push_str(&o);mtl.push_str(&m);index=next;
        }
        for (layer,vertices,mat) in overlays {
            progress::check()?;
            let label=format!("{name}_Decal_{layer}");
            match extra_mesh(doc,r,&roots,&label,&group,xf,size,scale,&vertices,mat,index,gltf.as_deref_mut(),obj_images.as_deref_mut()) {
                Ok((o,m,next))=>{obj.push_str(&o);mtl.push_str(&m);index=next;},
                Err(e)=>material_notes.push(format!("{}: decal: {e}",inst.name)),
            }
        }
        Ok((obj, mtl, index))
        })();
        progress::check()?;
        match result {
            Ok((o, m, next)) => { obj.push_str(&o); mtl.push_str(&m); index = next; count += 1; }
            Err(e) => warnings.push(format!("{} ({class}, {r:?}): {e}", inst.name)),
        }
    }
    progress::check()?;
    progress::item("Geometry", "Objects processed", done, total);
    let format = if gltf.is_some() { "glTF" } else { "OBJ" };
    for w in &warnings { eprintln!("[{format} export] skipped: {w}"); }
    material_notes.sort();material_notes.dedup();
    for note in &material_notes {eprintln!("[{format} export] material: {note}");writeln!(mtl,"# Material: {}",note.replace(['\r','\n']," ")).unwrap();}
    if let Some(gltf) = gltf { gltf.warnings = warnings.clone();gltf.notes.extend(material_notes); }
    if index==1 { return Err(format!("No exportable triangles selected: {}", warnings.join("; "))); }
    // The report lives in the OBJ itself; no extra sidecar to lose.
    writeln!(obj, "# Exported {count} objects; skipped {}", warnings.len()).unwrap();
    let skipped=warnings.len();
    for w in warnings { writeln!(obj, "# Skipped: {}", w.replace(['\r','\n'], " ")).unwrap(); }
    Ok((obj,mtl,count,skipped))
}
// Stage output in the destination directory. A failed write cannot truncate an
// existing export. OBJ material files use a fresh name if one already exists.
#[cfg(not(target_arch = "wasm32"))]
static EXPORT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
#[cfg(not(target_arch = "wasm32"))]
fn unique_suffix() -> String {
    format!("{}_{}", std::process::id(), EXPORT_SEQUENCE.fetch_add(1, Ordering::Relaxed))
}
#[cfg(not(target_arch = "wasm32"))]
fn io_error(path: &Path, e: std::io::Error) -> String { format!("{}: {e}", path.display()) }
#[cfg(not(target_arch = "wasm32"))]
fn output_path(path: &Path, default_ext: &str, extensions: &[&str]) -> Result<PathBuf,String> {
    let path=if path.extension().is_none(){path.with_extension(default_ext)}else{path.to_path_buf()};
    if !path.extension().is_some_and(|e|extensions.iter().any(|x|e.eq_ignore_ascii_case(*x))) {
        return Err(format!("Choose a filename ending in {}",extensions.join(" or ")));
    }
    Ok(path)
}
#[cfg(not(target_arch = "wasm32"))]
fn ensure_parent_dir(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
    }
    Ok(())
}
#[cfg(not(target_arch = "wasm32"))]
fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> Result<(),String> {
    write_atomic_with(path,Some(data.len()),|f|f.write_all(data))
}
#[cfg(not(target_arch = "wasm32"))]
fn write_atomic_with(path:&Path, total:Option<usize>, write:impl FnOnce(&mut progress::CancelWriter<&mut fs::File>)->std::io::Result<()>) -> Result<(),String> {
    progress::check()?;
    let (temp, mut f)=loop {
        let temp=path.with_file_name(format!(".rustudio_export_{}.tmp",unique_suffix()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(f)=>break (temp,f),
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,
            Err(e)=>return Err(io_error(&temp,e)),
        }
    };
    let result={
        let mut out=progress::CancelWriter::new(&mut f,path.display().to_string(),total);
        write(&mut out).and_then(|_|out.flush())
    }.and_then(|_|f.sync_all());
    drop(f);
    let result=result.and_then(|_|progress::check().map_err(std::io::Error::other)).and_then(|_|replace_file(&temp,path));
    if let Err(e)=result { let _=fs::remove_file(&temp); return Err(io_error(path,e)); }
    Ok(())
}
#[cfg(not(target_arch = "wasm32"))]
impl MeshExporter for ObjExporter {
    fn export(&self,doc:&Document,roots:&[Ref],path:&Path)->Result<ExportReport,String>{
        let path=output_path(path,"obj",&["obj"])?;
        ensure_parent_dir(&path)?;
        let stem=path.file_stem().ok_or("Invalid OBJ filename")?.to_string_lossy();
        // ASCII material name is portable across OBJ readers; the OBJ itself
        // retains the exact selected filename, including spaces and Unicode.
        let stem=safe_name(&stem);
        let stem=if stem.is_empty(){"model"}else{&stem};
        let preferred=format!("{stem}.mtl");
        let (mtl_name,mtl_path)=if !path.with_file_name(&preferred).exists(){
            (preferred.clone(),path.with_file_name(&preferred))
        }else{loop{
            let name=format!("{stem}_{}.mtl",unique_suffix());
            let p=path.with_file_name(&name);
            if !p.exists(){break (name,p);}
        }};
        let mut images=ObjImages{folder:format!("{stem}_textures_{}",unique_suffix()),..Default::default()};
        let (obj,mtl,count,skipped)=build_with_images(doc,roots,self.meters_per_stud,&mtl_name,None,Some(&mut images))?;
        let textures=images.write(&path)?;
        let cleanup=||{if let Some(folder)=&textures{let _=fs::remove_dir_all(folder);}};
        // Reserve exclusively, never overwrite an existing material library.
        let mut f=OpenOptions::new().write(true).create_new(true).open(&mtl_path).map_err(|e|{cleanup();io_error(&mtl_path,e)})?;
        let result={
            let mut out=progress::CancelWriter::new(&mut f,mtl_path.display().to_string(),Some(mtl.len()));
            out.write_all(mtl.as_bytes()).and_then(|_|out.flush())
        }.and_then(|_|f.sync_all());
        drop(f);
        if let Err(e)=result {let _=fs::remove_file(&mtl_path);cleanup();return Err(io_error(&mtl_path,e));}
        if let Err(e)=write_atomic(&path,obj.as_bytes()){let _=fs::remove_file(&mtl_path);cleanup();return Err(e);}
        Ok(ExportReport{count,skipped,path})
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn primitive_triangles_have_outward_normals(){
        for kind in [MeshKind::Block,MeshKind::Ball,MeshKind::Cylinder,MeshKind::Wedge,MeshKind::CornerWedge] {
            let v=primitive(kind); assert!(!v.is_empty());
            for t in v.chunks_exact(3) { let f=(t[1].p-t[0].p).cross(t[2].p-t[0].p); assert!(f.dot(t[0].n+t[1].n+t[2].n)>=-1e-6); }
        }
    }
}

// glTF is right-handed Y-up, like Roblox. Blender's importer converts to Z-up.
// A skin is emitted per MeshPart, using the same palette as the renderer.
use glam::{Mat4, Quat};
use rustudio_core::math::Xform;
use serde_json::{json, Value};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct GltfExporter { pub meters_per_stud: f32 }
struct Rig { base: std::sync::Arc<skin::Base>, palette: Vec<Xform>, scale: Vec3 }
fn valid_weights(base: &skin::Base) -> bool {
    let n = base.skin.bones.len();
    n > 0 && n <= 65536 && base.skin.corner_bones.len() == base.positions.len()
        && base.skin.corner_weights.len() == base.positions.len()
        && base.skin.corner_bones.iter().zip(&base.skin.corner_weights).all(|(ids, ws)| {
            ws.iter().all(|w| w.is_finite() && *w >= 0.0)
                && (ws.iter().sum::<f32>() - 1.0).abs() < 1e-4
                && ids.iter().zip(ws).all(|(&id, &w)| w == 0.0 || (id as usize) < n)
        })
}
fn compose(a: Xform, b: Xform) -> Xform {
    Xform { pos: a.apply(b.pos), rot: a.rot * b.rot }
}
fn trs(x: Xform, unit: f32) -> ( [f32;3], [f32;4] ) {
    ((x.pos * unit).to_array(), Quat::from_mat3(&x.rot).normalize().to_array())
}
fn matrix(x: Xform, unit: f32) -> [f32;16] {
    Mat4::from_rotation_translation(Quat::from_mat3(&x.rot).normalize(), x.pos * unit).to_cols_array()
}
fn finite_xf(x: Xform) -> bool { x.pos.is_finite() && x.rot.is_finite() }
struct GltfObject {
    name: String, parents: Vec<(Ref,String)>, xf: Xform, unit: f32,
    vertices: Vec<Corner>, source: Vec<usize>, color: [f32;3], alpha: f32, rig: Option<Rig>,
    material: Option<ExportMaterial>,
}
impl GltfObject {
    fn new(doc: &Document, r: Ref, roots: &[Ref], name: &str, xf: Xform, size: Vec3, unit: f32,
           corners: &[Corner], color: [f32;3], alpha: f32, rig: Option<Rig>) -> Result<Self,String> {
        if !finite_xf(xf) || !(xf.pos * unit).is_finite() || !Quat::from_mat3(&xf.rot).normalize().is_finite() { return Err("Invalid transform".into()); }
        let parents = export_parents(doc,r,roots);
        if let Some(rig) = &rig {
            let bones = &rig.base.skin.bones;
            if rig.palette.len() != bones.len() || !rig.scale.is_finite() || !rig.palette.iter().all(|m| finite_xf(*m)) {
                return Err("Invalid skin palette".into());
            }
            for (i,b) in bones.iter().enumerate() {
                if !(b.pos * rig.scale * unit).is_finite() || !b.rot.is_finite() || !Quat::from_mat3(&b.rot).normalize().is_finite() || b.parent.is_some_and(|p| p >= bones.len() || p == i) {
                    return Err("Invalid bone transform or parent".into());
                }
                let mut cursor=b.parent;
                let mut steps=0;
                while let Some(p)=cursor {
                    if p>=bones.len() || steps>=bones.len() { return Err("Cyclic bone hierarchy".into()); }
                    cursor=bones[p].parent; steps+=1;
                }
            }
        }
        let mut vertices=Vec::with_capacity(corners.len()); let mut source=Vec::with_capacity(corners.len());
        for (i,t) in corners.chunks_exact(3).enumerate() {
            let mut v=[t[0],t[1],t[2]];
            for c in &mut v {
                c.p *= size * unit;
                // For skins the renderer starts with normals in mesh space.
                c.n = if let Some(rig)=&rig { (c.n / rig.base.extent).normalize_or_zero() }
                      else { (c.n / size).normalize_or_zero() };
                if !c.p.is_finite() || !c.n.is_finite() || !c.uv.is_finite() { return Err("Non-finite geometry".into()); }
            }
            let face=(v[1].p-v[0].p).cross(v[2].p-v[0].p).normalize_or_zero();
            if face==Vec3::ZERO {continue;}
            for c in &mut v { if c.n==Vec3::ZERO {c.n=face;} }
            let order=if face.dot(v[0].n+v[1].n+v[2].n)<0.0 {[0,2,1]}else{[0,1,2]};
            for j in order {vertices.push(v[j]);source.push(i*3+j);}
        }
        if vertices.is_empty(){return Err("No non-degenerate triangles".into());}
        Ok(Self {name:name.into(),parents,xf,unit,vertices,source,color,alpha,rig,material:None})
    }
}
// Motor6D links rigid BaseParts, not weighted mesh vertices. Build one tree
// and one skin per connected component, without changing the live document.
struct MotorJoint {
    part: Ref,
    name: String,
    motor: Option<String>,
    parent: Option<usize>,
    rest_part: Xform,
    current_part: Xform,
    bind: Xform,
    current: Xform,
}
struct MotorRig {
    joints: Vec<MotorJoint>,
    parents: Vec<(Ref, String)>,
    skin: Option<usize>,
}
#[derive(Clone)]
struct MotorEdge { p0: Ref, p1: Ref, c0: Xform, c1: Xform, name: String }

fn motor_frame_ok(x: Xform, unit: f32) -> bool {
    finite_xf(x) && (x.pos * unit).is_finite() && x.rot.determinant() > 1e-6
        && Quat::from_mat3(&x.rot).normalize().is_finite()
}

fn export_parents(doc: &Document, r: Ref, roots: &[Ref]) -> Vec<(Ref, String)> {
    let mut parents = Vec::new();
    let mut cursor = r;
    while !roots.contains(&cursor) {
        let Some(inst) = doc.dom.get_by_ref(cursor) else { break; };
        let parent = inst.parent();
        let Some(p) = doc.dom.get_by_ref(parent) else { break; };
        if parent == cursor { break; }
        parents.push((parent, p.name.clone()));
        cursor = parent;
    }
    parents.reverse();
    parents
}

fn motor_rigs(doc: &Document, roots: &[Ref], unit: f32)
    -> (Vec<MotorRig>, HashMap<Ref, (usize, usize)>, Vec<String>) {
    use std::collections::VecDeque;
    let mut parts = HashSet::new();
    let mut visited = HashSet::new();
    let mut stack = roots.to_vec();
    while let Some(r) = stack.pop() {
        if !visited.insert(r) { continue; }
        let Some(i) = doc.dom.get_by_ref(r) else { continue; };
        if doc::is_a(&i.class, "BasePart") { parts.insert(r); }
        stack.extend(i.children().iter().copied());
    }
    let mut rigs = Vec::new();
    let mut membership = HashMap::new();
    let mut notes = Vec::new();
    if parts.len() < 2 { return (rigs, membership, notes); }
    let mut edges = Vec::<MotorEdge>::new();
    let mut adjacent = HashMap::<Ref, Vec<usize>>::new();
    let mut incoming = HashMap::<Ref, Vec<usize>>::new();
    let mut outgoing = HashMap::<Ref, Vec<usize>>::new();
    // Some plugins parent Motor6Ds outside their two parts. Scan the DOM once,
    // but never pull unselected geometry into the exported skeleton.
    for i in doc.dom.descendants_of(doc.dom.root_ref()) {
        if i.class != "Motor6D" || !rustudio_core::body::joint_enabled(doc, i.referent()) { continue; }
        let Some((p0,p1,c0,c1)) = rustudio_core::body::joint_frames_for(doc, i) else { continue; };
        if !parts.contains(&p0) || !parts.contains(&p1) { continue; }
        let k = edges.len();
        edges.push(MotorEdge { p0,p1,c0,c1,name:i.name.clone() });
        adjacent.entry(p0).or_default().push(k);
        adjacent.entry(p1).or_default().push(k);
        incoming.entry(p1).or_default().push(k);
        outgoing.entry(p0).or_default().push(k);
    }
    let mut seen = HashSet::new();
    for edge in &edges {
        if !seen.insert(edge.p0) { continue; }
        let mut component = vec![edge.p0];
        let mut q = VecDeque::from([edge.p0]);
        while let Some(p) = q.pop_front() {
            for &k in &adjacent[&p] {
                let e = &edges[k];
                let other = if e.p0 == p { e.p1 } else { e.p0 };
                if seen.insert(other) { component.push(other); q.push_back(other); }
            }
        }
        let label = doc.dom.get_by_ref(edge.p0).map(|i| i.name.as_str()).unwrap_or("Motor6D rig");
        let make = (|| -> Result<MotorRig, &'static str> {
            if component.len() > 65536 { return Err("too many joints"); }
            if component.iter().any(|p| incoming.get(p).is_some_and(|v| v.len() > 1)) {
                return Err("multiple incoming Motor6Ds");
            }
            let candidates: Vec<_> = component.iter().copied().filter(|p| !incoming.contains_key(p)).collect();
            if candidates.len() != 1 { return Err("cyclic or ambiguous Motor6D graph"); }
            let root = candidates[0];
            let frame = |p| doc::xform_of(doc, p).filter(|x| motor_frame_ok(*x, unit)).ok_or("invalid part CFrame");
            let name = |p| doc.dom.get_by_ref(p).map(|i| i.name.clone()).ok_or("missing part");
            let root_frame = frame(root)?;
            let mut joints = vec![MotorJoint { part:root, name:name(root)?, motor:None, parent:None,
                rest_part:root_frame, current_part:root_frame, bind:root_frame, current:root_frame }];
            let mut cursor = 0;
            while cursor < joints.len() {
                let p = joints[cursor].part;
                let rest = joints[cursor].rest_part;
                if let Some(children) = outgoing.get(&p) {
                    for &k in children {
                        let e = &edges[k];
                        if !motor_frame_ok(e.c0,unit) || !motor_frame_ok(e.c1,unit) { return Err("invalid C0/C1"); }
                        let c0 = e.c0.orthonormalized();
                        let c1 = e.c1.orthonormalized();
                        // At rest: Part1 = Part0 * C0 * inverse(C1).
                        // Current pose uses the document's actual part frames;
                        // applying Transform again would double the pose.
                        let bind = compose(rest,c0);
                        let rest_part = compose(bind,c1.inverse());
                        let current_part = frame(e.p1)?;
                        let current = compose(current_part,c1);
                        if ![bind, rest_part, current].into_iter().all(|x|motor_frame_ok(x,unit)) {
                            return Err("invalid joint frame");
                        }
                        if joints.len() >= component.len() { return Err("cyclic Motor6D graph"); }
                        joints.push(MotorJoint { part:e.p1, name:name(e.p1)?, motor:Some(e.name.clone()), parent:Some(cursor),
                            rest_part,current_part,bind,current });
                    }
                }
                cursor += 1;
            }
            if joints.len() != component.len() { return Err("incomplete Motor6D tree"); }
            let mut parents = export_parents(doc,root,roots);
            for j in &joints[1..] {
                let other = export_parents(doc,j.part,roots);
                let common = parents.iter().zip(&other).take_while(|(a,b)|a.0==b.0).count();
                parents.truncate(common);
            }
            Ok(MotorRig { joints, parents, skin:None })
        })();
        match make {
            Ok(rig) => {
                let k = rigs.len();
                for (i,j) in rig.joints.iter().enumerate() { membership.insert(j.part,(k,i)); }
                rigs.push(rig);
            }
            Err(e) => notes.push(format!("{label}: {e}; Motor6D component exported without rigid skin")),
        }
    }
    (rigs,membership,notes)
}

#[derive(Default)]
struct GltfScene { writer: GltfWriter, warnings: Vec<String>, notes: Vec<String> }
#[derive(Default)]
struct GltfWriter {
    bin: Vec<u8>, views: Vec<Value>, accessors: Vec<Value>, nodes: Vec<Value>,
    meshes: Vec<Value>, materials: Vec<Value>, skins: Vec<Value>, roots: Vec<usize>,
    // Cache the node and its world-space pivot (studs) once per group.
    groups: HashMap<Ref,(usize,Xform)>,
    motor_rigs: Vec<MotorRig>,
    motor_membership: HashMap<Ref,(usize,usize)>,
    images: Vec<Value>, textures: Vec<Value>, image_ids: HashMap<String,usize>,
    material_notes: Vec<String>, emissive_strength: bool,
}
impl GltfWriter {
    fn image_texture(&mut self,img:&ExportImage)->Option<usize>{
        if let Some(&i)=self.image_ids.get(&img.key){return Some(i);}
        let bytes=match image_png(&img.rgba){Ok(b)=>b,Err(e)=>{eprintln!("[glTF export] {e}");self.material_notes.push(e);return None;}};
        while self.bin.len()%4!=0{self.bin.push(0);}
        let view=self.views.len();self.views.push(json!({"buffer":0,"byteOffset":self.bin.len(),"byteLength":bytes.len()}));self.bin.extend(bytes);
        let source=self.images.len();self.images.push(json!({"bufferView":view,"mimeType":"image/png"}));
        let i=self.textures.len();self.textures.push(json!({"source":source}));self.image_ids.insert(img.key.clone(),i);Some(i)
    }
    fn material(&mut self,name:&str,m:&ExportMaterial)->usize {
        let [r,g,b]=m.color.map(srgb_linear);
        let mut value=json!({"name":name,"pbrMetallicRoughness":{"baseColorFactor":[r,g,b,m.alpha],"metallicFactor":m.metallic,"roughnessFactor":m.roughness},"alphaMode":if m.alpha<1.0||m.texture_alpha{"BLEND"}else{"OPAQUE"},"extras":{"robloxMaterial":m.name}});
        for (field,img) in [("baseColorTexture",&m.base),("metallicRoughnessTexture",&m.packed)] {if let Some(i)=img.as_ref().and_then(|img|self.image_texture(img)){value["pbrMetallicRoughness"][field]=json!({"index":i});}}
        if let Some(i)=m.normal.as_ref().and_then(|img|self.image_texture(img)){value["normalTexture"]=json!({"index":i});}
        if let Some(i)=m.emissive.as_ref().and_then(|img|self.image_texture(img)){value["emissiveTexture"]=json!({"index":i});}
        let strength=m.emission.into_iter().fold(1.0f32,f32::max);
        if m.emission.iter().any(|&v|v>0.0){value["emissiveFactor"]=json!(m.emission.map(|v|v/strength));if strength>1.0{value["extensions"]=json!({"KHR_materials_emissive_strength":{"emissiveStrength":strength}});self.emissive_strength=true;}}
        let i=self.materials.len();self.materials.push(value);i
    }
    fn accessor(&mut self, bytes: &[u8], component: u32, kind: &str, count: usize, target: Option<u32>, bounds: Option<([f32;3],[f32;3])>) -> usize {
        while self.bin.len()%4!=0 {self.bin.push(0);}
        let mut view=json!({"buffer":0,"byteOffset":self.bin.len(),"byteLength":bytes.len()});
        if let Some(t)=target {view["target"]=json!(t);}
        let v=self.views.len(); self.views.push(view); self.bin.extend_from_slice(bytes);
        let mut accessor=json!({"bufferView":v,"componentType":component,"count":count,"type":kind});
        if let Some((min,max))=bounds {accessor["min"]=json!(min);accessor["max"]=json!(max);}
        let a=self.accessors.len(); self.accessors.push(accessor);a
    }
    fn floats(&mut self, values: impl IntoIterator<Item=f32>, kind: &str, count:usize, target:Option<u32>, bounds:Option<([f32;3],[f32;3])>)->usize {
        // Write into the final buffer directly instead of allocating a second
        // full attribute buffer for every mesh.
        while self.bin.len()%4!=0{self.bin.push(0);}
        let offset=self.bin.len();
        self.bin.extend(values.into_iter().flat_map(f32::to_le_bytes));
        let mut view=json!({"buffer":0,"byteOffset":offset,"byteLength":self.bin.len()-offset});
        if let Some(t)=target{view["target"]=json!(t);}
        let v=self.views.len();self.views.push(view);
        let mut accessor=json!({"bufferView":v,"componentType":5126,"count":count,"type":kind});
        if let Some((min,max))=bounds{accessor["min"]=json!(min);accessor["max"]=json!(max);}
        let a=self.accessors.len();self.accessors.push(accessor);a
    }
    fn node(&mut self, value:Value)->usize {let i=self.nodes.len();self.nodes.push(value);i}
    fn attach(&mut self, parent:Option<usize>, child:usize) {
        if let Some(p)=parent {
            if self.nodes[p].get("children").is_none(){self.nodes[p]["children"]=json!([]);}
            self.nodes[p]["children"].as_array_mut().unwrap().push(json!(child));
        } else {self.roots.push(child);}
    }
    fn groups_for(&mut self, doc: &Document, parents: &[(Ref,String)], unit: f32) -> (Option<usize>, Xform) {
        let mut parent=None;
        let mut parent_world = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
        for (id,name) in parents {
            let (node, world) = if let Some(&cached) = self.groups.get(id) {
                cached
            } else {
                // Use exactly the Studio's Model pivot policy: PrimaryPart +
                // PivotOffset, explicit WorldPivotData, or descendant bounds.
                // Non-spatial containers inherit their parent's frame.
                let world = crate::part_drag::editor_model_pivot(doc, *id)
                    .filter(|p| finite_xf(*p) && (p.pos * unit).is_finite()
                        && p.rot.determinant() > 0.0)
                    .map(Xform::orthonormalized)
                    .unwrap_or(parent_world);
                let local = compose(parent_world.inverse(), world);
                let (translation, rotation) = trs(local, unit);
                let node = self.node(json!({"name":name,"translation":translation,"rotation":rotation}));
                self.attach(parent,node);
                self.groups.insert(*id,(node,world));
                (node,world)
            };
            parent=Some(node);
            parent_world=world;
        }
        (parent,parent_world)
    }
    fn motor_skin(&mut self, doc: &Document, k: usize, unit: f32) -> usize {
        if let Some(skin) = self.motor_rigs[k].skin { return skin; }
        let parents = self.motor_rigs[k].parents.clone();
        let (parent, parent_world) = self.groups_for(doc,&parents,unit);
        let name = format!("{}_Motor6D", self.motor_rigs[k].joints[0].name);
        let skeleton = self.node(json!({"name":name}));
        self.attach(parent,skeleton);
        // Bind vertices use world coordinates in meters. Inverse bind matrices
        // therefore map world bind coordinates directly to joint space.
        let matrices: Vec<_> = self.motor_rigs[k].joints.iter()
            .flat_map(|j|matrix(j.bind.inverse(),unit)).collect();
        let len = self.motor_rigs[k].joints.len();
        let ib = self.floats(matrices,"MAT4",len,None,None);
        let mut nodes = Vec::with_capacity(len);
        for i in 0..len {
            let j = &self.motor_rigs[k].joints[i];
            let parent_frame = j.parent.map(|p| self.motor_rigs[k].joints[p].current).unwrap_or(parent_world);
            let (translation,rotation) = trs(compose(parent_frame.inverse(),j.current),unit);
            let mut value = json!({"name":j.name,"translation":translation,"rotation":rotation});
            if let Some(motor) = &j.motor { value["extras"] = json!({"Motor6D":motor}); }
            let attach_to = j.parent.map(|p|nodes[p]).unwrap_or(skeleton);
            let node = self.node(value);
            self.attach(Some(attach_to),node);
            nodes.push(node);
        }
        let skin = self.skins.len();
        self.skins.push(json!({"name":name,"joints":nodes,"inverseBindMatrices":ib,"skeleton":skeleton}));
        self.motor_rigs[k].skin = Some(skin);
        skin
    }
    // The renderer already knows which BasePart drives each native mesh bone.
    // Reuse those Motor6D joints when the mapping is complete and unambiguous.
    // Different meshes may need different inverse binds even with shared joints.
    fn motor_native_binding(&self, doc: &Document, obj: &GltfObject, part: Ref, k: usize)
        -> Option<(Vec<usize>, Vec<Xform>)>
    {
        let rig = obj.rig.as_ref()?;
        let lookup = skin::lookup(doc, part, &rig.base);
        if lookup.bones.len() != rig.palette.len() { return None; }
        let mut used = HashSet::new();
        let mut joints = Vec::with_capacity(lookup.bones.len());
        let mut inverse_binds = Vec::with_capacity(lookup.bones.len());
        for (i, target) in lookup.bones.iter().enumerate() {
            let Some(skin::Target::Part(target)) = *target else { return None; };
            let &(component, j) = self.motor_membership.get(&target)?;
            if component != k || !used.insert(j) { return None; }
            let joint = &self.motor_rigs[k].joints[j];
            // Native palette maps mesh-local vertices to posed part space.
            // J * IBM = mesh_world * palette, with J the exported joint frame.
            let inverse_bind = compose(joint.current.inverse(), compose(obj.xf, rig.palette[i]));
            if !motor_frame_ok(inverse_bind, obj.unit) { return None; }
            joints.push(j);
            inverse_binds.push(inverse_bind);
        }
        (!joints.is_empty()).then_some((joints, inverse_binds))
    }
    fn object(&mut self, doc: &Document, mut obj:GltfObject, part:Option<Ref>) -> Option<String> {
        let motor = part.and_then(|p|self.motor_membership.get(&p).copied());
        let mut note = None;
        let mut rigid = None;
        let mut native_motor = None;
        if let Some((k,j)) = motor {
            if obj.rig.is_some() {
                native_motor = part.and_then(|p| self.motor_native_binding(doc, &obj, p, k))
                    .map(|(joints, inverse_binds)| (k, joints, inverse_binds));
                if native_motor.is_none() {
                    note = Some(format!("{}: native mesh skin preserved separately from Motor6D armature (no complete unique BasePart mapping)",obj.name));
                }
            } else {
                let joint = &self.motor_rigs[k].joints[j];
                // Preserve the rendered offset/scale, but move the vertices
                // from the current part frame into the Motor6D rest frame.
                let rest = compose(joint.rest_part,compose(joint.current_part.inverse(),obj.xf));
                if motor_frame_ok(rest,obj.unit) && obj.vertices.iter().all(|v|
                    (rest.rot*v.p+rest.pos*obj.unit).is_finite() && (rest.rot*v.n).is_finite()) {
                    for v in &mut obj.vertices {
                        v.p = rest.rot*v.p+rest.pos*obj.unit;
                        v.n = (rest.rot*v.n).normalize_or_zero();
                    }
                    rigid = Some((k,j));
                } else { note = Some(format!("{}: invalid Motor6D bind geometry; exported static",obj.name)); }
            }
        }
        let (parent,parent_world) = if rigid.is_some() || native_motor.is_some() {
            (None,Xform { pos:Vec3::ZERO, rot:glam::Mat3::IDENTITY })
        } else { self.groups_for(doc,&obj.parents,obj.unit) };
        // Part frames are already in world space in Roblox. glTF node TRS is
        // parent-local; rebasing avoids applying a Model's transform twice.
        let local_xf = compose(parent_world.inverse(), obj.xf);
        let mut index_accessor=None;
        if obj.rig.is_none() && obj.vertices.len() <= u32::MAX as usize {
            let mut ids=HashMap::<[u32;8],u32>::new();
            let mut unique=Vec::new();
            let mut indices=Vec::with_capacity(obj.vertices.len());
            for v in &obj.vertices {
                let key=[v.p.x,v.p.y,v.p.z,v.n.x,v.n.y,v.n.z,v.uv.x,v.uv.y].map(|x|if x==0.0{0}else{x.to_bits()});
                let id=*ids.entry(key).or_insert_with(||{let i=unique.len() as u32;unique.push(*v);i});
                indices.push(id);
            }
            if unique.len().saturating_mul(32).saturating_add(indices.len().saturating_mul(4)) < obj.vertices.len().saturating_mul(32) {
                let bytes:Vec<u8>=indices.iter().flat_map(|&i|i.to_le_bytes()).collect();
                index_accessor=Some(self.accessor(&bytes,5125,"SCALAR",indices.len(),Some(34963),None));
                obj.vertices=unique;
            }
        }
        let count=obj.vertices.len();
        let (min,max)=obj.vertices.iter().fold((Vec3::splat(f32::INFINITY),Vec3::splat(f32::NEG_INFINITY)),|(min,max),v|(min.min(v.p),max.max(v.p)));
        let p=self.floats(obj.vertices.iter().flat_map(|v|v.p.to_array()),"VEC3",count,Some(34962),Some((min.to_array(),max.to_array())));
        let n=self.floats(obj.vertices.iter().flat_map(|v|v.n.to_array()),"VEC3",count,Some(34962),None);
        let uv=self.floats(obj.vertices.iter().flat_map(|v|v.uv.to_array()),"VEC2",count,Some(34962),None);
        let mut attrs=json!({"POSITION":p,"NORMAL":n,"TEXCOORD_0":uv});
        let skin_idx=if let Some((k,j))=rigid {
            let skin=self.motor_skin(doc,k,obj.unit);
            let joint=j as u16;
            let ids:Vec<u8>=(0..count).flat_map(|_|[joint,0,0,0].into_iter().flat_map(u16::to_le_bytes)).collect();
            let ja=self.accessor(&ids,5123,"VEC4",count,Some(34962),None);
            let wa=self.floats((0..count).flat_map(|_|[1.0,0.0,0.0,0.0]),"VEC4",count,Some(34962),None);
            attrs["JOINTS_0"]=json!(ja);attrs["WEIGHTS_0"]=json!(wa);Some(skin)
        }else if let Some(rig)=&obj.rig {
            let base=&rig.base;
            let (joints, ib, skeleton) = if let Some((k, slots, inverse_binds)) = native_motor {
                let shared = self.motor_skin(doc,k,obj.unit);
                let shared_joints = self.skins[shared]["joints"].as_array().expect("Motor6D joint array");
                let joints: Vec<usize> = slots.iter().map(|&i| shared_joints[i].as_u64().expect("Motor6D joint index") as usize).collect();
                let skeleton = self.skins[shared]["skeleton"].as_u64().expect("Motor6D skeleton index") as usize;
                let ib = self.floats(inverse_binds.iter().flat_map(|b|matrix(*b,obj.unit)),"MAT4",joints.len(),None,None);
                (joints, ib, skeleton)
            } else {
            let bind:Vec<Xform>=base.skin.bones.iter().map(|b|Xform{pos:(b.pos-base.center)*rig.scale,rot:b.rot}).collect();
            let now:Vec<Xform>=bind.iter().zip(&rig.palette).map(|(&b,&pal)|compose(pal,b)).collect();
            // Inverse bind transforms map part-local vertices to joint-local
            // space. Joint globals include the original part transform.
            let ib=self.floats(bind.iter().flat_map(|b|matrix(b.inverse(),obj.unit)),"MAT4",bind.len(),None,None);
            let (translation,rotation)=trs(local_xf,obj.unit);
            let skeleton=self.node(json!({"name":format!("{}_Skeleton",obj.name),"translation":translation,"rotation":rotation}));
            self.attach(parent,skeleton);
            let mut joints=Vec::new();
            for (i,b) in base.skin.bones.iter().enumerate(){
                let frame=if let Some(p)=b.parent {compose(now[p].inverse(),now[i])}else{now[i]};
                let (translation,rotation)=trs(frame,obj.unit);
                joints.push(self.node(json!({"name":b.name,"translation":translation,"rotation":rotation})));
            }
            for (i,b) in base.skin.bones.iter().enumerate(){self.attach(Some(b.parent.map(|p|joints[p]).unwrap_or(skeleton)),joints[i]);}
            (joints, ib, skeleton)
            };
            let ids:Vec<u8>=obj.source.iter().flat_map(|&c|{
                let mut ids=base.skin.corner_bones[c];
                for (id,&w) in ids.iter_mut().zip(&base.skin.corner_weights[c]){if w==0.0{*id=0;}}
                ids.into_iter().flat_map(u16::to_le_bytes)
            }).collect();
            let ja=self.accessor(&ids,5123,"VEC4",count,Some(34962),None);
            let wa=self.floats(obj.source.iter().flat_map(|&c|{let w=base.skin.corner_weights[c];let sum=w.iter().sum::<f32>();w.map(|v|v/sum)}),"VEC4",count,Some(34962),None);
            attrs["JOINTS_0"]=json!(ja);attrs["WEIGHTS_0"]=json!(wa);
            let i=self.skins.len();self.skins.push(json!({"joints":joints,"inverseBindMatrices":ib,"skeleton":skeleton}));Some(i)
        }else{None};
        let material=obj.material.take().unwrap_or(ExportMaterial{color:obj.color,alpha:obj.alpha,..Default::default()});
        let mat=self.material(&obj.name,&material);
        let mut primitive=json!({"attributes":attrs,"material":mat,"mode":4});
        if let Some(i)=index_accessor{primitive["indices"]=json!(i);}
        let mesh=self.meshes.len();self.meshes.push(json!({"name":obj.name,"primitives":[primitive]}));
        let node=if let Some(s)=skin_idx{json!({"name":obj.name,"mesh":mesh,"skin":s})}else{
            let (translation,rotation)=trs(local_xf,obj.unit);json!({"name":obj.name,"mesh":mesh,"translation":translation,"rotation":rotation})
        };
        let i=self.node(node);
        // A skinned mesh ignores its own world transform in glTF. Rigid
        // skins use world-space bind vertices, so keep their mesh nodes at
        // scene root; the armature retains the Model's original hierarchy.
        self.attach(if rigid.is_some(){None}else{parent},i);
        note
    }
    fn finish(self, warnings:Vec<String>, mut notes:Vec<String>, embedded:bool)->(Value,Vec<u8>){
        notes.extend(self.material_notes);
        let mut buffer=json!({"byteLength":self.bin.len()});
        if embedded{buffer["uri"]=json!(format!("data:application/octet-stream;base64,{}",base64_data(&self.bin)));}
        let mut out=json!({"asset":{"version":"2.0","generator":"RusTudio"},"scene":0,"scenes":[{"nodes":self.roots}],"nodes":self.nodes,"meshes":self.meshes,"materials":self.materials,"accessors":self.accessors,"bufferViews":self.views,"buffers":[buffer],"extras":{"skippedObjects":warnings,"notes":notes}});
        if !self.skins.is_empty(){out["skins"]=json!(self.skins);}
        if !self.images.is_empty(){out["images"]=json!(self.images);out["textures"]=json!(self.textures);}
        if self.emissive_strength{out["extensionsUsed"]=json!(["KHR_materials_emissive_strength"]);}
        (out,self.bin)
    }
}
fn base64_data(bytes:&[u8])->String {
    const ALPHABET:&[u8;64]=b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out=String::with_capacity(bytes.len().div_ceil(3).saturating_mul(4));
    for c in bytes.chunks(3){
        let a=c[0] as usize;let b=c.get(1).copied().unwrap_or(0) as usize;let d=c.get(2).copied().unwrap_or(0) as usize;
        for i in [a>>2,((a&3)<<4)|(b>>4)]{out.push(ALPHABET[i] as char);}
        out.push(if c.len()>1{ALPHABET[((b&15)<<2)|(d>>6)] as char}else{'='});
        out.push(if c.len()>2{ALPHABET[d&63] as char}else{'='});
    }out
}
fn glb_lengths(json:usize,bin:usize)->Result<(u32,u32,u32),String>{
    let align=|n:usize|n.checked_add(3).map(|v|v&!3).and_then(|v|u32::try_from(v).ok()).ok_or_else(||"GLB chunk exceeds 4 GiB".to_string());
    let j=align(json)?;let b=align(bin)?;
    let total=28u32.checked_add(j).and_then(|v|v.checked_add(b)).ok_or("GLB exceeds 4 GiB")?;
    Ok((j,b,total))
}
fn write_glb(out:&mut impl std::io::Write,json:&[u8],bin:&[u8],lengths:(u32,u32,u32))->std::io::Result<()>{
    let (j,b,total)=lengths;
    out.write_all(b"glTF")?;out.write_all(&2u32.to_le_bytes())?;out.write_all(&total.to_le_bytes())?;
    out.write_all(&j.to_le_bytes())?;out.write_all(b"JSON")?;out.write_all(json)?;
    out.write_all(&[b' ';3][..j as usize-json.len()])?;
    out.write_all(&b.to_le_bytes())?;out.write_all(b"BIN\0")?;out.write_all(bin)?;
    out.write_all(&[0;3][..b as usize-bin.len()])
}
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn glb_bytes(json:Vec<u8>,bin:Vec<u8>)->Result<Vec<u8>,String>{
    let lengths=glb_lengths(json.len(),bin.len())?;
    let mut out=Vec::with_capacity(lengths.2 as usize);
    write_glb(&mut out,&json,&bin,lengths).map_err(|e|e.to_string())?;
    Ok(out)
}
#[cfg(not(target_arch = "wasm32"))]
impl MeshExporter for GltfExporter {
    fn export(&self,doc:&Document,roots:&[Ref],path:&Path)->Result<ExportReport,String>{
        let path=output_path(path,"gltf",&["gltf","glb"])?;
        ensure_parent_dir(&path)?;
        let binary=path.extension().is_some_and(|e|e.eq_ignore_ascii_case("glb"));
        if !binary && !path.extension().is_some_and(|e|e.eq_ignore_ascii_case("gltf")){return Err("Choose a .gltf or .glb filename".into());}
        let mut scene=GltfScene::default();
        let (_,_,count,skipped)=build(doc,roots,self.meters_per_stud,"",Some(&mut scene))?;
        progress::check()?;
        progress::phase("Packaging", "Preparing glTF buffers");
        let (json,bin)=scene.writer.finish(scene.warnings,scene.notes,!binary);
        progress::check()?;
        if binary {
            let json=serde_json::to_vec(&json).map_err(|e|e.to_string())?;
            let lengths=glb_lengths(json.len(),bin.len())?;
            write_atomic_with(&path,Some(lengths.2 as usize),|f|write_glb(f,&json,&bin,lengths))?;
        }else{
            // finish() already embedded the BIN as Base64. Release it before
            // serializing JSON, and serialize directly into the temp file.
            drop(bin);
            write_atomic_with(&path,None,|f|{
                let mut out=std::io::BufWriter::new(f);
                serde_json::to_writer(&mut out,&json).map_err(std::io::Error::other)?;
                out.flush()
            })?;
        }
        Ok(ExportReport{count,skipped,path})
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

// Self-contained stored (method 0) ZIP archive writer with IEEE CRC-32.
// Works identically on native and wasm32 with zero external dependencies.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn write_stored_zip(entries: &[(String, &[u8])]) -> Result<Vec<u8>, String> {
    let entry_count = u16::try_from(entries.len())
        .map_err(|_| "ZIP archive exceeds 65535 entries".to_string())?;
    let approx: usize = entries
        .iter()
        .map(|(name, data)| 30 + 46 + name.len() * 2 + data.len())
        .sum::<usize>()
        + 22;
    if approx > u32::MAX as usize { return Err("ZIP archive exceeds 4 GiB limit".into()); }
    let mut out = Vec::new();
    out.try_reserve_exact(approx).map_err(|_| "Not enough memory for ZIP archive".to_string())?;
    let mut central = Vec::new();
    const DOS_TIME: u16 = 0;
    const DOS_DATE: u16 = 0x0021; // 1980-01-01
    const UTF8_FLAG: u16 = 0x0800;
    const UNIX_FILE_ATTR: u32 = 0o100644 << 16;

    for (name, data) in entries {
        progress::check()?;
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| format!("ZIP entry filename too long: {name}"))?;
        let data_len = u32::try_from(data.len())
            .map_err(|_| format!("ZIP entry exceeds 4 GiB: {name}"))?;
        let local_offset = u32::try_from(out.len())
            .map_err(|_| "ZIP archive exceeds 4 GiB limit".to_string())?;
        let crc = crc32(data);

        // Local file header (30 bytes + filename + data)
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        out.extend_from_slice(&UTF8_FLAG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // compression: STORE
        out.extend_from_slice(&DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra field length
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory file header (46 bytes + filename)
        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&((3u16 << 8) | 20u16).to_le_bytes()); // Unix + 2.0
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        central.extend_from_slice(&UTF8_FLAG.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // compression: STORE
        central.extend_from_slice(&DOS_TIME.to_le_bytes());
        central.extend_from_slice(&DOS_DATE.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&data_len.to_le_bytes());
        central.extend_from_slice(&data_len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra field length
        central.extend_from_slice(&0u16.to_le_bytes()); // comment length
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&UNIX_FILE_ATTR.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| "ZIP archive exceeds 4 GiB limit".to_string())?;
    let cd_size = u32::try_from(central.len())
        .map_err(|_| "ZIP central directory exceeds 4 GiB limit".to_string())?;
    out.extend_from_slice(&central);

    // End of central directory record (22 bytes)
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes()); // this disk
    out.extend_from_slice(&0u16.to_le_bytes()); // central dir start disk
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length
    Ok(out)
}

/// Export `selection` into a self-contained binary glTF 2.0 (`.glb`) in memory.
///
/// Works on both native and `wasm32` targets with zero disk I/O.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn export_selection_glb_bytes(
    doc: &Document,
    selection: &[Ref],
    base_name: &str,
) -> Result<(String, Vec<u8>), String> {
    if selection.is_empty() {
        return Err("No objects selected for export".into());
    }
    let stem = sanitized_base_name(base_name);
    let mut scene = GltfScene::default();
    let _ = build(doc, selection, DEFAULT_METERS_PER_STUD, "", Some(&mut scene))?;
    progress::check()?;
    progress::phase("Packaging", "Preparing glTF buffers");
    let (json, bin) = scene.writer.finish(scene.warnings, scene.notes, false);
    progress::check()?;
    let json_bytes = serde_json::to_vec(&json).map_err(|e| e.to_string())?;
    let bytes = glb_bytes(json_bytes, bin)?;
    Ok((format!("{stem}.glb"), bytes))
}

/// Export `selection` into a single `.zip` archive in memory containing
/// `<base_name>.obj`, `<base_name>.mtl`, and any resolved texture PNGs.
///
/// Works on both native and `wasm32` targets with zero disk I/O.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn export_selection_obj_zip_bytes(
    doc: &Document,
    selection: &[Ref],
    base_name: &str,
) -> Result<(String, Vec<u8>), String> {
    if selection.is_empty() {
        return Err("No objects selected for export".into());
    }
    let stem = sanitized_base_name(base_name);
    let obj_name = format!("{stem}.obj");
    let mtl_name = format!("{stem}.mtl");
    let mut images = ObjImages {
        folder: format!("{stem}_textures"),
        ..Default::default()
    };
    let (obj, mtl, _, _) = build_with_images(
        doc,
        selection,
        DEFAULT_METERS_PER_STUD,
        &mtl_name,
        None,
        Some(&mut images),
    )?;
    progress::check()?;
    progress::phase("Packaging", "Building OBJ ZIP archive");
    let mut entries: Vec<(String, &[u8])> = Vec::with_capacity(2 + images.files.len());
    entries.push((obj_name, obj.as_bytes()));
    entries.push((mtl_name, mtl.as_bytes()));
    for (i, data) in images.files.iter().enumerate() {
        entries.push((format!("{}/tex_{i}.png", images.folder), data.as_slice()));
    }
    let bytes = write_stored_zip(&entries)?;
    Ok((format!("{stem}.zip"), bytes))
}
#[cfg(test)]
mod gltf_tests {
    use super::*;
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn export_progress_cancelled_write_keeps_original_and_removes_temp() {
        use std::sync::atomic::AtomicBool;
        let dir = std::env::temp_dir().join(format!("rustudio-export-cancel-{}",unique_suffix()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("model.glb");
        fs::write(&path,b"original").unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        progress::with_test_reporter(cancel.clone(), || {
            let result = write_atomic_with(&path,Some(100_000),|out|{
                out.write_all(b"partial output")?;
                cancel.store(true,Ordering::Relaxed);
                out.write_all(b"must not be written")
            });
            assert!(result.is_err());
        });
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(&dir).unwrap().count(),1);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test] fn base64_padding(){assert_eq!(base64_data(b""),"");assert_eq!(base64_data(b"f"),"Zg==");assert_eq!(base64_data(b"fo"),"Zm8=");assert_eq!(base64_data(b"foo"),"Zm9v");}
    #[test] fn glb_header_and_alignment(){let b=glb_bytes(b"{}".to_vec(),vec![1,2,3]).unwrap();assert_eq!(&b[..4],b"glTF");assert_eq!(u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize,b.len());assert_eq!(&b[16..20],b"JSON");assert_eq!(&b[28..32],b"BIN\0");assert_eq!(b.len()%4,0);}
    #[test] fn skin_bind_identity(){let x=Xform{pos:Vec3::new(1.0,2.0,3.0),rot:glam::Mat3::IDENTITY};let m=Mat4::from_cols_array(&matrix(x,0.28))*Mat4::from_cols_array(&matrix(x.inverse(),0.28));assert!(m.abs_diff_eq(Mat4::IDENTITY,1e-5));}
    #[test] fn motor_native_inverse_bind_preserves_weighted_pose() {
        let frame = |p, a| Xform { pos:p, rot:glam::Mat3::from_rotation_z(a) };
        let mesh = frame(Vec3::new(3.0,-2.0,5.0),0.3);
        let palette = frame(Vec3::new(-1.0,4.0,2.0),-0.8);
        let joint = frame(Vec3::new(7.0,2.0,-4.0),1.2);
        let ib = compose(joint.inverse(),compose(mesh,palette));
        let unit = 0.28;
        let m = |x| Mat4::from_cols_array(&matrix(x,unit));
        assert!((m(joint)*m(ib)).abs_diff_eq(m(mesh)*m(palette),1e-5));
    }
    #[test] fn static_triangle_document(){
        let mut w=GltfWriter::default();
        let _ = w.object(&Document::empty(), GltfObject{name:"Triangle".into(),parents:vec![],xf:Xform{pos:Vec3::Y,rot:glam::Mat3::IDENTITY},unit:0.28,
            vertices:[Vec3::ZERO,Vec3::X,Vec3::Y].into_iter().map(|p|Corner{p,n:Vec3::Z,uv:Vec2::ZERO}).collect(),source:vec![0,1,2],color:[1.0;3],alpha:1.0,rig:None,material:None},None);
        let (j,b)=w.finish(vec![],vec![],true);
        assert_eq!(j["asset"]["version"],json!("2.0"));
        assert_eq!(j["accessors"][0]["count"],json!(3));
        assert_eq!(j["buffers"][0]["byteLength"],json!(b.len()));
        assert!(j["buffers"][0]["uri"].as_str().unwrap().starts_with("data:application/octet-stream;base64,"));
        assert_eq!(j["scenes"][0]["nodes"],json!([0]));
    }
    #[test] fn accessor_alignment(){let mut w=GltfWriter::default();w.accessor(&[1,2],5123,"SCALAR",1,None,None);let a=w.floats([1.0,2.0,3.0],"VEC3",1,Some(34962),Some(([1.0,2.0,3.0],[1.0,2.0,3.0])));assert_eq!(a,1);assert_eq!(w.views[1]["byteOffset"],json!(4));}
}

#[cfg(test)]
mod export_integration_tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, types::{CFrame, Vector3}};

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn export_nested_model_to_all_formats() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let root = doc.insert(parent, InstanceBuilder::new("Model").with_name("ExportRoot"));
        let nested = doc.insert(root, InstanceBuilder::new("Model").with_name("Nested"));
        let mut selection = vec![root, nested, root];
        for shape in 0..5 {
            let r = doc.insert(nested, doc::new_part(&format!("Primitive{shape}"), shape,
                Vec3::new(shape as f32 * 6.0, 0.0, 0.0), Vec3::splat(2.0), [200,100,50]));
            selection.push(r);
        }
        doc.insert(nested, InstanceBuilder::new("TrussPart").with_name("Truss")
            .with_property("Size", Vector3::new(2.0, 8.0, 2.0))
            .with_property("CFrame", CFrame::identity()));
        let mesh_id="rbxtemp://rustudio/export-fixture/triangle";
        assets::register_generated(mesh_id,b"v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 0 1\nvn 0 0 1\nf 1/1/1 2/2/1 3/3/1\n".to_vec());
        doc.insert(nested,InstanceBuilder::new("MeshPart").with_name("MeshTriangle")
            .with_property("MeshId",mesh_id.to_owned())
            .with_property("Size",Vector3::new(2.0,2.0,2.0))
            .with_property("CFrame",CFrame::identity()));
        doc.insert(nested,InstanceBuilder::new("MeshPart").with_name("MissingMesh")
            .with_property("MeshId","rbxtemp://rustudio/export-fixture/missing".to_owned())
            .with_property("Size",Vector3::new(2.0,2.0,2.0))
            .with_property("CFrame",CFrame::identity()));
        let fixture_dir = std::env::var_os("RUSTUDIO_EXPORT_TEST_DIR").map(PathBuf::from);
        let dir = fixture_dir.clone().unwrap_or_else(||std::env::temp_dir().join(format!("rustudio_export_test_{}",unique_suffix())));
        fs::create_dir_all(&dir).unwrap();
        let obj = ObjExporter{meters_per_stud:0.28}.export(&doc,&selection,&dir.join("Modelo de teste.obj")).unwrap();
        assert_eq!(obj.count,7); assert_eq!(obj.skipped,1);
        let text=fs::read_to_string(&obj.path).unwrap();
        assert_eq!(text.lines().filter(|l|l.starts_with("o ")).count(),7);
        assert!(text.lines().any(|l|l.starts_with("f ")));
        let mtl=text.lines().find_map(|l|l.strip_prefix("mtllib ")).unwrap();
        assert!(dir.join(mtl).is_file());
        let exporter=GltfExporter{meters_per_stud:0.28};
        let gltf=exporter.export(&doc,&selection,&dir.join("model.gltf")).unwrap();
        assert_eq!(gltf.count,7); assert_eq!(gltf.skipped,1);
        let json:Value=serde_json::from_slice(&fs::read(&gltf.path).unwrap()).unwrap();
        assert_eq!(json["meshes"].as_array().unwrap().len(),7);
        assert!(json["nodes"].as_array().unwrap().iter().any(|n|n["name"]=="Nested"));
        let glb=exporter.export(&doc,&selection,&dir.join("model.glb")).unwrap();
        assert_eq!(glb.count,7); assert_eq!(glb.skipped,1);
        let bytes=fs::read(&glb.path).unwrap();
        assert_eq!(&bytes[..4],b"glTF");
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize,bytes.len());
        let json_len=u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let json:Value=serde_json::from_slice(&bytes[20..20+json_len]).unwrap();
        assert_eq!(json["meshes"].as_array().unwrap().len(),7);
        assets::unregister_generated(mesh_id);
        if fixture_dir.is_none(){fs::remove_dir_all(dir).unwrap();}
    }

    // Read the serialized TRS back, rather than testing only the helper math.
    fn node_frame(node: &Value, unit: f32) -> Xform {
        let t: [f32;3] = serde_json::from_value(node["translation"].clone()).unwrap();
        let q: [f32;4] = serde_json::from_value(node["rotation"].clone()).unwrap();
        Xform { pos: Vec3::from_array(t) / unit,
            rot: glam::Mat3::from_quat(Quat::from_array(q)) }
    }

    fn assert_frame(actual: Xform, expected: Xform) {
        assert!(actual.pos.abs_diff_eq(expected.pos, 1e-4), "{actual:?} != {expected:?}");
        assert!(actual.rot.abs_diff_eq(expected.rot, 1e-5), "{actual:?} != {expected:?}");
    }

    #[test]
    fn gltf_model_pivots_preserve_nested_world_transforms() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let outer = Xform::from_orientation_deg(Vec3::new(35.0, 8.0, -20.0), Vec3::new(0.0, 37.0, 0.0));
        let inner = Xform::from_orientation_deg(Vec3::new(39.0, 12.0, -17.0), Vec3::new(15.0, -25.0, 30.0));
        let part_frame = Xform::from_orientation_deg(Vec3::new(41.0, 13.0, -15.0), Vec3::new(20.0, 60.0, -10.0));
        let offset = Xform::from_orientation_deg(Vec3::new(0.5, 1.0, -0.25), Vec3::new(0.0, 10.0, 0.0));
        let root = doc.insert(parent, InstanceBuilder::new("Model").with_name("OuterPivot")
            .with_property("WorldPivotData", Variant::OptionalCFrame(Some(outer.to_cframe()))));
        let nested = doc.insert(root, InstanceBuilder::new("Model").with_name("InnerPivot")
            .with_property("WorldPivotData", Variant::OptionalCFrame(Some(inner.to_cframe()))));
        let folder = doc.insert(nested, InstanceBuilder::new("Folder").with_name("Container"));
        let part = doc.insert(folder, InstanceBuilder::new("Part").with_name("PivotPart")
            .with_property("Size", Vector3::new(2.0, 4.0, 3.0))
            .with_property("CFrame", part_frame.to_cframe())
            .with_property("PivotOffset", offset.to_cframe()));
        doc.set_prop_live(nested, rbx_dom_weak::ustr("PrimaryPart"), Variant::Ref(part));
        let fallback = doc.insert(root, InstanceBuilder::new("Model").with_name("BoundsPivot"));
        let bounds_center = Vec3::new(50.0, 4.0, -10.0);
        doc.insert(fallback, doc::new_part("BoundsPart", 1, bounds_center, Vec3::splat(2.0), [200,100,50]));
        let unit = 0.28;
        let mut scene = GltfScene::default();
        let (_,_,count,skipped) = build(&doc,&[root],unit,"",Some(&mut scene)).unwrap();
        assert_eq!((count,skipped),(2,0));
        let (json,_) = scene.writer.finish(scene.warnings,scene.notes,false);
        let nodes = json["nodes"].as_array().unwrap();
        let find = |name: &str| nodes.iter().position(|n| n["name"] == name).unwrap();
        let root_i = find("OuterPivot"); let nested_i = find("InnerPivot");
        let folder_i = find("Container"); let part_i = find("PivotPart");
        let fallback_i = find("BoundsPivot");
        assert_eq!(json["scenes"][0]["nodes"],json!([root_i]));
        assert!(nodes[root_i]["children"].as_array().unwrap().contains(&json!(nested_i)));
        assert_eq!(nodes[nested_i]["children"],json!([folder_i]));
        assert_eq!(nodes[folder_i]["children"],json!([part_i]));
        let root_world = node_frame(&nodes[root_i],unit);
        let nested_world = compose(root_world,node_frame(&nodes[nested_i],unit));
        let folder_world = compose(nested_world,node_frame(&nodes[folder_i],unit));
        assert_frame(root_world,outer);
        assert_frame(nested_world,compose(part_frame,offset)); // PrimaryPart overrides WorldPivotData.
        assert_frame(folder_world,nested_world);
        assert_frame(compose(folder_world,node_frame(&nodes[part_i],unit)),part_frame);
        let fallback_world = compose(root_world,node_frame(&nodes[fallback_i],unit));
        assert_frame(fallback_world,Xform{pos:bounds_center,rot:glam::Mat3::IDENTITY});
    }

    #[test]
    fn gltf_model_pivot_keeps_skin_joint_world_frame() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let model_frame = Xform::from_orientation_deg(Vec3::new(9.0, 12.0, -8.0), Vec3::new(10.0, 30.0, 0.0));
        let part_frame = Xform::from_orientation_deg(Vec3::new(12.0, 16.0, -7.0), Vec3::new(0.0, 45.0, 15.0));
        let model = doc.insert(parent, InstanceBuilder::new("Model").with_name("SkinModel")
            .with_property("WorldPivotData", Variant::OptionalCFrame(Some(model_frame.to_cframe()))));
        let bone = Xform::from_orientation_deg(Vec3::new(0.0, 2.0, 0.0), Vec3::new(10.0, 0.0, 0.0));
        let identity = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
        let positions = vec![Vec3::ZERO, Vec3::X, Vec3::Y];
        let base = std::sync::Arc::new(skin::Base {
            positions: positions.clone(), normals: vec![Vec3::Z;3], uvs: vec![Vec2::ZERO;3],
            colors: vec![glam::Vec4::ONE;3], extent: Vec3::ONE, center: Vec3::ZERO,
            skin: mesh::Skin {
                bones: vec![mesh::SkinBone { name: "Joint".into(), parent: None, rot: bone.rot, pos: bone.pos }],
                corner_bones: vec![[0;4];3], corner_weights: vec![[1.0,0.0,0.0,0.0];3],
                corner_vertex: vec![0,1,2], vertex_bones: vec![], vertex_weights: vec![],
            }, firsts: vec![0,1,2], corner_unique: vec![0,1,2], facs: None, whole: true,
        });
        let unit = 0.28;
        let mut writer = GltfWriter::default();
        let _ = writer.object(&doc, GltfObject { name: "SkinMesh".into(), parents: vec![(model,"SkinModel".into())],
            xf: part_frame, unit, vertices: positions.into_iter().map(|p| Corner {p,n:Vec3::Z,uv:Vec2::ZERO}).collect(),
            source: vec![0,1,2], color:[1.0;3], alpha:1.0, material:None,
            rig: Some(Rig {base,palette:vec![identity],scale:Vec3::ONE}) },None);
        let (json,bin) = writer.finish(vec![],vec![],false);
        let nodes = json["nodes"].as_array().unwrap();
        let find = |name: &str| nodes.iter().position(|n| n["name"] == name).unwrap();
        let model_i = find("SkinModel"); let skel_i = find("SkinMesh_Skeleton");
        let joint_i = find("Joint"); let mesh_i = find("SkinMesh");
        assert!(nodes[model_i]["children"].as_array().unwrap().contains(&json!(skel_i)));
        assert!(nodes[model_i]["children"].as_array().unwrap().contains(&json!(mesh_i)));
        assert_eq!(nodes[skel_i]["children"],json!([joint_i]));
        let skeleton_world = compose(node_frame(&nodes[model_i],unit),node_frame(&nodes[skel_i],unit));
        assert_frame(skeleton_world,part_frame);
        let joint_world = compose(skeleton_world,node_frame(&nodes[joint_i],unit));
        assert_frame(joint_world,compose(part_frame,bone));
        // The joint global matrix times the unchanged inverse bind must still
        // map bind-pose vertices into the original part's world frame.
        let ib = json["skins"][0]["inverseBindMatrices"].as_u64().unwrap() as usize;
        let view = json["accessors"][ib]["bufferView"].as_u64().unwrap() as usize;
        let start = json["bufferViews"][view]["byteOffset"].as_u64().unwrap() as usize;
        let mut values = [0.0f32;16];
        for (v,b) in values.iter_mut().zip(bin[start..start+64].chunks_exact(4)) {
            *v = f32::from_le_bytes(b.try_into().unwrap());
        }
        let skin_world = Mat4::from_cols_array(&matrix(joint_world,unit)) * Mat4::from_cols_array(&values);
        assert!(skin_world.abs_diff_eq(Mat4::from_cols_array(&matrix(part_frame,unit)),1e-5));
    }

    #[test]
    fn obj_preserves_y_up_world_geometry() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let center = Vec3::new(1.0, 5.0, 2.0);
        let size = Vec3::new(2.0, 8.0, 3.0);
        let part = doc.insert(parent, doc::new_part("OrientationProbe", 1,
            center, size, [200, 100, 50]));
        let (obj, _, count, skipped) = build(&doc, &[part], 1.0, "probe.mtl", None).unwrap();
        assert_eq!((count, skipped), (1, 0));
        assert!(obj.starts_with("# RusTudio OBJ; Y-up; -Z-forward;"));
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for line in obj.lines().filter_map(|l| l.strip_prefix("v ")) {
            let mut fields = line.split_whitespace().map(|x| x.parse::<f32>().unwrap());
            let p = Vec3::new(fields.next().unwrap(), fields.next().unwrap(), fields.next().unwrap());
            lo = lo.min(p);
            hi = hi.max(p);
        }
        assert!((hi - lo).abs_diff_eq(size, 1e-5));
        assert!(((hi + lo) * 0.5).abs_diff_eq(center, 1e-5));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = std::env::var_os("RUSTUDIO_EXPORT_TEST_DIR") {
            let dir = PathBuf::from(dir);
            fs::create_dir_all(&dir).unwrap();
            ObjExporter { meters_per_stud: 1.0 }.export(&doc, &[part], &dir.join("orientation.obj")).unwrap();
            GltfExporter { meters_per_stud: 1.0 }.export(&doc, &[part], &dir.join("orientation.glb")).unwrap();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn atomic_write_preserves_existing_file_and_reports_invalid_directory() {
        let dir=std::env::temp_dir().join(format!("rustudio_export_io_{}",unique_suffix()));
        fs::create_dir(&dir).unwrap();
        let path=dir.join("modelo com espaço.glb");
        write_atomic(&path,b"old").unwrap();
        write_atomic(&path,b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(),b"new");
        assert!(write_atomic(&dir.join("absent/sub/file.glb"),b"bad").is_err());
        assert_eq!(fs::read(&path).unwrap(),b"new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(),1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn static_indexing_keeps_triangle_order() {
        let mut w=GltfWriter::default();
        let vertices=[Vec3::ZERO,Vec3::X,Vec3::Y,Vec3::ZERO,Vec3::Y,Vec3::NEG_X]
            .into_iter().map(|p|Corner{p,n:Vec3::Z,uv:Vec2::ZERO}).collect();
        let _ = w.object(&Document::empty(), GltfObject{name:"Quad".into(),parents:vec![],xf:Xform{pos:Vec3::ZERO,rot:glam::Mat3::IDENTITY},unit:1.0,
            vertices,source:(0..6).collect(),color:[1.0;3],alpha:1.0,rig:None,material:None},None);
        let prim=&w.meshes[0]["primitives"][0];
        let ia=prim["indices"].as_u64().unwrap() as usize;
        let pa=prim["attributes"]["POSITION"].as_u64().unwrap() as usize;
        assert_eq!(w.accessors[ia]["count"],json!(6));
        assert_eq!(w.accessors[pa]["count"],json!(4));
        let view=w.accessors[ia]["bufferView"].as_u64().unwrap() as usize;
        let off=w.views[view]["byteOffset"].as_u64().unwrap() as usize;
        let ids:Vec<_>=w.bin[off..off+24].chunks_exact(4).map(|b|u32::from_le_bytes(b.try_into().unwrap())).collect();
        assert_eq!(ids,vec![0,1,2,0,2,3]);
    }
    fn motor_part(doc: &mut Document, model: Ref, name: &str, frame: Xform) -> Ref {
        doc.insert(model, InstanceBuilder::new("Part").with_name(name)
            .with_property("Size", Vector3::new(2.0, 3.0, 1.0))
            .with_property("CFrame", frame.to_cframe()))
    }
    fn motor_joint(doc: &mut Document, parent: Ref, child: Ref, c0: Xform, c1: Xform, enabled: bool) -> Ref {
        doc.insert(parent, InstanceBuilder::new("Motor6D").with_name("TestJoint")
            .with_property("Part0", Variant::Ref(parent)).with_property("Part1", Variant::Ref(child))
            .with_property("C0", c0.to_cframe()).with_property("C1", c1.to_cframe())
            .with_property("Enabled", Variant::Bool(enabled)))
    }
    fn accessor_data<'a>(json: &Value, bin: &'a [u8], index: usize) -> &'a [u8] {
        let a = &json["accessors"][index];
        let v = &json["bufferViews"][a["bufferView"].as_u64().unwrap() as usize];
        let off = v["byteOffset"].as_u64().unwrap() as usize;
        let len = v["byteLength"].as_u64().unwrap() as usize;
        &bin[off..off+len]
    }
    fn read_floats(data: &[u8]) -> Vec<f32> {
        data.chunks_exact(4).map(|b|f32::from_le_bytes(b.try_into().unwrap())).collect()
    }
    #[test]
    fn motor6d_shared_skin_preserves_pose_and_joint_hierarchy() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let model_pivot = Xform::from_orientation_deg(Vec3::new(12.0,5.0,-7.0),Vec3::new(0.0,40.0,0.0));
        let model = doc.insert(parent,InstanceBuilder::new("Model").with_name("MotorRig")
            .with_property("WorldPivotData",Variant::OptionalCFrame(Some(model_pivot.to_cframe()))));
        let root_xf = Xform::from_orientation_deg(Vec3::new(14.0,6.0,-9.0),Vec3::new(10.0,30.0,15.0));
        let c0 = Xform::from_orientation_deg(Vec3::new(0.0,2.0,0.0),Vec3::new(5.0,15.0,0.0));
        let c1 = Xform::from_orientation_deg(Vec3::new(0.0,-1.0,0.25),Vec3::new(0.0,0.0,20.0));
        let pose = Xform::from_orientation_deg(Vec3::new(0.0,0.5,0.0),Vec3::new(35.0,0.0,20.0));
        let rest_child = compose(compose(root_xf,c0),c1.inverse());
        let child_xf = compose(compose(compose(root_xf,c0),pose),c1.inverse());
        let root = motor_part(&mut doc,model,"Torso",root_xf);
        let child = motor_part(&mut doc,model,"Arm",child_xf);
        motor_joint(&mut doc,root,child,c0,c1,true);
        let unit = 0.28;
        let mut scene = GltfScene::default();
        let (_,_,count,skipped) = build(&doc,&[model],unit,"",Some(&mut scene)).unwrap();
        assert_eq!((count,skipped),(2,0));
        assert!(scene.notes.is_empty(),"{:?}",scene.notes);
        let (j,b) = scene.writer.finish(scene.warnings,scene.notes,false);
        let nodes = j["nodes"].as_array().unwrap();
        let skins = j["skins"].as_array().unwrap();
        assert_eq!(skins.len(),1);
        let joints = skins[0]["joints"].as_array().unwrap();
        assert_eq!(joints.len(),2);
        let i0 = joints[0].as_u64().unwrap() as usize;
        let i1 = joints[1].as_u64().unwrap() as usize;
        assert_eq!(nodes[i0]["children"],json!([i1]));
        assert_eq!(nodes[i1]["extras"]["Motor6D"],"TestJoint");
        let m = nodes.iter().position(|n| n["name"]=="MotorRig").unwrap();
        assert_frame(node_frame(&nodes[m],unit),model_pivot);
        let world0 = compose(model_pivot,node_frame(&nodes[i0],unit));
        let world1 = compose(world0,node_frame(&nodes[i1],unit));
        assert_frame(world0,root_xf);
        assert_frame(world1,compose(child_xf,c1));
        let ib = read_floats(accessor_data(&j,&b,skins[0]["inverseBindMatrices"].as_u64().unwrap() as usize));
        let bind1 = Mat4::from_cols_array(&ib[16..32].try_into().unwrap());
        assert!(bind1.abs_diff_eq(Mat4::from_cols_array(&matrix(compose(rest_child,c1).inverse(),unit)),1e-5));
        let deform = Mat4::from_cols_array(&matrix(world1,unit))*bind1;
        let mesh_nodes: Vec<_> = nodes.iter().filter(|n|n.get("mesh").is_some()).collect();
        assert_eq!(mesh_nodes.len(),2);
        assert!(mesh_nodes.iter().all(|n|n["skin"]==json!(0)));
        let mesh_node = mesh_nodes.iter().find(|n|n["name"]=="Arm").unwrap();
        let prim = &j["meshes"][mesh_node["mesh"].as_u64().unwrap() as usize]["primitives"][0];
        let attrs = &prim["attributes"];
        let data = |key: &str| accessor_data(&j,&b,attrs[key].as_u64().unwrap() as usize);
        assert!(data("JOINTS_0").chunks_exact(8).all(|v|v==[1,0,0,0,0,0,0,0]));
        assert!(read_floats(data("WEIGHTS_0")).chunks_exact(4).all(|v|v==[1.0,0.0,0.0,0.0]));
        let positions = read_floats(data("POSITION"));
        // Every posed vertex must land on the original part, not at its rest pose.
        let inv = child_xf.inverse();
        for p in positions.chunks_exact(3) {
            let world = deform.transform_point3(Vec3::new(p[0],p[1],p[2]))/unit;
            let local = inv.apply(world).abs();
            assert!(local.abs_diff_eq(Vec3::new(1.0,1.5,0.5),2e-4),"{local:?}");
        }
        // The OBJ path is unchanged and still exports the current pose.
        let (_,_,count,skipped) = build(&doc,&[model],unit,"fixture.mtl",None).unwrap();
        assert_eq!((count,skipped),(2,0));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = std::env::var_os("RUSTUDIO_EXPORT_TEST_DIR") {
            let dir = PathBuf::from(dir); fs::create_dir_all(&dir).unwrap();
            let exporter = GltfExporter { meters_per_stud:unit };
            exporter.export(&doc,&[model],&dir.join("motor6d.glb")).unwrap();
            exporter.export(&doc,&[model],&dir.join("motor6d.gltf")).unwrap();
        }
    }
    #[test]
    fn motor6d_disabled_selection_and_cycles_are_safe() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let model = doc.insert(parent,InstanceBuilder::new("Model").with_name("InvalidRig"));
        let x = Xform { pos:Vec3::ZERO,rot:glam::Mat3::IDENTITY };
        let a = motor_part(&mut doc,model,"A",x);
        let b = motor_part(&mut doc,model,"B",x);
        let c = motor_part(&mut doc,model,"C",x);
        motor_joint(&mut doc,a,b,x,x,true);
        motor_joint(&mut doc,b,c,x,x,false);
        let (rigs,map,notes) = motor_rigs(&doc,&[model],1.0);
        assert_eq!(rigs.len(),1); assert_eq!(map.len(),2); assert!(!map.contains_key(&c)); assert!(notes.is_empty());
        assert!(motor_rigs(&doc,&[b,c],1.0).0.is_empty());
        motor_joint(&mut doc,b,a,x,x,true);
        let (rigs,map,notes) = motor_rigs(&doc,&[model],1.0);
        assert!(rigs.is_empty()); assert!(map.is_empty()); assert_eq!(notes.len(),1);
        let mut scene=GltfScene::default();
        let (_,_,count,skipped)=build(&doc,&[model],1.0,"",Some(&mut scene)).unwrap();
        assert_eq!((count,skipped),(3,0)); assert!(scene.writer.skins.is_empty());
    }

    #[test]
    fn motor6d_r6_and_r15_topologies_use_one_skin_each() {
        let r6 = [("HumanoidRootPart",usize::MAX),("Torso",0),("Head",1),
            ("Left Arm",1),("Right Arm",1),("Left Leg",1),("Right Leg",1)];
        let r15 = [("HumanoidRootPart",usize::MAX),("LowerTorso",0),("UpperTorso",1),("Head",2),
            ("LeftUpperArm",2),("LeftLowerArm",4),("LeftHand",5),("RightUpperArm",2),
            ("RightLowerArm",7),("RightHand",8),("LeftUpperLeg",1),("LeftLowerLeg",10),
            ("LeftFoot",11),("RightUpperLeg",1),("RightLowerLeg",13),("RightFoot",14)];
        for (label, topology) in [("R6",r6.as_slice()),("R15",r15.as_slice())] {
            let mut doc = Document::new_place();
            let parent = doc.default_parent();
            let model = doc.insert(parent,InstanceBuilder::new("Model").with_name(label));
            let identity = Xform { pos:Vec3::ZERO,rot:glam::Mat3::IDENTITY };
            let mut parts = Vec::new();
            let mut frames = Vec::<Xform>::new();
            for (i,&(name,p)) in topology.iter().enumerate() {
                let frame = if i==0 {identity} else {
                    compose(frames[p],Xform {pos:Vec3::new(i as f32*0.25,2.0,0.0),rot:glam::Mat3::IDENTITY})
                };
                let part = motor_part(&mut doc,model,name,frame);
                if i!=0 {
                    motor_joint(&mut doc,parts[p],part,compose(frames[p].inverse(),frame),identity,true);
                }
                frames.push(frame);parts.push(part);
            }
            let mut scene=GltfScene::default();
            let (_,_,count,skipped)=build(&doc,&[model],0.28,"",Some(&mut scene)).unwrap();
            assert_eq!((count,skipped),(topology.len(),0));
            assert_eq!(scene.writer.skins.len(),1);
            assert_eq!(scene.writer.skins[0]["joints"].as_array().unwrap().len(),topology.len());
            assert_eq!(scene.writer.nodes.iter().filter(|n|n.get("mesh").is_some() && n["skin"]==json!(0)).count(),topology.len());
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(dir)=std::env::var_os("RUSTUDIO_EXPORT_TEST_DIR") {
                let dir=PathBuf::from(dir);fs::create_dir_all(&dir).unwrap();
                GltfExporter{meters_per_stud:0.28}.export(&doc,&[model],&dir.join(format!("motor6d_{label}.glb"))).unwrap();
            }
        }
    }

}

#[cfg(test)]
mod material_export_tests {
    use super::*;
    fn tex(key:&str, width:u32,height:u32,pixels:Vec<u8>)->ExportImage{
        ExportImage{key:key.into(),rgba:Arc::new(Rgba{width,height,pixels})}
    }
    #[test]
    fn native_material_pavement_is_a_real_pack_in_both_tables() {
        use rustudio_render::matpack;
        for modern in [false,true] {
            let p = matpack::entry(836, modern).unwrap();
            assert_ne!(p.pack, 0);
            assert_eq!(matpack::consts(836, modern)[5], 8.0);
        }
    }
    #[test]
    fn native_material_dispatches_pavement_from_cached_pack() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let part = doc.insert(parent, doc::new_part("PavementProbe", 1, Vec3::ZERO,
            Vec3::new(4.0,1.2,2.0), [255,255,0])
            .with_property("Material", rbx_dom_weak::types::Enum::from_u32(836)));
        let sp = scene::part_draw(&doc, doc.dom.get_by_ref(part).unwrap()).unwrap();
        assert_eq!(sp.draw.material_id,836);
        let entry = rustudio_render::matpack::entry(836,doc::use_2022_materials(&doc)).unwrap();
        let mut cache = ExportImageCache::default();
        let pack = rustudio_core::texture_pack::parse_pack("<roblox><texturepack_version>2</texturepack_version><color>10</color><normal>11</normal><roughness>12</roughness></roblox>").unwrap();
        cache.packs.insert(entry.pack,Ok(pack));
        for (id,px) in [(10,[180,180,180,255]),(11,[128,128,0,255]),(12,[96,0,0,255])] {
            cache.images.insert(format!("source:rbxassetid://{id}"),Ok(Arc::new(Rgba{width:1,height:1,pixels:px.to_vec()})));
        }
        let mut notes = Vec::new();
        let m = export_material(&doc,part,&sp,[1.0,1.0,0.0],1.0,&mut cache,true,&mut notes);
        assert_eq!(m.native_tile,Some(8.0));
        assert!(m.base.is_some() && m.normal.is_some() && m.packed.is_some());
        assert_eq!(m.base.as_ref().unwrap().rgba.pixels[2],0);
        assert_eq!(m.packed.as_ref().unwrap().rgba.pixels[1],96);
        assert_eq!(m.metallic,0.0);
        assert!(notes.is_empty(),"{notes:?}");
    }
    #[test]
    fn native_material_mask_preserves_dark_grout_and_opaque_alpha() {
        let img = tex("pavement", 2, 1, vec![180,180,180,255,32,32,32,0]);
        let mut cache = ExportImageCache::default();
        let baked = native_tinted_image(&mut cache, &img, [1.0,1.0,0.0], true);
        let p = &baked.rgba.pixels;
        assert!(p[0] > 100 && p[0] == p[1] && p[2] == 0 && p[3] == 255);
        assert!(p[4] > 0 && p[4] == p[5] && p[5] == p[6] && p[7] == 255);
        let normal = native_normal_image(&mut cache, &tex("normal",1,1,vec![128,128,0,0]));
        assert_eq!(normal.rgba.pixels, vec![128,128,255,255]);
        let mat = ExportMaterial {base: Some(baked), normal: Some(normal), ..Default::default()};
        let mut w = GltfWriter::default();
        let i = w.material("Pavement", &mat);
        assert!(w.materials[i]["pbrMetallicRoughness"]["baseColorTexture"]["index"].is_number());
        assert_eq!(w.materials[i]["alphaMode"], "OPAQUE");
        let mut obj = ObjImages {folder:"fixture".into(), ..Default::default()};
        let mut text = String::new();
        obj.material(&mut text,&mat,1).unwrap();
        assert!(text.contains("map_Kd fixture/tex_0.png"));
    }
    #[test]
    fn native_material_uvs_use_studs_not_normalized_faces() {
        let mut tri = [Vec3::new(-0.5,0.5,-0.5),Vec3::new(0.5,0.5,-0.5),Vec3::new(0.5,0.5,0.5)]
            .map(|p| Corner{p,n:Vec3::Y,uv:Vec2::ZERO});
        native_material_uvs(&mut tri,Vec3::new(4.0,1.2,2.0),8.0,Vec2::ZERO,1.0);
        assert_eq!(tri[0].uv,Vec2::ZERO);
        assert_eq!(tri[2].uv,Vec2::new(0.5,0.25));
    }
    #[test]
    fn material_packs_pbr_channels_and_deduplicates_images(){
        let rough=tex("rough",2,1,vec![17,0,0,255,33,0,0,255]);
        let metal=tex("metal",1,1,vec![99,0,0,255]);
        let mut cache=ExportImageCache::default();
        let packed=packed_pbr(&mut cache,Some(&rough),Some(&metal)).unwrap();
        assert_eq!(packed.rgba.pixels,vec![255,17,99,255,255,33,99,255]);
        let m=ExportMaterial{base:Some(rough.clone()),normal:Some(rough),packed:Some(packed),metallic:1.0,texture_alpha:true,..Default::default()};
        let mut w=GltfWriter::default();
        w.material("a",&m);w.material("b",&m);
        let (j,bin)=w.finish(vec![],vec![],false);
        assert_eq!(j["images"].as_array().unwrap().len(),2);
        assert_eq!(j["materials"][0]["alphaMode"],"BLEND");
        assert_eq!(j["materials"][0]["normalTexture"]["index"],j["materials"][1]["pbrMetallicRoughness"]["baseColorTexture"]["index"]);
        for img in j["images"].as_array().unwrap(){let view=&j["bufferViews"][img["bufferView"].as_u64().unwrap() as usize];let off=view["byteOffset"].as_u64().unwrap() as usize;let len=view["byteLength"].as_u64().unwrap() as usize;assert_eq!(off%4,0);assert!(rustudio_core::texture::decode(&bin[off..off+len]).is_ok());}
    }
    #[test]
    fn material_obj_relative_images_and_png_roundtrip(){
        let img=tex("a",1,1,vec![23,42,80,255]);
        let mat=ExportMaterial{base:Some(img.clone()),normal:Some(img.clone()),..Default::default()};
        let mut out=ObjImages{folder:"fixture_textures".into(),..Default::default()};
        let mut mtl=String::new();out.material(&mut mtl,&mat,1).unwrap();out.material(&mut mtl,&mat,2).unwrap();
        assert_eq!(out.files.len(),1);assert!(mtl.contains("map_Kd fixture_textures/tex_0.png"));assert!(mtl.contains("norm fixture_textures/tex_0.png"));
        assert_eq!(rustudio_core::texture::decode(&out.files[0]).unwrap(),*img.rgba);
    }
    #[test]
    fn material_variant_uv_scales_in_studs(){
        let mut tri=[Corner{p:Vec3::new(-0.5,-0.5,0.5),n:Vec3::Z,uv:Vec2::ZERO},Corner{p:Vec3::new(0.5,-0.5,0.5),n:Vec3::Z,uv:Vec2::ZERO},Corner{p:Vec3::new(0.5,0.5,0.5),n:Vec3::Z,uv:Vec2::ZERO}];
        variant_uvs(&mut tri,Vec3::new(8.0,4.0,2.0),2.0);assert_eq!(tri[0].uv,Vec2::new(0.0,2.0));assert_eq!(tri[2].uv,Vec2::new(4.0,0.0));
    }
}

#[cfg(test)]
mod extra_surface_tests {
    use super::*;
    #[test] fn face_overlay_keeps_face_and_tiling(){
        let box_vertices=primitive(MeshKind::Block);
        let face=decal_corners(&box_vertices,5,Vec3::splat(4.0),Some([2.0,2.0,0.0,0.0]),false,0);
        assert_eq!(face.len(),6);
        assert!(face.iter().all(|v|v.p.z < -0.5 && v.uv.is_finite()));
    }
}

#[cfg(test)]
mod export_memory_tests {
    use super::*;
    #[test] fn streamed_glb_matches_chunk_lengths(){
        for n in 1..8 { for m in 1..8 {
            let json=vec![b'X';n];let bin=vec![5;m];
            let lengths=glb_lengths(n,m).unwrap();let mut data=Vec::new();
            write_glb(&mut data,&json,&bin,lengths).unwrap();
            assert_eq!(data.len(),lengths.2 as usize);
            assert_eq!(&data[20..20+n],&json);
            let offset=28+lengths.0 as usize;assert_eq!(&data[offset..offset+m],&bin);
        }}
        assert!(glb_lengths(u32::MAX as usize,1).is_err());
    }
}

#[cfg(test)]
mod terrain_export_tests {
    use super::*;
    #[test] fn terrain_meshes_have_valid_export_corners(){
        use rustudio_core::terrain::{self,Voxels};
        let mut v=Voxels::empty();
        v.set([0,0,0],2,1.0);v.set([1,0,0],2,1.0);v.set([2,0,0],terrain::WATER,1.0);
        let meshes=terrain::build_solid_meshes(&v);assert!(!meshes.is_empty());
        for m in meshes {let c=terrain_corners(&m,&m.indices).unwrap();assert_eq!(c.len(),m.indices.len());assert!(c.iter().all(|v|v.p.is_finite()&&v.n.is_finite()&&v.uv.is_finite()));}
    }
}

#[cfg(test)]
mod terrain_bake_tests {
    use super::*;
    #[test] fn terrain_bake_contains_top_and_side_colors(){
        use rustudio_core::terrain::TerrainVertex;
        let tris=[0,1,2].map(|i|TerrainVertex{pos:[[0.0,0.0,0.0],[1.0,0.0,0.0],[0.0,0.0,1.0]][i],normal:[0,127,0,i as i8],palette:[6,7,7,0],axis:[8,0,0,0],rand:[0;4],wind_local:[0.0;4]});
        let mut faces=HashMap::new();
        for t in tris.chunks_exact(3){for &pal in &t[0].palette[..3]{
            let c=if pal%3==0{[0.0,1.0,0.0]}else{[0.6,0.0,0.0]};
            faces.insert(pal,TerrainFace{tex:rustudio_core::terrain_mat::Tex{tiling:0.25,blend_max:1.0,blend_scale:0.1,..Default::default()},maps:TerrainMaps::default(),color:c,avg:c,recolor:[1.0,1.0,0.0],tint:false});
        }}
        let (corners,mat)=terrain_bake(&tris,&faces,16,"test",true).unwrap();
        assert_eq!(corners.len(),tris.len());assert!(corners.iter().all(|c|c.uv.is_finite()&&c.uv.min_element()>=0.0&&c.uv.max_element()<=1.0));
        let p=mat.base.unwrap().rgba;assert!(p.pixels.chunks_exact(4).any(|p|p[1]>p[0]&&p[3]==255));assert!(p.pixels.chunks_exact(4).any(|p|p[0]>p[1]&&p[3]==255));
        assert!(mat.normal.is_some()&&mat.packed.is_some());
    }
    #[test] fn terrain_bake_repeats_bilinearly(){
        let img=Arc::new(Rgba{width:2,height:1,pixels:vec![255,0,0,255,0,255,0,255]});
        assert_eq!(terrain_sample_image(Some(&img),Vec2::new(0.25,0.5),[0.0;4]),[1.0,0.0,0.0,1.0]);
        assert_eq!(terrain_sample_image(Some(&img),Vec2::new(1.25,0.5),[0.0;4]),[1.0,0.0,0.0,1.0]);
    }
}

#[cfg(test)]
mod in_memory_export_tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, types::{CFrame, Vector3}};

    fn parse_stored_zip(zip: &[u8]) -> HashMap<String, Vec<u8>> {
        assert!(zip.len() >= 22, "ZIP shorter than EOCD");
        let eocd = zip.len() - 22;
        assert_eq!(&zip[eocd..eocd + 4], b"PK\x05\x06", "missing EOCD signature");
        let u16_at = |o: usize| u16::from_le_bytes(zip[o..o + 2].try_into().unwrap());
        let u32_at = |o: usize| u32::from_le_bytes(zip[o..o + 4].try_into().unwrap());
        let count_disk = u16_at(eocd + 8);
        let count_total = u16_at(eocd + 10);
        assert_eq!(count_disk, count_total);
        let cd_size = u32_at(eocd + 12) as usize;
        let cd_offset = u32_at(eocd + 16) as usize;
        assert_eq!(cd_offset + cd_size, eocd, "central directory must end at EOCD");
        assert_eq!(u16_at(eocd + 20), 0);

        let mut entries = HashMap::new();
        let mut cursor = cd_offset;
        for _ in 0..count_total {
            assert_eq!(&zip[cursor..cursor + 4], b"PK\x01\x02", "missing central directory signature");
            assert_eq!(u16_at(cursor + 10), 0, "expected STORE method");
            let cd_crc = u32_at(cursor + 16);
            let cd_comp = u32_at(cursor + 20) as usize;
            let cd_uncomp = u32_at(cursor + 24) as usize;
            assert_eq!(cd_comp, cd_uncomp);
            let name_len = u16_at(cursor + 28) as usize;
            let extra_len = u16_at(cursor + 30) as usize;
            let comment_len = u16_at(cursor + 32) as usize;
            let local_off = u32_at(cursor + 42) as usize;
            let name = std::str::from_utf8(&zip[cursor + 46..cursor + 46 + name_len]).unwrap().to_string();
            cursor += 46 + name_len + extra_len + comment_len;

            assert_eq!(&zip[local_off..local_off + 4], b"PK\x03\x04", "missing local file header signature");
            assert_eq!(u16_at(local_off + 8), 0, "expected STORE method in local header");
            let local_crc = u32_at(local_off + 14);
            let local_comp = u32_at(local_off + 18) as usize;
            let local_uncomp = u32_at(local_off + 22) as usize;
            let local_name_len = u16_at(local_off + 26) as usize;
            let local_extra_len = u16_at(local_off + 28) as usize;
            assert_eq!(local_crc, cd_crc);
            assert_eq!(local_comp, cd_comp);
            assert_eq!(local_uncomp, cd_uncomp);
            assert_eq!(local_name_len, name_len);
            let local_name = std::str::from_utf8(&zip[local_off + 30..local_off + 30 + local_name_len]).unwrap();
            assert_eq!(local_name, name);
            let data_start = local_off + 30 + local_name_len + local_extra_len;
            let data = zip[data_start..data_start + local_comp].to_vec();
            assert_eq!(crc32(&data), cd_crc, "CRC32 mismatch for {name}");
            entries.insert(name, data);
        }
        assert_eq!(cursor, eocd);
        entries
    }

    fn make_test_model(mesh_id: &str, tex_id: &str) -> (Document, Ref) {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let root = doc.insert(parent, InstanceBuilder::new("Model").with_name("InMemoryModel"));
        let sub = doc.insert(root, InstanceBuilder::new("Model").with_name("SubGroup"));
        doc.insert(sub, doc::new_part("BlockA", 1, Vec3::new(0.0, 2.0, 0.0), Vec3::new(4.0, 2.0, 2.0), [220, 80, 60]));
        doc.insert(sub, doc::new_part("BallB", 0, Vec3::new(6.0, 2.0, 0.0), Vec3::splat(3.0), [60, 140, 220]));
        doc.insert(root, doc::new_part("WedgeC", 3, Vec3::new(-4.0, 1.0, 2.0), Vec3::new(2.0, 2.0, 4.0), [80, 200, 110]));
        assets::register_generated(
            mesh_id,
            b"v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 0 1\nvn 0 0 1\nf 1/1/1 2/2/1 3/3/1\n".to_vec(),
        );
        let png = image_png(&Rgba { width: 2, height: 1, pixels: vec![200, 50, 30, 255, 30, 50, 200, 255] }).unwrap();
        assets::register_generated(tex_id, png);
        doc.insert(
            sub,
            InstanceBuilder::new("MeshPart")
                .with_name("TexturedTri")
                .with_property("MeshId", Variant::ContentId(mesh_id.into()))
                .with_property("MeshContent", Variant::Content(rbx_dom_weak::types::Content::from_uri(mesh_id)))
                .with_property("TextureID", Variant::ContentId(tex_id.into()))
                .with_property("TextureContent", Variant::Content(rbx_dom_weak::types::Content::from_uri(tex_id)))
                .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
                .with_property("CFrame", CFrame::identity()),
        );
        (doc, root)
    }

    #[test]
    fn export_bundle_tracks_shared_and_missing_assets() {
        let mesh = "rbxtemp://rustudio/bundle/mesh";
        let image = "rbxtemp://rustudio/bundle/image";
        let audio = "rbxtemp://rustudio/bundle/audio";
        let (mut doc, root) = make_test_model(mesh, image);
        assets::register_generated(audio, b"RIFF1234WAVE".to_vec());
        let sound = doc.insert(root, InstanceBuilder::new("Sound").with_name("../track")
            .with_property("SoundId", Variant::ContentId(audio.into())));
        doc.insert(root, InstanceBuilder::new("SurfaceAppearance")
            .with_property("NormalMap", Variant::ContentId(image.into()))
            .with_property("RoughnessMap", Variant::ContentId("rbxtemp://rustudio/bundle/missing".into())));
        let result = crate::asset_bundle::build(&doc, &[root, sound]);
        for uri in [mesh, image, audio] { assets::unregister_generated(uri); }
        let bundle = result.unwrap();
        assert_eq!((bundle.saved, bundle.missing), (3, 1));
        let files = parse_stored_zip(&bundle.bytes);
        assert_eq!(files.len(), 5);
        assert!(files["model.rbxm"].starts_with(b"<roblox!"));
        assert!(files.keys().any(|name| name.ends_with(".obj")));
        assert!(files.keys().all(|name| !name.contains("..")));
        let manifest: Vec<serde_json::Value> = serde_json::from_slice(&files["manifest.json"]).unwrap();
        assert_eq!(manifest.len(), 5);
        let entry = |key: &str| manifest.iter().find(|row| row["property"] == key).unwrap();
        assert_eq!(entry("NormalMap")["file"], entry("TextureID")["file"]);
        assert!(entry("RoughnessMap")["error"].is_string());
        let name = entry("SoundId")["file"].as_str().unwrap();
        assert!(name.starts_with("audio/") && name.ends_with(".wav"));
        assert_eq!(files[name], b"RIFF1234WAVE");
        assert!(crate::asset_bundle::build(&doc, &[]).is_err());
    }

    #[test]
    fn crc32_matches_standard_check_vectors() {
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn export_selection_glb_bytes_produces_valid_glb_with_embedded_chunks() {
        let mesh_id = "rbxtemp://rustudio/in-memory-glb/tri";
        let tex_id = "rbxtemp://rustudio/in-memory-glb/tex";
        let (doc, root) = make_test_model(mesh_id, tex_id);
        let result = export_selection_glb_bytes(&doc, &[root], "MyExport");
        assets::unregister_generated(mesh_id);
        assets::unregister_generated(tex_id);

        let (filename, bytes) = result.unwrap();
        assert_eq!(filename, "MyExport.glb");
        assert!(bytes.len() >= 28);
        assert_eq!(bytes.len() % 4, 0);
        // GLB header: magic, version 2, total byte length
        assert_eq!(&bytes[0..4], b"glTF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize, bytes.len());
        // JSON chunk
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        assert_eq!(json_len % 4, 0);
        assert_eq!(&bytes[16..20], b"JSON");
        let json: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        assert_eq!(json["asset"]["version"], json!("2.0"));
        assert_eq!(json["meshes"].as_array().unwrap().len(), 4);
        assert!(json["nodes"].as_array().unwrap().iter().any(|n| n["name"] == "SubGroup"));
        assert!(json["buffers"][0].get("uri").is_none(), "GLB buffer must use BIN chunk, not data URI");
        // BIN chunk
        let bin_header = 20 + json_len;
        let bin_len = u32::from_le_bytes(bytes[bin_header..bin_header + 4].try_into().unwrap()) as usize;
        assert_eq!(bin_len % 4, 0);
        assert_eq!(&bytes[bin_header + 4..bin_header + 8], b"BIN\0");
        assert_eq!(bin_header + 8 + bin_len, bytes.len());
        let bin = &bytes[bin_header + 8..bin_header + 8 + bin_len];
        let buffer_len = json["buffers"][0]["byteLength"].as_u64().unwrap() as usize;
        assert!(buffer_len > 0 && buffer_len <= bin.len());
        // Embedded texture image decodes cleanly from BIN bufferView
        let images = json["images"].as_array().unwrap();
        assert_eq!(images.len(), 1);
        let view = &json["bufferViews"][images[0]["bufferView"].as_u64().unwrap() as usize];
        let off = view["byteOffset"].as_u64().unwrap() as usize;
        let len = view["byteLength"].as_u64().unwrap() as usize;
        let decoded = rustudio_core::texture::decode(&bin[off..off + len]).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
    }

    #[test]
    fn export_selection_obj_zip_bytes_produces_valid_zip_with_obj_mtl_and_textures() {
        let mesh_id = "rbxtemp://rustudio/in-memory-zip/tri";
        let tex_id = "rbxtemp://rustudio/in-memory-zip/tex";
        let (doc, root) = make_test_model(mesh_id, tex_id);
        let result = export_selection_obj_zip_bytes(&doc, &[root], "SceneModel");
        assets::unregister_generated(mesh_id);
        assets::unregister_generated(tex_id);

        let (filename, zip_bytes) = result.unwrap();
        assert_eq!(filename, "SceneModel.zip");
        let entries = parse_stored_zip(&zip_bytes);
        assert_eq!(entries.len(), 3);

        let obj_text = std::str::from_utf8(entries.get("SceneModel.obj").expect("missing .obj")).unwrap();
        assert!(obj_text.contains("mtllib SceneModel.mtl"));
        assert_eq!(obj_text.lines().filter(|l| l.starts_with("o ")).count(), 4);
        assert!(obj_text.lines().any(|l| l.starts_with("v ")));
        assert!(obj_text.lines().any(|l| l.starts_with("vt ")));
        assert!(obj_text.lines().any(|l| l.starts_with("vn ")));
        assert!(obj_text.lines().any(|l| l.starts_with("f ")));

        let mtl_text = std::str::from_utf8(entries.get("SceneModel.mtl").expect("missing .mtl")).unwrap();
        assert_eq!(mtl_text.lines().filter(|l| l.starts_with("newmtl ")).count(), 4);
        assert!(mtl_text.contains("Kd "));
        assert!(mtl_text.contains("map_Kd SceneModel_textures/tex_0.png"));

        let tex_png = entries.get("SceneModel_textures/tex_0.png").expect("missing texture PNG");
        let decoded = rustudio_core::texture::decode(tex_png).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
    }

    #[test]
    fn export_selection_in_memory_handles_empty_selection_and_sanitizes_base_name() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let part = doc.insert(parent, doc::new_part("Solo", 1, Vec3::ZERO, Vec3::splat(2.0), [180, 180, 180]));

        assert!(export_selection_glb_bytes(&doc, &[], "empty").is_err());
        assert!(export_selection_obj_zip_bytes(&doc, &[], "empty").is_err());

        let (glb_name, _) = export_selection_glb_bytes(&doc, &[part], "   ").unwrap();
        assert_eq!(glb_name, "model.glb");

        let (zip_name, zip_bytes) = export_selection_obj_zip_bytes(&doc, &[part], "My Cool/Part").unwrap();
        assert_eq!(zip_name, "My_Cool_Part.zip");
        let entries = parse_stored_zip(&zip_bytes);
        assert!(entries.contains_key("My_Cool_Part.obj"));
        assert!(entries.contains_key("My_Cool_Part.mtl"));
    }

    #[test]
    fn export_material_resolves_surface_appearance_texture_pack() {
        let mut doc = Document::new_place();
        let parent = doc.default_parent();
        let part = doc.insert(parent, doc::new_part("PackedPart", 1, Vec3::ZERO, Vec3::splat(2.0), [255, 255, 255]));
        let color_id = 9_880_001u64;
        let pack_id = 9_880_002u64;
        let sa = rbx_dom_weak::InstanceBuilder::new("SurfaceAppearance")
            .with_name("SurfaceAppearance")
            .with_property("TexturePack", Variant::String(format!("rbxassetid://{pack_id}")));
        doc.insert(part, sa);

        let sp = scene::part_draw(&doc, doc.dom.get_by_ref(part).unwrap()).unwrap();
        let mut cache = ExportImageCache::default();
        let pack = rustudio_core::texture_pack::parse_pack(&format!(
            "<roblox><texturepack_version>2</texturepack_version><color>rbxassetid://{color_id}</color></roblox>"
        ))
        .unwrap();
        cache.packs.insert(pack_id, Ok(pack));
        cache.images.insert(
            format!("source:rbxassetid://{color_id}"),
            Ok(Arc::new(Rgba { width: 2, height: 2, pixels: vec![80, 30, 200, 255].repeat(4) })),
        );
        let mut notes = Vec::new();
        let m = export_material(&doc, part, &sp, [1.0, 1.0, 1.0], 1.0, &mut cache, true, &mut notes);
        assert!(m.base.is_some(), "TexturePack ColorMap should resolve on SurfaceAppearance: notes={notes:?}");
        assert!(notes.is_empty(), "{notes:?}");
    }
}
