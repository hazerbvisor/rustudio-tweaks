//! SurfaceGuis and BillboardGuis in the world (round 23): their egui
//! triangles drawn onto the finished view, each pixel tested against the
//! scene's depth, so parts in front hide them as in Studio (AlwaysOnTop
//! false). AlwaysOnTop ones and ScreenGuis are still painted over the view
//! by egui.
//!
//! The scene's depth is 4× multisampled and reverse-Z (1 near, 0 far); the
//! fragment shader reads sample 0 and drops what lies behind it. Colours are
//! egui's: premultiplied, gamma-space, on an Rgba8Unorm target (egui's
//! "gamma framebuffer" path), so they come out as egui would paint them.

use egui_wgpu::wgpu;

/// One world-GUI vertex (`BillboardGui` or curved `SurfaceGui`): NDC position,
/// reverse-Z depth, egui's UV and colour, plus world position, distance, outward
/// surface normal, and `[sqrt(LightInfluence), Brightness]` so the GPU runs
/// the full lit-and-fogged world GUI lighting pipeline.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GuiVertex {
    pub ndc: [f32; 2],
    pub depth: f32,
    pub uv: [f32; 2],
    pub color: [u8; 4],
    /// World position (for 3D LightGrid, LocalGrid, and EVSM shadow cascades).
    pub world: [f32; 3],
    /// Studs from the camera (fog and shadow cascade handoff).
    pub dist: f32,
    /// Outward unit face normal (for Lamp0/Lamp1 N·L and 6-stud LightGrid offset).
    pub normal: [f32; 3],
    /// `[sqrt(LightInfluence), Brightness]`.
    pub look: [f32; 2],
}

/// Frame-wide lighting terms consumed by the world GUI pass (read from `Renderer`'s `Globals`).
#[derive(Clone, Copy, Debug, Default)]
pub struct GuiLighting {
    /// Camera world position (`Globals::cam_pos`).
    pub cam_pos: [f32; 3],
    /// Studio `CB0[13]` (`AmbientColor`): `Ambient² + s · mean(indoor_irr)`.
    pub ambient: [f32; 3],
    /// Studio `CB0[14]` (`SkyAmbient`): `max(OutdoorAmbient² − Ambient², 0) + ½s(c0² + c1²)·mean(sky_irr) − s·mean(indoor_irr)`.
    pub sky_ambient: [f32; 3],
    /// Studio `CB0[15]` (`Lamp0Color`): `sun_color · sun_dir.w`.
    pub lamp0: [f32; 3],
    /// Studio `CB0[17]` (`Lamp1Color`): back-side fill light.
    pub lamp1: [f32; 3],
    /// Studio `−CB0[16]` (`−Lamp0Dir`): unit direction toward active sun/moon.
    pub sun_dir: [f32; 3],
}

/// How an effect is lit, per vertex / particle: x Brightness × (1 − w),
/// y w = √LightInfluence (0: unlit, Brightness alone), z the mode (0 unlit,
/// 1 lit, 2 lit with the sun's shadow per pixel: beams), w 1 − LightEmission
/// (alpha scale: additive toward 1 under premultiplied blending). The GPU
/// lights it from the light grid, the local lights and the sun
/// (`fx_light`, the same terms as effects::SceneLight::at).
pub type FxLook = [f32; 4];

/// A beam / trail / constraint strip vertex in world space (Studio's
/// TrailVSLightUnified takes world positions and lights at the pixel's
/// light-grid coordinate): the GPU projects and lights it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FxVertex {
    /// World position before the strip's ZOffset.
    pub pos: [f32; 3],
    /// Studs the row moves toward the camera (Beam.ZOffset, TrailVS).
    pub zoff: f32,
    /// Where the light is read: the row's centre (before ZOffset).
    pub at: [f32; 3],
    pub color: [u8; 4],
    pub uv: [f32; 2],
    pub look: FxLook,
    /// RUSTUDIO_FX_LIGHT_CHECK: the CPU's light (SceneLight), compared.
    pub check: [f32; 3],
    /// The glass in front (first, count in FxFrame::glass_idx).
    pub glass: [u32; 2],
    /// FaceCamera beams: the row's tangent and ± half width; the GPU puts
    /// the vertex at `pos` + normalize(tangent × (camera − pos)) × w
    /// (0: `pos` is the vertex).
    pub face: [f32; 4],
    /// Taken off the texture's v (Beam.TextureSpeed).
    pub scroll: f32,
}

/// One particle (Studio's ParticleCustomVS: the CPU writes the particle,
/// the vertex shader makes its quad): the four corners are centre ± e1 ±
/// e2 (size, squash, rotation and orientation already in e1 / e2).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FxParticle {
    pub centre: [f32; 3],
    /// ParticleEmitter.ZOffset: moves the depth only (ParticleCustomVS).
    pub zoffset: f32,
    pub e1: [f32; 3],
    /// Soft particles (ParticleCustomFS_Soft): 1 / the fade distance (the
    /// half size), 0 = hard.
    pub soft: f32,
    pub e2: [f32; 3],
    /// FlipbookBlendFrames: how far toward the next frame (ParticleCustomFS
    /// mixes the two frames' texels).
    pub blend: f32,
    /// The flipbook frame's and the next frame's top-left UV, and the cell
    /// size (0 when untextured: both UVs egui's white texel).
    pub uv0: [f32; 2],
    pub uv1: [f32; 2],
    pub cell: [f32; 2],
    pub color: [u8; 4],
    pub look: FxLook,
    pub check: [f32; 3],
    /// The glass in front (first, count in FxFrame::glass_idx).
    pub glass: [u32; 2],
}

/// A see-through part effects behind it are dimmed by (effects::Glass):
/// its rotation's columns with the half size in w, and its position with
/// the opacity in w.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FxGlass {
    pub x: [f32; 4],
    pub y: [f32; 4],
    pub z: [f32; 4],
    pub pos: [f32; 4],
}

/// Which pipeline draws an `FxDraw` (strips, standard ParticleEmitter,
/// legacy Sparkles, additive curve particles such as ForceField & Fire sparks,
/// premultiplied curve particles such as Fire flames & ForceField glow, or
/// lit modulated curve particles such as Smoke).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FxKind {
    Strip,
    Particles,
    Sparkles,
    CurveAdd,
    CurveCrazy,
    CurveModulate,
}

/// One draw of effects, far to near: a texture and a range of `FxFrame`'s
/// strip indices or particles.
#[derive(Clone, Copy, Debug)]
pub struct FxDraw {
    pub texture: egui::TextureId,
    pub wrap: bool,
    pub kind: FxKind,
    pub start: u32,
    pub end: u32,
}

/// The frame's particles, beams and trails (effects.rs), and what the GPU
/// needs to project and light them.
#[derive(Default)]
pub struct FxFrame {
    /// Reverse-Z view-projection the effects were laid out for.
    pub vp: [[f32; 4]; 4],
    /// Camera position; w 1 = RUSTUDIO_FX_LIGHT_CHECK.
    pub cam: [f32; 4],
    /// The camera's right (FaceCamera's fallback side).
    pub right: [f32; 4],
    /// Camera +Z axis (-view.forward, Studio's CB0[10]) for particle ZOffset.
    pub cam_back: [f32; 4],
    /// effects::SceneLight: ambient, outdoor, sun, env (linear RGB).
    pub light: [[f32; 4]; 4],
    pub draws: Vec<FxDraw>,
    pub strips: Vec<FxVertex>,
    pub indices: Vec<u32>,
    pub particles: Vec<FxParticle>,
    /// Source effect `Ref` for each entry in `particles` (1:1 when populated by `Effects::frame`).
    pub particle_sources: Vec<rbx_dom_weak::types::Ref>,
    /// Source effect `Ref` and `(start_index, end_index)` into `indices` for each drawn strip.
    pub strip_sources: Vec<(rbx_dom_weak::types::Ref, u32, u32)>,
    /// The see-through parts in view, and per effect the ones in front of
    /// it (FxVertex / FxParticle::glass).
    pub glass: Vec<FxGlass>,
    pub glass_idx: Vec<u32>,
}

impl FxFrame {
    pub fn clear(&mut self) {
        self.glass.clear();
        self.glass_idx.clear();
        self.draws.clear();
        self.strips.clear();
        self.indices.clear();
        self.particles.clear();
        self.particle_sources.clear();
        self.strip_sources.clear();
    }

    /// Appends a strip's triangles, joining the last draw when it has the
    /// same texture.
    pub fn push_strip(&mut self, texture: egui::TextureId, wrap: bool, vertices: &[FxVertex], indices: &[u32]) {
        let base = self.strips.len() as u32;
        self.strips.extend_from_slice(vertices);
        let start = self.indices.len() as u32;
        self.indices.extend(indices.iter().map(|i| base + i));
        self.join(FxDraw { texture, wrap, kind: FxKind::Strip, start, end: self.indices.len() as u32 });
    }

    /// Appends particles (one draw, joined like `push_strip`).
    pub fn push_particles(&mut self, texture: egui::TextureId, particles: &[FxParticle]) {
        let start = self.particles.len() as u32;
        self.particles.extend_from_slice(particles);
        self.join(FxDraw { texture, wrap: false, kind: FxKind::Particles, start, end: self.particles.len() as u32 });
    }

    /// Appends legacy Sparkles particles (ParticleCurveCrazySparklesFS).
    pub fn push_sparkles(&mut self, texture: egui::TextureId, particles: &[FxParticle]) {
        let start = self.particles.len() as u32;
        self.particles.extend_from_slice(particles);
        self.join(FxDraw { texture, wrap: false, kind: FxKind::Sparkles, start, end: self.particles.len() as u32 });
    }

    /// Appends legacy additive curve particles (ParticleCurveAddFS:
    /// (tex.rgb + colorCurve.rgb) * ModulateColor.rgb, BlendMode 1 or 5).
    pub fn push_curve_add(&mut self, texture: egui::TextureId, particles: &[FxParticle]) {
        let start = self.particles.len() as u32;
        self.particles.extend_from_slice(particles);
        self.join(FxDraw { texture, wrap: false, kind: FxKind::CurveAdd, start, end: self.particles.len() as u32 });
    }

    /// Appends legacy premultiplied curve particles (ParticleCurveCrazyFS:
    /// tex.rgb * ModulateColor.rgb, BlendMode 4; Fire flames & ForceField glow).
    pub fn push_curve_crazy(&mut self, texture: egui::TextureId, particles: &[FxParticle]) {
        let start = self.particles.len() as u32;
        self.particles.extend_from_slice(particles);
        self.join(FxDraw { texture, wrap: false, kind: FxKind::CurveCrazy, start, end: self.particles.len() as u32 });
    }

    /// Appends legacy lit modulated curve particles (ParticleCurveModulateFS:
    /// straight RGBA tex * colorCurve * ModulateColor, lit by scene light; Smoke).
    pub fn push_curve_modulate(&mut self, texture: egui::TextureId, particles: &[FxParticle]) {
        let start = self.particles.len() as u32;
        self.particles.extend_from_slice(particles);
        self.join(FxDraw { texture, wrap: false, kind: FxKind::CurveModulate, start, end: self.particles.len() as u32 });
    }

    fn join(&mut self, d: FxDraw) {
        if d.start == d.end {
            return;
        }
        if let Some(l) = self.draws.last_mut() {
            if l.texture == d.texture && l.wrap == d.wrap && l.kind == d.kind && l.end == d.start {
                l.end = d.end;
                return;
            }
        }
        self.draws.push(d);
    }
}

/// Triangles drawn with one egui texture, in drawing order.
#[derive(Default, Clone)]
pub struct GuiBatch {
    pub texture: Option<egui::TextureId>,
    /// Sampled repeating (beam and trail textures tile), else clamped.
    pub wrap: bool,
    pub vertices: Vec<GuiVertex>,
    pub indices: Vec<u32>,
    /// A SurfaceGui's kept canvas meshes instead (`vertices` and `indices`
    /// empty): the GPU puts them where `SurfaceRun::place` says.
    pub surface: Option<SurfaceRun>,
}

impl GuiBatch {
    /// Whether it draws no triangle.
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty() && self.surface.as_ref().is_none_or(|s| s.meshes.iter().all(|m| m.indices.is_empty()))
    }
}

/// One SurfaceGui's items with one texture, in drawing order: their egui
/// meshes in canvas units, as the GUI walk keeps them. The GPU projects
/// each vertex (`vs_surface`), as it does a part's: a kept mesh is uploaded
/// once and drawn from then on with the frame's `SurfacePlace`, with no
/// work per vertex on the CPU. Where the CPU split triangles until
/// screen-space interpolation came within `GUI_SURFACE_AFFINE_ERR_PX` of
/// perspective-correct, the GPU interpolates perspective-correctly; where
/// it cut them at the near plane, the GPU clips them at the same plane
/// (reverse-Z clip z ≤ w is view depth ≥ `NEAR`).
#[derive(Clone)]
pub struct SurfaceRun {
    /// The SurfaceGui: one placement per GUI per frame.
    pub root: rbx_dom_weak::types::Ref,
    pub place: SurfacePlace,
    pub meshes: Vec<std::sync::Arc<egui::epaint::Mesh>>,
}

/// Where a SurfaceGui's canvas is this frame: canvas (x, y) to reverse-Z
/// clip space, `x · clip[0] + y · clip[1] + clip[2]`, and to its world point
/// less the camera's, `x · rel[0].xyz + y · rel[1].xyz + rel[2].xyz`.
/// `rel[0].w` holds `sqrt(LightInfluence)` (`CB1[5].z`) and `rel[1].w` holds
/// `Brightness` (`CB1[5].w`); the outward face normal is derived on the GPU as
/// `normalize(cross(normalize(rel[1].xyz), normalize(rel[0].xyz)))`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SurfacePlace {
    pub clip: [[f32; 4]; 3],
    pub rel: [[f32; 4]; 3],
}

/// A kept SurfaceGui vertex: canvas position, egui's UV and colour, and
/// the slot of its GUI's `SurfacePlace` in the frame's list.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct SurfaceVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [u8; 4],
    slot: u32,
}

/// Appends one of a SurfaceGui's kept meshes, starting a new batch when the
/// texture or the GUI changes (so later items stay over earlier ones).
pub fn push_surface(batches: &mut Vec<GuiBatch>, root: rbx_dom_weak::types::Ref, place: SurfacePlace, mesh: std::sync::Arc<egui::epaint::Mesh>) {
    let texture = mesh.texture_id;
    if let Some(run) = batches.last_mut().filter(|b| b.texture == Some(texture) && !b.wrap).and_then(|b| b.surface.as_mut()) {
        if run.root == root {
            run.meshes.push(mesh);
            return;
        }
    }
    batches.push(GuiBatch { texture: Some(texture), surface: Some(SurfaceRun { root, place, meshes: vec![mesh] }), ..Default::default() });
}

/// The SurfaceGui meshes kept on the GPU (`SurfaceRun`): their vertices in
/// one buffer, each mesh uploaded the first frame its GUI draws it and
/// drawn from there while it is kept. A full buffer starts over with the
/// frame's meshes alone, in one twice their size.
#[derive(Default)]
struct SurfaceStore {
    buf: Option<wgpu::Buffer>,
    /// Vertices `buf` holds, and how many are taken.
    cap: usize,
    used: usize,
    /// (mesh, slot) → the mesh (kept: its address is the key) and its first
    /// vertex in `buf`.
    entries: rustc_hash::FxHashMap<(usize, u32), (std::sync::Arc<egui::epaint::Mesh>, u32)>,
    /// Each SurfaceGui's slot (`SurfaceVertex::slot`), until the next start over.
    slots: rustc_hash::FxHashMap<rbx_dom_weak::types::Ref, u32>,
    /// This frame's placements, by slot.
    places: Vec<SurfacePlace>,
    /// Vertices of `buf` from `write_at` on (to `used`) not written yet:
    /// written before the frame's draws (`flushed`), or by a later frame's
    /// if this one draws nothing.
    pending: Vec<SurfaceVertex>,
    write_at: usize,
    /// The most slots the placements' binding holds (a uniform array
    /// without storage buffers), or none.
    slot_cap: Option<usize>,
}

impl SurfaceStore {
    /// Makes room for and stages the frame's new meshes, and lays out its
    /// placements. `alloc(buf, vertices)` puts a buffer holding at least
    /// that many in `buf` and returns how many it holds (0: none). False:
    /// nothing to draw.
    fn prepare(&mut self, batches: &[GuiBatch], mut alloc: impl FnMut(&mut Option<wgpu::Buffer>, usize) -> usize) -> bool {
        let runs = || batches.iter().filter_map(|b| b.surface.as_ref());
        if runs().next().is_none() {
            return false;
        }
        // (slots of GUIs long gone pile up: start over past a bound)
        let roots = runs().map(|r| r.root).collect::<rustc_hash::FxHashSet<_>>().len();
        let bound = (roots * 4 + 256).min(self.slot_cap.unwrap_or(usize::MAX));
        if roots > bound {
            return false;
        }
        if self.slots.len() > bound {
            self.start_over();
        }
        let mut fresh = Vec::new();
        for attempt in 0..2 {
            let (mut new, mut all) = (0usize, 0usize);
            fresh.clear();
            for run in runs() {
                let next = self.slots.len() as u32;
                let slot = *self.slots.entry(run.root).or_insert(next);
                for m in &run.meshes {
                    all += m.vertices.len();
                    let key = (std::sync::Arc::as_ptr(m) as usize, slot);
                    if let std::collections::hash_map::Entry::Vacant(e) = self.entries.entry(key) {
                        e.insert((m.clone(), (self.used + new) as u32));
                        new += m.vertices.len();
                        fresh.push(key);
                    }
                }
            }
            if self.used + new <= self.cap {
                if self.pending.is_empty() {
                    self.write_at = self.used;
                }
                self.used += new;
                break;
            }
            // Full: only the frame's meshes, from the start.
            self.start_over();
            if attempt == 1 {
                return false;
            }
            self.cap = alloc(&mut self.buf, (all * 2).next_power_of_two().max(1 << 16));
        }
        for key in &fresh {
            let (m, _) = &self.entries[key];
            self.pending.extend(m.vertices.iter().map(|v| SurfaceVertex {
                pos: [v.pos.x, v.pos.y],
                uv: [v.uv.x, v.uv.y],
                color: v.color.to_array(),
                slot: key.1,
            }));
        }
        if self.slot_cap.is_some_and(|cap| self.slots.len() > cap) {
            // (older GUIs' slots fill the binding: the next frame starts over)
            self.start_over();
            return false;
        }
        self.places.clear();
        self.places.resize(self.slots.len(), SurfacePlace::default());
        for run in runs() {
            self.places[self.slots[&run.root] as usize] = run.place;
        }
        true
    }

    /// The staged vertices are in `buf`.
    fn flushed(&mut self) {
        self.pending.clear();
    }

    fn start_over(&mut self) {
        self.entries.clear();
        self.slots.clear();
        self.pending.clear();
        (self.used, self.write_at) = (0, 0);
    }

    /// A run's triangles as indices into `buf` (after `prepare`).
    fn indices(&self, run: &SurfaceRun, out: &mut Vec<u32>) {
        let Some(&slot) = self.slots.get(&run.root) else { return };
        for m in &run.meshes {
            if let Some((_, base)) = self.entries.get(&(std::sync::Arc::as_ptr(m) as usize, slot)) {
                out.extend(m.indices.iter().map(|i| base + i));
            }
        }
    }
}

/// Appends a mesh's triangles, starting a new batch when the texture changes
/// (so later items stay over earlier ones).
/// Textures egui only knows by bind group (`register_native_texture`
/// keeps no texture): ViewportFrame images (vf_render.rs), with a count
/// bumped each time one is drawn again. Without this a SurfaceGui's or
/// BillboardGui's ViewportFrame drew only its background.
static NATIVE: std::sync::Mutex<Option<std::collections::HashMap<egui::TextureId, (wgpu::Texture, u64)>>> = std::sync::Mutex::new(None);

pub fn register_native(id: egui::TextureId, tex: wgpu::Texture) {
    NATIVE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(id, (tex, 0));
}

pub fn native_changed(id: egui::TextureId) {
    if let Some((_, g)) = NATIVE.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.get_mut(&id)) {
        *g += 1;
    }
}

pub fn unregister_native(id: egui::TextureId) {
    if let Some(m) = NATIVE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        m.remove(&id);
    }
}

fn native(id: egui::TextureId) -> Option<(wgpu::Texture, u64)> {
    NATIVE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&id).cloned()
}

pub fn push(batches: &mut Vec<GuiBatch>, texture: egui::TextureId, vertices: impl IntoIterator<Item = GuiVertex>, indices: &[u32]) {
    push_wrap(batches, texture, false, vertices, indices);
}

/// Returns a finished non-surface `GuiBatch` to `pool` so subsequent frames
/// reuse its `vertices` / `indices` heap buffers instead of reallocating them.
pub fn recycle_batch(pool: &mut Vec<GuiBatch>, mut batch: GuiBatch) {
    const MAX_POOL: usize = 256;
    const MAX_VERTS_CAP: usize = 65_536;
    const MAX_INDICES_CAP: usize = 131_072;
    batch.texture = None;
    batch.wrap = false;
    batch.surface = None;
    batch.vertices.clear();
    batch.indices.clear();
    if batch.vertices.capacity() == 0 && batch.indices.capacity() == 0 {
        return;
    }
    if batch.vertices.capacity() > MAX_VERTS_CAP {
        batch.vertices.shrink_to(MAX_VERTS_CAP);
    }
    if batch.indices.capacity() > MAX_INDICES_CAP {
        batch.indices.shrink_to(MAX_INDICES_CAP);
    }
    if pool.len() < MAX_POOL {
        pool.push(batch);
    }
}

/// Like `push`, reusing a pooled `GuiBatch` allocation when starting a new batch.
pub fn push_pooled(
    batches: &mut Vec<GuiBatch>,
    pool: &mut Vec<GuiBatch>,
    texture: egui::TextureId,
    vertices: impl IntoIterator<Item = GuiVertex>,
    indices: &[u32],
) {
    if batches.last().is_none_or(|b| b.texture != Some(texture) || b.wrap || b.surface.is_some()) {
        let mut b = pool.pop().unwrap_or_default();
        b.texture = Some(texture);
        b.wrap = false;
        b.surface = None;
        b.vertices.clear();
        b.indices.clear();
        batches.push(b);
    }
    let b = batches.last_mut().expect("batch");
    let base = b.vertices.len() as u32;
    b.vertices.extend(vertices);
    b.indices.extend(indices.iter().map(|i| base + i));
}

/// Appends an already-built `GuiBatch` into `batches`, moving its buffers
/// directly when a new batch is needed or merging and recycling into `pool`.
pub fn push_batch(batches: &mut Vec<GuiBatch>, pool: &mut Vec<GuiBatch>, batch: GuiBatch) {
    let Some(texture) = batch.texture else {
        recycle_batch(pool, batch);
        return;
    };
    if batch.surface.is_some() || batch.indices.is_empty() {
        if !batch.is_empty() {
            batches.push(batch);
        } else {
            recycle_batch(pool, batch);
        }
        return;
    }
    if let Some(last) = batches
        .last_mut()
        .filter(|b| b.texture == Some(texture) && b.wrap == batch.wrap && b.surface.is_none())
    {
        let base = last.vertices.len() as u32;
        last.vertices.extend_from_slice(&batch.vertices);
        last.indices.extend(batch.indices.iter().map(|i| base + i));
        recycle_batch(pool, batch);
    } else {
        batches.push(batch);
    }
}

/// `push`, with the texture sampled repeating (`wrap`) or clamped.
pub fn push_wrap(batches: &mut Vec<GuiBatch>, texture: egui::TextureId, wrap: bool, vertices: impl IntoIterator<Item = GuiVertex>, indices: &[u32]) {
    if batches.last().is_none_or(|b| b.texture != Some(texture) || b.wrap != wrap || b.surface.is_some()) {
        batches.push(GuiBatch { texture: Some(texture), wrap, ..Default::default() });
    }
    let b = batches.last_mut().expect("batch");
    let base = b.vertices.len() as u32;
    b.vertices.extend(vertices);
    b.indices.extend(indices.iter().map(|i| base + i));
}

const SHADER: &str = r#"
struct VIn {
    @location(0) ndc: vec2<f32>,
    @location(1) depth: f32,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) world: vec3<f32>,
    @location(5) dist: f32,
    @location(6) normal: vec3<f32>,
    @location(7) look: vec2<f32>,
};
struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) depth: f32,
    @location(3) light: vec3<f32>,
    @location(4) dist: f32,
    // 1 for particles / beams / trails (clip-space input), 0 for GUIs.
    @location(5) @interpolate(flat) fx: f32,
    @location(6) @interpolate(flat) alpha_mul: f32,
    @location(7) uv2: vec2<f32>,
    @location(8) @interpolate(flat) blend: f32,
    @location(9) @interpolate(flat) soft: vec2<f32>,
    // The clip w (view depth) at the pixel, for soft particles; also > 0
    // for SurfaceGuis (`vs_surface`), whose depth is the pixel's own.
    @location(10) vw: f32,
    @location(11) beam_sun: vec3<f32>,
    @location(12) world: vec3<f32>,
    @location(13) beam_grid: f32,
};
// Studio's soft-particle depth texture holds view depth / 500
// (ParticleCustomFS_Soft: depth × 500; ParticleCustomVS_Soft: min(w − ZOffset,
// 500 − fade)).
const SOFT_DEPTH_MAX: f32 = 500.0;
// fog: the scene's (shader.wgsl g.fog: start, end or exp2 terms, mode);
// fog_rgb: its colour, linear; e_on: tone curve e, on, the near plane.
// casc / sphere / rect: the sun's shadow cascades (shader.wgsl g.sun_*);
// sun: x Realistic, y sunDist, z hybridLerpSlope, w shadows on.
// Effects (FxFrame): vp the reverse-Z view-projection, cam the camera (w 1:
// light check), amb (w: local lights), outdoor, lamp (the sun), env:
// effects::SceneLight's terms.
// World GUIs (Studio CB0[13..17] + CB0[21].w): gui_amb (rgb AmbientColor,
// w LightConfig0.w cap), gui_sky (SkyAmbient), gui_lamp0 (Lamp0Color),
// gui_lamp1 (Lamp1Color), gui_sun_dir (-Lamp0Dir).
struct Tone { curve: vec4<f32>, e_on: vec4<f32>, fog: vec4<f32>, fog_rgb: vec4<f32>, casc: array<mat4x4<f32>, 4>, sphere: array<vec4<f32>, 4>, rect: array<vec4<f32>, 4>, grid: vec4<f32>, sun: vec4<f32>,
    vp: mat4x4<f32>, cam: vec4<f32>, amb: vec4<f32>, outdoor: vec4<f32>, lamp: vec4<f32>, env: vec4<f32>, right: vec4<f32>, cam_back: vec4<f32>,
    gui_amb: vec4<f32>, gui_sky: vec4<f32>, gui_lamp0: vec4<f32>, gui_lamp1: vec4<f32>, gui_sun_dir: vec4<f32> };
// render.rs LightRaw / shader.wgsl Light.
struct Light { pos_range: vec4<f32>, color: vec4<f32>, dir: vec4<f32>, extra: vec4<f32>, surface_u: vec4<f32>, surface_v: vec4<f32> };
@group(0) @binding(0) var scene_depth: texture_depth_multisampled_2d;
@group(0) @binding(1) var<uniform> tone: Tone;
@group(0) @binding(2) var sun_atlas: texture_2d<f32>;
@group(0) @binding(3) var sun_grid: texture_3d<f32>;
@group(0) @binding(4) var sun_sampler: sampler;
@group(0) @binding(5) var<storage, read> lights: array<Light>;
// effects::Glass (FxGlass) and each effect's list of the ones in front.
struct Glass { x: vec4<f32>, y: vec4<f32>, z: vec4<f32>, pos: vec4<f32> };
@group(0) @binding(6) var<storage, read> glass: array<Glass>;
@group(0) @binding(7) var<storage, read> glass_idx: array<u32>;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;
// SurfaceGuis' placements this frame (SurfacePlace), by slot.
struct Place { clip: array<vec4<f32>, 3>, rel: array<vec4<f32>, 3> };
@group(0) @binding(8) var<storage, read> places: array<Place>;
// Studio LightMapTexture (s6): 3D voxel local light radiance (rgb * a * 120).
@group(0) @binding(9) var local_grid: texture_3d<f32>;

@vertex
fn vs(v: VIn) -> VOut {
    var o: VOut;
    o.pos = vec4<f32>(v.ndc, 0.5, 1.0);
    o.fx = 0.0;
    o.alpha_mul = 1.0;
    o.uv2 = v.uv;
    o.blend = 0.0;
    o.soft = v.look;
    o.vw = 0.0;
    o.uv = v.uv;
    o.color = v.color;
    o.depth = v.depth;
    let ndotl = dot(v.normal, tone.gui_sun_dir.xyz);
    o.light = tone.gui_lamp0.rgb * clamp(ndotl, 0.0, 1.0) + tone.gui_lamp1.rgb * clamp(-ndotl, 0.0, 1.0);
    o.beam_sun = v.world + v.normal * 6.0;
    o.beam_grid = ndotl;
    o.world = v.world;
    o.dist = v.dist;
    return o;
}

// A SurfaceGui's kept canvas vertex (SurfaceVertex), projected by its
// GUI's placement: clipped at the near plane and interpolated
// perspective-correctly by the GPU (Studio UITransformedLitFogVSShadowed).
struct SurfaceIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) slot: u32,
};
@vertex
fn vs_surface(v: SurfaceIn) -> VOut {
    var o: VOut;
    let s = places[v.slot];
    o.pos = s.clip[0] * v.pos.x + s.clip[1] * v.pos.y + s.clip[2];
    o.vw = o.pos.w;
    o.fx = 0.0;
    o.alpha_mul = 1.0;
    o.uv = v.uv;
    o.uv2 = v.uv;
    o.blend = 0.0;
    o.color = v.color;
    o.depth = 0.0;
    let rel_pos = s.rel[0].xyz * v.pos.x + s.rel[1].xyz * v.pos.y + s.rel[2].xyz;
    let world = tone.cam.xyz + rel_pos;
    let u_len = length(s.rel[0].xyz);
    let v_len = length(s.rel[1].xyz);
    let u_dir = select(vec3<f32>(1.0, 0.0, 0.0), s.rel[0].xyz / u_len, u_len > 1e-8);
    let v_dir = select(vec3<f32>(0.0, -1.0, 0.0), s.rel[1].xyz / v_len, v_len > 1e-8);
    let n_raw = cross(v_dir, u_dir);
    let n_len = length(n_raw);
    let n = select(vec3<f32>(0.0, 0.0, 1.0), n_raw / n_len, n_len > 1e-8);
    let ndotl = dot(n, tone.gui_sun_dir.xyz);
    o.soft = vec2<f32>(s.rel[0].w, s.rel[1].w);
    o.light = tone.gui_lamp0.rgb * clamp(ndotl, 0.0, 1.0) + tone.gui_lamp1.rgb * clamp(-ndotl, 0.0, 1.0);
    o.beam_sun = world + n * 6.0;
    o.beam_grid = ndotl;
    o.world = world;
    o.dist = length(rel_pos);
    return o;
}

// ------------------------------------------------------------ effect light
// effects::SceneLight on the GPU (Studio lights effects on the GPU:
// ParticleLightingVS / FS into the "Emitter Lighting Atlas", TrailFSLight
// at the pixel). Same terms, same order as the CPU reference.

// The light grid at p, trilinear (SceneLight::grid): x skylight, y sun;
// 1 beyond its border or before the first grid.
fn fx_grid(p: vec3<f32>) -> vec2<f32> {
    if (tone.grid.w <= 0.0) { return vec2<f32>(1.0); }
    let q = (p / FX_VOXEL - tone.grid.xyz).xzy / vec3<f32>(textureDimensions(sun_grid));
    if (any(abs(q - vec3<f32>(0.5)) >= vec3<f32>(FX_GRID_BORDER))) { return vec2<f32>(1.0); }
    return textureSampleLevel(sun_grid, sun_sampler, q, 0.0).rg;
}

// One local light without N·L (SceneLight::local).
fn fx_local(l: Light, p: vec3<f32>) -> vec3<f32> {
    let range = l.pos_range.w;
    var source = l.pos_range.xyz;
    if (l.color.w > 1.5) {
        let rel = p - source;
        source += l.surface_u.xyz * clamp(dot(rel, l.surface_u.xyz), -l.surface_u.w, l.surface_u.w)
            + l.surface_v.xyz * clamp(dot(rel, l.surface_v.xyz), -l.surface_v.w, l.surface_v.w);
    }
    let to = source - p;
    let d = length(to);
    let reach = range + FX_LOCAL_REACH;
    if (range <= 0.0 || d >= reach) { return vec3<f32>(0.0); }
    let dir = to / max(d, 1e-4);
    var k = FX_LOCAL_SLOPE * (reach - d);
    if (l.color.w > 0.5) {
        let c = dot(-dir, l.dir.xyz);
        let cone = clamp((c - l.dir.w) / max(1.0 - l.dir.w, 1e-3), 0.0, 1.0);
        k *= select(cone, cone * cone, tone.sun.x >= 0.5);
        if (l.color.w > 1.5 && c < 0.0) { k = 0.0; }
    }
    return l.color.rgb / FX_LIGHT_INTENSITY * k;
}

// The light at p (SceneLight::at): min(ambient + sky + local, cap) per
// channel (ParticleLightingFS), then the sun × the voxel sun.
// Shadowed local lights (`extra.z > 0.5`) are occluded against opaque walls
// using the 3D voxel `local_grid` when `p` is inside its bounds.
fn fx_scene(p: vec3<f32>, g: vec2<f32>) -> vec3<f32> {
    var c = tone.amb.rgb + tone.outdoor.rgb * g.x + tone.env.rgb * g.x;
    let n = u32(tone.amb.w);
    var unshadowed = vec3<f32>(0.0);
    var shadowed = vec3<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        let l = lights[i];
        let contrib = fx_local(l, p);
        if (l.extra.z > 0.5) {
            shadowed += contrib;
        } else {
            unshadowed += contrib;
        }
    }
    if (any(shadowed > vec3<f32>(0.0)) && tone.grid.w > 0.0) {
        let q = (p * 0.25 - tone.grid.xyz).xzy / vec3<f32>(textureDimensions(local_grid));
        if (all(abs(q - vec3<f32>(0.5)) < vec3<f32>(FX_GRID_BORDER))) {
            let lm = textureSampleLevel(local_grid, sun_sampler, q, 0.0);
            let grid_local = lm.rgb * (lm.a * 120.0);
            // Gate shadowed lights by voxel wall-occluded radiance so lights behind walls don't leak.
            shadowed = min(shadowed, grid_local * 1.25);
        }
    }
    c += unshadowed + shadowed;
    return min(c, vec3<f32>(FX_LIGHT_CAP)) + tone.lamp.rgb * g.y;
}

// Look::light: Brightness × (1 − w) + the scene's light × w.
fn fx_look(look: vec4<f32>, lit: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(look.x) + lit * look.y;
}

// RUSTUDIO_FX_LIGHT_CHECK: the CPU's light against the GPU's.
fn fx_checked(o: ptr<function, VOut>, gpu: vec3<f32>, cpu: vec3<f32>) {
    if (tone.cam.w > 0.5 && any(abs(gpu - cpu) > vec3<f32>(2e-3) + abs(cpu) * 2e-3)) {
        (*o).color = vec4<f32>(1.0, 0.0, 1.0, 1.0);
        (*o).light = vec3<f32>(1.0);
        (*o).beam_sun = vec3<f32>(0.0);
        (*o).uv = vec2<f32>(FX_WHITE_UV);
        (*o).uv2 = vec2<f32>(FX_WHITE_UV);
    }
}

// Whether the segment from o (length len along unit d) enters the box
// (effects::Glass::hit).
fn fx_hit(g: Glass, o: vec3<f32>, d: vec3<f32>, len: f32) -> bool {
    let rel = o - g.pos.xyz;
    let lo = vec3<f32>(dot(g.x.xyz, rel), dot(g.y.xyz, rel), dot(g.z.xyz, rel));
    let ld = vec3<f32>(dot(g.x.xyz, d), dot(g.y.xyz, d), dot(g.z.xyz, d));
    let half = vec3<f32>(g.x.w, g.y.w, g.z.w);
    var t0 = 0.0;
    var t1 = len;
    for (var i = 0; i < 3; i++) {
        if (abs(ld[i]) < 1e-6) {
            if (abs(lo[i]) > half[i]) { return false; }
        } else {
            let a = (-half[i] - lo[i]) / ld[i];
            let b = (half[i] - lo[i]) / ld[i];
            t0 = max(t0, min(a, b));
            t1 = min(t1, max(a, b));
            if (t0 > t1) { return false; }
        }
    }
    return true;
}

// How much of an effect at p shows through the glass in front of it
// (GlassSet::transmit; Studio sorts see-through parts and effects together).
fn fx_transmit(p: vec3<f32>, list: vec2<u32>) -> f32 {
    var t = 1.0;
    if (list.y == 0u) { return t; }
    let seg = p - tone.cam.xyz;
    let len = length(seg);
    let d = seg / max(len, 1e-6);
    for (var i = 0u; i < list.y; i++) {
        let g = glass[glass_idx[list.x + i]];
        if (fx_hit(g, tone.cam.xyz, d, len)) { t *= 1.0 - g.pos.w; }
    }
    return t;
}

fn fx_clip(p: vec3<f32>) -> vec4<f32> {
    var c = tone.vp * vec4<f32>(p - tone.cam.xyz, 1.0);
    if (c.w == 0.0) { c.w = -1e-6; }
    return c;
}

fn toward_cam(p: vec3<f32>) -> vec3<f32> {
    let d = tone.cam.xyz - p;
    let l = length(d);
    return select(vec3<f32>(0.0), d / l, l > 0.0);
}

struct StripIn {
    @location(0) pos: vec3<f32>,
    @location(1) zoff: f32,
    @location(2) at: vec3<f32>,
    @location(3) color: vec4<f32>,
    @location(4) uv: vec2<f32>,
    @location(5) look: vec4<f32>,
    @location(6) check: vec3<f32>,
    @location(7) glass: vec2<u32>,
    @location(8) face: vec4<f32>,
    @location(9) scroll: f32,
};

// Beams, trails and constraints (TrailVSLightUnified): world position, the
// row moved ZOffset toward the camera, lit at the row's centre.
@vertex
fn vs_strip(v: StripIn) -> VOut {
    var o: VOut;
    var p = v.pos;
    var at = v.at;
    if (v.face.w != 0.0) {
        // FaceCamera: across tangent × (camera − p), else the camera's right
        // (glam normalize_or).
        let c = cross(v.face.xyz, tone.cam.xyz - p);
        let rcp = 1.0 / length(c);
        let side = select(tone.right.xyz, c * rcp, rcp > 0.0 && rcp < 3.0e38);
        p += side * v.face.w;
    }
    if (v.zoff != 0.0) {
        let s = toward_cam(at) * v.zoff;
        p += s;
        at += s;
    }
    let c = fx_clip(p);
    o.pos = c;
    o.depth = c.z;
    o.vw = c.w;
    o.fx = 1.0;
    o.alpha_mul = v.look.w;
    o.uv = vec2<f32>(v.uv.x, v.uv.y - v.scroll);
    o.uv2 = o.uv;
    o.blend = 0.0;
    o.soft = vec2<f32>(0.0);
    let t = fx_transmit(at, v.glass);
    // Unpremultiplied vertex colour; glass dims alpha only (TrailFSLight).
    o.color = vec4<f32>(v.color.rgb, v.color.a * t);
    o.dist = length(p - tone.cam.xyz);
    o.world = p;
    o.beam_sun = vec3<f32>(0.0);
    o.beam_grid = 0.0;
    if (v.look.y > 0.0) {
        let g = fx_grid(at);
        o.light = fx_look(v.look, fx_scene(at, g));
        if (v.look.z > 1.5) {
            // TrailFSLight: Lamp0 × the sun's visibility per pixel (beam_light).
            o.beam_sun = tone.lamp.rgb * v.look.y;
            o.beam_grid = g.y;
        }
    } else {
        o.light = vec3<f32>(v.look.x);
    }
    fx_checked(&o, o.light * t, v.check);
    return o;
}

struct ParticleIn {
    @location(0) centre: vec3<f32>,
    @location(1) zoffset: f32,
    @location(2) e1: vec3<f32>,
    @location(3) soft: f32,
    @location(4) e2: vec3<f32>,
    @location(5) blend: f32,
    @location(6) uv0: vec2<f32>,
    @location(7) uv1: vec2<f32>,
    @location(8) cell: vec2<f32>,
    @location(9) color: vec4<f32>,
    @location(11) look: vec4<f32>,
    @location(12) check: vec3<f32>,
    @location(13) glass: vec2<u32>,
};

// Particles (ParticleCustomVS): the quad made from the particle, six
// vertices per instance; ZOffset moves the depth only; lit once, at the
// centre FX_LIGHT_TOWARD_CAMERA toward the camera (ParticleLightingVS).
@vertex
fn vs_particle(v: ParticleIn, @builtin(vertex_index) vi: u32) -> VOut {
    var o: VOut;
    var corners = array<u32, 6>(0u, 1u, 2u, 0u, 2u, 3u);
    let k = corners[vi];
    let cx = select(-1.0, 1.0, k == 1u || k == 2u);
    let cy = select(-1.0, 1.0, k >= 2u);
    let p = v.centre + (v.e1 * cx + v.e2 * cy);
    let c = fx_clip(p);
    var z = c.z;
    if (v.zoffset != 0.0) {
        // ParticleCustomVS: offset along CB0[10] (camera +Z = -view.forward).
        let q = (p - tone.cam.xyz) + tone.cam_back.xyz * v.zoffset;
        let cz = tone.vp * vec4<f32>(q, 1.0);
        if (abs(cz.w) > 1e-6) { z = cz.z * c.w / cz.w; }
    }
    o.pos = vec4<f32>(c.xy, z, c.w);
    o.depth = z;
    o.vw = c.w;
    o.fx = 1.0;
    o.alpha_mul = v.look.w;
    let corner = vec2<f32>((cx + 1.0) * 0.5, 1.0 - (cy + 1.0) * 0.5) * v.cell;
    o.uv = v.uv0 + corner;
    o.uv2 = v.uv1 + corner;
    o.blend = v.blend;
    o.soft = vec2<f32>(v.soft, select(0.0, v.zoffset, v.soft > 0.0));
    let t = fx_transmit(v.centre, v.glass);
    // Unpremultiplied vertex colour; glass dims alpha only (ParticleCustomFS).
    o.color = vec4<f32>(v.color.rgb, v.color.a * t);
    // Precompute fog keep factor (1 - fog) per vertex so particle fragment
    // shaders avoid running exp2() on every pixel of huge close-up quads.
    o.dist = 1.0 - fog_amount(length(p - tone.cam.xyz));
    o.world = p;
    o.beam_sun = vec3<f32>(0.0);
    o.beam_grid = 0.0;
    if (v.look.y > 0.0) {
        let at = v.centre + toward_cam(v.centre) * FX_LIGHT_TOWARD_CAMERA;
        o.light = fx_look(v.look, fx_scene(at, fx_grid(at)));
    } else {
        o.light = vec3<f32>(v.look.x);
    }
    fx_checked(&o, o.light * t, v.check);
    return o;
}

// Legacy Sparkles (ParticleCurveVS): unlit, color_curve(t) * SparkleColor in
// v.look.xyz and Params.y (0.6) in v.look.w; no soft-particle fade.
@vertex
fn vs_sparkles(v: ParticleIn, @builtin(vertex_index) vi: u32) -> VOut {
    var o: VOut;
    var corners = array<u32, 6>(0u, 1u, 2u, 0u, 2u, 3u);
    let k = corners[vi];
    let cx = select(-1.0, 1.0, k == 1u || k == 2u);
    let cy = select(-1.0, 1.0, k >= 2u);
    let p = v.centre + (v.e1 * cx + v.e2 * cy);
    let c = fx_clip(p);
    var z = c.z;
    if (v.zoffset != 0.0) {
        let q = (p - tone.cam.xyz) + tone.cam_back.xyz * v.zoffset;
        let cz = tone.vp * vec4<f32>(q, 1.0);
        if (abs(cz.w) > 1e-6) { z = cz.z * c.w / cz.w; }
    }
    o.pos = vec4<f32>(c.xy, z, c.w);
    o.depth = z;
    o.vw = c.w;
    o.fx = 1.0;
    o.alpha_mul = v.look.w;
    let corner = vec2<f32>((cx + 1.0) * 0.5, 1.0 - (cy + 1.0) * 0.5) * v.cell;
    o.uv = v.uv0 + corner;
    o.uv2 = o.uv;
    o.blend = 0.0;
    o.soft = vec2<f32>(v.soft, select(0.0, v.zoffset, v.soft > 0.0));
    let t = fx_transmit(v.centre, v.glass);
    o.color = vec4<f32>(v.color.rgb, v.color.a * t);
    o.dist = 1.0 - fog_amount(length(p - tone.cam.xyz));
    o.world = p;
    o.beam_sun = vec3<f32>(0.0);
    o.beam_grid = 0.0;
    o.light = v.look.xyz;
    return o;
}

// A world GUI pixel's reverse-Z depth: its vertices' (billboards: the
// anchor's), or for a SurfaceGui (`vs_surface`) the pixel's own.
fn gui_depth(in: VOut) -> f32 {
    return select(in.depth, in.pos.z, in.vw > 0.0);
}

// shader.wgsl fog_amount: Lighting's FogStart / FogEnd fog (exp2, not linear),
// under water Studio's exp2, or Atmosphere's exp2 (fog.z 3).
fn fog_amount(d: f32) -> f32 {
    if (tone.fog.z < 0.5) {
        return 0.0;
    }
    if (tone.fog.z > 2.5) {
        return 1.0 - clamp(exp2(tone.fog.x - tone.fog.y * d), 0.0, 1.0);
    }
    if (tone.fog.z > 1.5) {
        return 1.0 - clamp(exp2(tone.fog.x - tone.fog.y * d) - 1.0, 0.0, 1.0);
    }
    return 1.0 - clamp(exp2((tone.fog.y - d) / max(tone.fog.y - tone.fog.x, 1e-3)) - 1.0, 0.0, 1.0);
}

// The scene's tone curve y = x(ax+b)/(x(ax+c)+d)·e with a..e from
// mech::TONE_CURVE_DEFAULT, matching postfx.wgsl apply_tonemap (Default):
// display-referred, no sqrt after. With the curve off, sqrt(clamp(x)).
fn tonemap(x: vec3<f32>) -> vec3<f32> {
    let y = max(x, vec3<f32>(0.0));
    if (tone.e_on.y > 0.5) {
        let a = tone.curve.x; let b = tone.curve.y; let c = tone.curve.z; let d = tone.curve.w;
        return clamp(y * (a * y + b) / (y * (a * y + c) + d) * tone.e_on.x, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return sqrt(clamp(y, vec3<f32>(0.0), vec3<f32>(1.0)));
}

// EVSM shadow cascade visibility at `world`; returns < 0.0 if outside all tiles.
fn evsm_shadow(world: vec3<f32>) -> f32 {
    let d0 = world - tone.sphere[0].xyz;
    let d1 = world - tone.sphere[1].xyz;
    let d2 = world - tone.sphere[2].xyz;
    var i = 3;
    if (dot(d0, d0) < tone.sphere[0].w) {
        i = 0;
    } else if (dot(d1, d1) < tone.sphere[1].w) {
        i = 1;
    } else if (dot(d2, d2) < tone.sphere[2].w) {
        i = 2;
    }
    let p = tone.casc[i] * vec4<f32>(world - tone.sphere[i].xyz, 1.0);
    if (all(p.xy > vec2<f32>(0.0)) && all(p.xy < vec2<f32>(1.0))) {
        let r = tone.rect[i];
        let m = textureSampleLevel(sun_atlas, sun_sampler, r.xy + p.xy * r.zw, 0.0);
        let z = 2.0 * p.z - 1.0;
        let ep = exp(EVSM_POS_EXP * z);
        let en = -exp(-EVSM_NEG_EXP * z);
        let mv = vec2<f32>(EVSM_POS_EXP, EVSM_NEG_EXP) * EVSM_SHADOW_BIAS * vec2<f32>(ep, en);
        let vp = max(m.y - m.x * m.x, mv.x * mv.x);
        let dp = ep - m.x;
        let vn = max(m.w - m.z * m.z, mv.y * mv.y);
        let dn = en - m.z;
        let pp = select(clamp((vp / (vp + dp * dp) - EVSM_BLEED_CUT) / (1.0 - EVSM_BLEED_CUT), 0.0, 1.0), 1.0, ep <= m.x);
        let pn = select(clamp((vn / (vn + dn * dn) - EVSM_BLEED_CUT) / (1.0 - EVSM_BLEED_CUT), 0.0, 1.0), 1.0, en <= m.z);
        return min(pp, pn);
    }
    return -1.0;
}

// Per-fragment world GUI lighting:
// - in.soft.x    = sqrt(LightInfluence)
// - in.soft.y    = Brightness
// - in.light     = Lamp0Color * max(NdotL, 0) + Lamp1Color * max(-NdotL, 0) (VARYING2)
// - in.beam_sun  = world + Normal * 6.0 (VARYING3 source)
// - in.world     = world (VARYING4.xyz)
// - in.beam_grid = NdotL (VARYING4.w)
fn gui_lit_color(in: VOut, albedo_lin: vec3<f32>) -> vec3<f32> {
    let sqrt_li = in.soft.x;
    let unlit = albedo_lin * in.soft.y;
    if (sqrt_li <= 0.0) {
        return unlit;
    }
    var sky = vec2<f32>(1.0);
    var local_light = vec3<f32>(0.0);
    if (tone.grid.w > 0.0) {
        let q = (in.beam_sun * 0.25 - tone.grid.xyz).xzy / vec3<f32>(textureDimensions(sun_grid));
        if (all(abs(q - vec3<f32>(0.5)) < vec3<f32>(FX_GRID_BORDER))) {
            sky = textureSampleLevel(sun_grid, sun_sampler, q, 0.0).rg;
            let lm = textureSampleLevel(local_grid, sun_sampler, q, 0.0);
            local_light = lm.rgb * (lm.a * 120.0);
        }
    }
    var sun_vis = sky.y;
    if (in.beam_grid * tone.sun.w > 0.0) {
        let mapped = evsm_shadow(in.world);
        if (mapped >= 0.0) {
            sun_vis = mix(mapped, sky.y, clamp((in.dist - tone.sun.y) * tone.sun.z, 0.0, 1.0));
        }
    }
    let indirect = min(local_light + tone.gui_amb.rgb + tone.gui_sky.rgb * sky.x, vec3<f32>(tone.gui_amb.w));
    let lit = (indirect + in.light * sun_vis) * albedo_lin;
    return mix(unlit, lit, sqrt_li);
}

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    // (sampled first: textureSample needs uniform control flow)
    // FlipbookBlendFrames: the two frames' premultiplied texels mixed
    // (ParticleCustomFS; egui's textures are premultiplied already).
    let t = mix(textureSample(tex, samp, in.uv), textureSample(tex, samp, in.uv2), in.blend);
    let g = in.color * t;
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    // Studio lights world GUIs in the scene: the colour as linear light ×
    // the GUI's light factor, through the tone curve, back to display.
    var c = g;
    if (g.a > 0.0) {
        let albedo_lin = (g.rgb / g.a) * (g.rgb / g.a);
        if (in.fx > 0.5) {
            let lin = albedo_lin * in.light;
            // Studio's ParticleCustomFS / TrailFSLight (round 25): fog fades
            // the effect out (alpha × the fog factor) instead of tinting it,
            // and LightEmission scales only the alpha.
            var a = g.a * (1.0 - fog_amount(in.dist));
            // Soft particles (ParticleCustomFS_Soft, camera-facing ones):
            // faded by how far the scene behind is, over the particle's
            // half size. Reverse-Z infinite: view depth = near / depth.
            if (in.soft.x > 0.0) {
                let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
                let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
                a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
            }
            // Studio blends before its tone curve: the curve of the
            // premultiplied colour (exact over black and when opaque;
            // effects place: red at Transparency 0.5, LightEmission 1 reads
            // 166 in Studio, 126 as tone(c) × a).
            c = vec4<f32>(tonemap(lin * a * a), a * in.alpha_mul);
        } else {
            // World GUI: lit, fogged, then exposed & tone-mapped.
            var lin = gui_lit_color(in, albedo_lin);
            lin = mix(lin, tone.fog_rgb.rgb, fog_amount(in.dist));
            c = vec4<f32>(tonemap(lin * (tone.fog_rgb.w * 4.0)) * g.a, g.a);
        }
    }
    // (effects: their own clip z / w)
    let depth = select(gui_depth(in), in.pos.z, in.fx > 0.5);
    // Reverse-Z: nearer is larger. A sliver of slack: a SurfaceGui lies on
    // its part's face.
    if (depth < s * (1.0 - 0.0015)) {
        discard;
    }
    return c;
}

// Effects into the scene's light, blended as Studio blends them (round 27):
// in a buffer holding the square root of linear light (WorldGuiPass::effects
// fills it from the scene's HDR image and squares it back), before the tone
// curve and the bloom. ParticleCustomFS: rgb = sqrt(clamp(lin)) × alpha,
// alpha × (1 − LightEmission). Overlapping additive particles add up in
// that space; tone-mapping each one first (round 25) crushed them in the
// curve's toe.
// As Studio's lit trail shader: Lamp0 alone is cut by the
// sun's visibility, the parts' own (shader.wgsl sun_shadow): the shadow
// cascade whose sphere holds the pixel, its EVSM moments tested with
// Chebyshev on both warps, handed to the voxel sun (light grid .y) past
// sunDist. Skylight, local light and the effect's own parameters stay.
fn beam_light(in: VOut) -> vec3<f32> {
    if (!any(in.beam_sun > vec3<f32>(0.0))) { return in.light; }
    var visible = -1.0;
    if (tone.sun.w > 0.5) {
        visible = evsm_shadow(in.world);
    }
    var voxel = 1.0;
    let q = (in.world * 0.25 - tone.grid.xyz).xzy / vec3<f32>(textureDimensions(sun_grid));
    if (tone.grid.w > 0.0 && all(abs(q - vec3<f32>(0.5)) < vec3<f32>(0.4921875))) {
        voxel = textureSampleLevel(sun_grid, samp, q, 0.0).g;
    }
    var visibility = voxel;
    if (visible >= 0.0) {
        visibility = select(voxel * visible,
            mix(visible, voxel, clamp((in.dist - tone.sun.y) * tone.sun.z, 0.0, 1.0)), tone.sun.x > 0.5);
    }
    return max(in.light + in.beam_sun * (visibility - in.beam_grid), vec3<f32>(0.0));
}

// Studio's effects buffer is R10G10B10A2_UNORM holding
// e = sqrt(clamp(L * 0.25 * exposure, 0, 1)) (CB0[20].y = tone.fog_rgb.w).
// Hardware One / OneMinusSrcAlpha blending clamps e to [0, 1] after every
// particle draw, preventing unbounded additive bloom explosions.

@fragment
fn fs_fx_gui(in: VOut) -> @location(0) vec4<f32> {
    let t = textureSample(tex, samp, in.uv);
    let g = in.color * t;
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (g.a <= 0.0 || gui_depth(in) < s * (1.0 - 0.0015)) {
        discard;
    }
    // Premultiplied egui texture -> linear albedo ->
    // LightGrid/LocalGrid/EVSM/Lamp0+Lamp1/Brightness/sqrt(LightInfluence) ->
    // fog -> R10G10B10A2 sqrt scene encoding (before Bloom & Tonemap).
    var lin = gui_lit_color(in, (g.rgb / g.a) * (g.rgb / g.a));
    lin = mix(lin, tone.fog_rgb.rgb, fog_amount(in.dist));
    let enc = sqrt(clamp(max(lin, vec3<f32>(0.0)) * tone.fog_rgb.w, vec3<f32>(0.0), vec3<f32>(1.0)));
    return vec4<f32>(enc * g.a, g.a);
}

// Studio's TrailFSLight (Beams & Trails): straight RGBA texture, unpremultiplied
// vertex colour, texture alpha multiplied outside the scene-encoding clamp.
@fragment
fn fs_fx_strip(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    let base_a = in.color.a * f0.a;
    if (base_a <= 0.0 || in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    let c = f0.rgb * in.color.rgb;
    let lin = c * c * beam_light(in);
    let a = base_a * (1.0 - fog_amount(in.dist));
    let enc = sqrt(clamp(max(lin, vec3<f32>(0.0)) * tone.fog_rgb.w, vec3<f32>(0.0), vec3<f32>(1.0)));
    return vec4<f32>(enc * a, a * in.alpha_mul);
}

// Studio's ParticleCustomFS / ParticleCustomFS_Soft: straight RGBA texture,
// premultiplied after trilinear filtering and BEFORE squaring/clamping to
// R10G10B10A2 scene encoding.
@fragment
fn fs_fx_particle(in: VOut) -> @location(0) vec4<f32> {
    let dx = dpdx(in.uv);
    let dy = dpdy(in.uv);
    let f0 = textureSampleGrad(tex, samp, in.uv, dx, dy);
    var f1 = f0;
    if (in.blend > 0.0) {
        f1 = textureSampleGrad(tex, samp, in.uv2, dx, dy);
    }
    let tex_a = mix(f0.a, f1.a, in.blend);
    var v_a = in.color.a * in.dist;
    if (v_a * tex_a <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    if (in.soft.x > 0.0) {
        let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
        let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
        v_a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
    }
    let c = mix(f0.rgb * f0.a, f1.rgb * f1.a, in.blend) * in.color.rgb;
    let lin = c * c * in.light;
    let enc = sqrt(clamp(max(lin, vec3<f32>(0.0)) * tone.fog_rgb.w, vec3<f32>(0.0), vec3<f32>(1.0)));
    return vec4<f32>(enc * v_a, v_a * tex_a * in.alpha_mul);
}

// Studio's ParticleCurveCrazySparklesFS (Sparkles): straight RGBA sparkles_main.dds
// where RGB is a soft white glow and A is a crisp 8-point star; A < 0.5 scales
// tint by 2*A (sharp coloured arms), A >= 0.5 lerps tint toward RGB (solid white
// star core); alpha scaled by Params.y = 0.6.
@fragment
fn fs_fx_sparkles(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    let f2 = f0.a;
    if (in.color.a * f2 <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    let f1 = in.light;
    let f3 = f2 * 2.0;
    let f7 = select(mix(f1, f0.rgb, vec3<f32>(f3 - 1.0)), f1 * f3, f2 < 0.5);
    let f11 = f7 * in.color.a;
    let f15 = sqrt(clamp((f11 * f11) * tone.fog_rgb.w, vec3<f32>(0.0), vec3<f32>(1.0)));
    let f19 = in.dist;
    return vec4<f32>(f15 * f19, (in.alpha_mul * f2) * (in.color.a * f19));
}

// Studio's ParticleCurveAddFS / ParticleCurveAddFS_Soft (Fire sparks &
// ForceField vortex/sparkles): col = (tex.rgb + colorCurve.rgb) * ModulateColor.rgb.
// `in.color.rgb` carries `colorCurve(t)`, `in.light` carries `ModulateColor.rgb`,
// and `in.alpha_mul` selects BlendMode 1 (ONE, ONE -> enc * a, Fire sparks)
// vs BlendMode 5 (SRC_ALPHA, ONE -> enc * a * a, ForceField).
@fragment
fn fs_fx_curve_add(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    var a = f0.a * in.color.a * in.dist;
    if (a <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    if (in.soft.x > 0.0) {
        let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
        let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
        a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
    }
    let col = (f0.rgb + in.color.rgb) * in.light;
    let enc = sqrt(clamp((col * col) * tone.fog_rgb.w, vec3<f32>(0.0), vec3<f32>(1.0)));
    let scale = select(a, a * a, in.alpha_mul > 0.5);
    return vec4<f32>(enc * scale, 0.0);
}

// Studio's ParticleCurveCrazyFS / ParticleCurveCrazyFS_Soft (Fire flames &
// ForceField glow): col = tex.rgb * ModulateColor.rgb (full f32 in `in.light`
// so Fire's 4x boost saturates hot cores without u8 clamping), squared &
// clamped to scene encoding before multiplying by alpha; output alpha scaled
// by Params.y = 1 - LightEmission (0.4 for Fire flames, 0.15 for ForceField glow).
@fragment
fn fs_fx_curve_crazy(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    var a = f0.a * in.color.a * in.dist;
    if (a <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    if (in.soft.x > 0.0) {
        let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
        let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
        a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
    }
    let col = f0.rgb * in.light;
    let enc = sqrt(clamp((col * col) * tone.fog_rgb.w, vec3<f32>(0.0), vec3<f32>(1.0)));
    return vec4<f32>(enc * a, a * in.alpha_mul);
}

// Studio's ParticleCurveModulateFS / ParticleCurveModulateFS_Soft (Smoke):
// straight RGBA texture multiplied by colorCurve * Smoke.Color, squared and
// lit in linear space (LightInfluence = 1.0 via vs_particle), clamped to
// scene encoding BEFORE premultiplying by alpha = tex.a * fade * Opacity * fog * soft.
@fragment
fn fs_fx_curve_modulate(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    var a = f0.a * in.color.a * in.dist;
    if (a <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    if (in.soft.x > 0.0) {
        let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
        let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
        a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
    }
    let c = f0.rgb * in.color.rgb;
    let lin = c * c * in.light;
    let enc = sqrt(clamp(max(lin, vec3<f32>(0.0)) * tone.fog_rgb.w, vec3<f32>(0.0), vec3<f32>(1.0)));
    return vec4<f32>(enc * a, a * in.alpha_mul);
}

// Direct-to-HDR fallback entry points used when VRAM is too tight to allocate
// the intermediate R10G10B10A2 sqrt-blend target: keeps all particles, beams,
// trails, sparkles, and world GUIs rendering with zero extra target VRAM.
@fragment
fn fs_hdr_gui(in: VOut) -> @location(0) vec4<f32> {
    let t = textureSample(tex, samp, in.uv);
    let g = in.color * t;
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (g.a <= 0.0 || gui_depth(in) < s * (1.0 - 0.0015)) {
        discard;
    }
    var lin = gui_lit_color(in, (g.rgb / g.a) * (g.rgb / g.a));
    lin = mix(lin, tone.fog_rgb.rgb, fog_amount(in.dist));
    let cap = 1.0 / max(tone.fog_rgb.w, 1e-6);
    let out_c = clamp(lin, vec3<f32>(0.0), vec3<f32>(cap));
    return vec4<f32>(out_c * g.a, g.a);
}

@fragment
fn fs_hdr_strip(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    let base_a = in.color.a * f0.a;
    if (base_a <= 0.0 || in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    let c = f0.rgb * in.color.rgb;
    let lin = c * c * beam_light(in);
    let a = base_a * (1.0 - fog_amount(in.dist));
    let cap = 1.0 / max(tone.fog_rgb.w, 1e-6);
    let out_c = clamp(lin, vec3<f32>(0.0), vec3<f32>(cap));
    return vec4<f32>(out_c * a, a * in.alpha_mul);
}

@fragment
fn fs_hdr_particle(in: VOut) -> @location(0) vec4<f32> {
    let dx = dpdx(in.uv);
    let dy = dpdy(in.uv);
    let f0 = textureSampleGrad(tex, samp, in.uv, dx, dy);
    var f1 = f0;
    if (in.blend > 0.0) {
        f1 = textureSampleGrad(tex, samp, in.uv2, dx, dy);
    }
    let tex_a = mix(f0.a, f1.a, in.blend);
    var v_a = in.color.a * in.dist;
    if (v_a * tex_a <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    if (in.soft.x > 0.0) {
        let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
        let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
        v_a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
    }
    let c = mix(f0.rgb * f0.a, f1.rgb * f1.a, in.blend) * in.color.rgb;
    let lin = c * c * in.light;
    let cap = 1.0 / max(tone.fog_rgb.w, 1e-6);
    let out_c = clamp(lin, vec3<f32>(0.0), vec3<f32>(cap));
    return vec4<f32>(out_c * v_a, v_a * tex_a * in.alpha_mul);
}

@fragment
fn fs_hdr_sparkles(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    let f2 = f0.a;
    if (in.color.a * f2 <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    let f1 = in.light;
    let f3 = f2 * 2.0;
    let f7 = select(mix(f1, f0.rgb, vec3<f32>(f3 - 1.0)), f1 * f3, f2 < 0.5);
    let f11 = f7 * in.color.a;
    let cap = 1.0 / max(tone.fog_rgb.w, 1e-6);
    let out_c = clamp(f11 * f11, vec3<f32>(0.0), vec3<f32>(cap));
    let f19 = in.dist;
    return vec4<f32>(out_c * f19, (in.alpha_mul * f2) * (in.color.a * f19));
}

@fragment
fn fs_hdr_curve_add(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    var a = f0.a * in.color.a * in.dist;
    if (a <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    if (in.soft.x > 0.0) {
        let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
        let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
        a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
    }
    let col = (f0.rgb + in.color.rgb) * in.light;
    let cap = 1.0 / max(tone.fog_rgb.w, 1e-6);
    let out_c = clamp(col * col, vec3<f32>(0.0), vec3<f32>(cap));
    let scale = select(a, a * a, in.alpha_mul > 0.5);
    return vec4<f32>(out_c * scale, 0.0);
}

@fragment
fn fs_hdr_curve_crazy(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    var a = f0.a * in.color.a * in.dist;
    if (a <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    if (in.soft.x > 0.0) {
        let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
        let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
        a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
    }
    let col = f0.rgb * in.light;
    let cap = 1.0 / max(tone.fog_rgb.w, 1e-6);
    let out_c = clamp(col * col, vec3<f32>(0.0), vec3<f32>(cap));
    return vec4<f32>(out_c * a, a * in.alpha_mul);
}

@fragment
fn fs_hdr_curve_modulate(in: VOut) -> @location(0) vec4<f32> {
    let f0 = textureSample(tex, samp, in.uv);
    var a = f0.a * in.color.a * in.dist;
    if (a <= 1e-4) {
        discard;
    }
    let s = textureLoad(scene_depth, vec2<i32>(floor(in.pos.xy)), 0);
    if (in.pos.z < s * (1.0 - 0.0015)) {
        discard;
    }
    if (in.soft.x > 0.0) {
        let sd = select(SOFT_DEPTH_MAX, min(tone.e_on.z / max(s, 1e-9), SOFT_DEPTH_MAX), s > 0.0);
        let pd = min(in.vw - in.soft.y, SOFT_DEPTH_MAX - 1.0 / in.soft.x);
        a *= clamp(abs(sd - pd) * in.soft.x, 0.0, 1.0);
    }
    let c = f0.rgb * in.color.rgb;
    let lin = c * c * in.light;
    let cap = 1.0 / max(tone.fog_rgb.w, 1e-6);
    let out_c = clamp(max(lin, vec3<f32>(0.0)), vec3<f32>(0.0), vec3<f32>(cap));
    return vec4<f32>(out_c * a, a * in.alpha_mul);
}
"#;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TextureRevision {
    Static,
    Atlas(u64),
    Native(u64),
    UntrackedAtlas(u64),
}

/// The sun's shadow cascades as the beams' shader reads them
/// (render.rs Globals sun_casc / sun_sphere / sun_rect).
#[derive(Clone, Copy, Default)]
pub struct SunCascades {
    pub local: [[[f32; 4]; 4]; 4],
    pub sphere: [[f32; 4]; 4],
    pub rect: [[f32; 4]; 4],
}

pub struct WorldGuiPass {
    tone_buf: wgpu::Buffer,
    staging: wgpu::util::StagingBelt,
    /// The sun's shadow cascades (sun_shadow.rs): the EVSM atlas.
    pub sun_atlas: wgpu::TextureView,
    sun_sampler: wgpu::Sampler,
    pub sun_grid: wgpu::TextureView,
    pub local_grid: wgpu::TextureView,
    pub lightgrid: [f32; 4],
    pub sun_params: [f32; 4],
    pub sun_cascades: SunCascades,
    pub gui_lighting: GuiLighting,
    pipeline: wgpu::RenderPipeline,
    depth_bgl: wgpu::BindGroupLayout,
    depth_binding: Option<DepthBinding>,
    tex_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Repeating, for beams' and trails' tiled textures (round 25).
    sampler_wrap: wgpu::Sampler,
    /// Effects' textures with mip levels (Studio samples particle, beam and
    /// trail images mipmapped: far or small particles are the image's
    /// average, not a sparse sample of its texels), made from egui's copy
    /// on first use. Keyed by egui's texture; the copy, its view, and the
    /// frame each was last used (and, for the font atlas, refilled).
    mips: std::collections::HashMap<wgpu::Texture, (wgpu::Texture, wgpu::TextureView, u64, TextureRevision)>,
    /// Static textures' mip copies being made on another thread (receiver + reserved bytes).
    mips_making: std::collections::HashMap<wgpu::Texture, (std::sync::mpsc::Receiver<(wgpu::Texture, wgpu::TextureView)>, usize)>,
    /// they may be destroyed).
    mips_release: std::collections::VecDeque<(wgpu::Texture, bool)>,
    mip_pipeline: wgpu::RenderPipeline,
    mip_bgl: wgpu::BindGroupLayout,
    mip_sampler: wgpu::Sampler,
    sampler_mip: wgpu::Sampler,
    sampler_mip_wrap: wgpu::Sampler,
    frame: u64,
    /// Effects (`effects`): their pipeline into the square-root buffer,
    /// the fill / square-back passes, and the buffer sized to the view.
    fx_pipeline: wgpu::RenderPipeline,
    /// Effects (FxFrame): beams / trails, particles, legacy sparkles, and
    /// legacy curve particles (additive, premultiplied crazy, lit modulate).
    strip_pipeline: wgpu::RenderPipeline,
    particle_pipeline: wgpu::RenderPipeline,
    sparkles_pipeline: wgpu::RenderPipeline,
    curve_add_pipeline: wgpu::RenderPipeline,
    curve_crazy_pipeline: wgpu::RenderPipeline,
    curve_modulate_pipeline: wgpu::RenderPipeline,
    /// SurfaceGuis kept on the GPU (`SurfaceRun`): their pipelines into the
    /// shown view (`draw`) and the R10G10B10A2 scene buffer (`effects`); the
    /// kept meshes; and the frame's placements (a storage binding: never
    /// empty).
    surface_pipelines: [wgpu::RenderPipeline; 2],
    surface: SurfaceStore,
    places: wgpu::Buffer,
    /// The frame's local lights (render.rs lights_buf) and how many.
    pub lights: wgpu::Buffer,
    pub n_lights: u32,
    /// Whether bindings 5/6/7 use storage buffers (`false` on OpenGL 4.0 / Intel HD 4000).
    storage_buffers: bool,
    /// Vertex / index buffers kept from frame to frame, grown as needed
    /// (Studio's particle buffer is one 4 MB dynamic vertex buffer).
    bufs: [Option<wgpu::Buffer>; 5],
    /// The glass and its lists (FxFrame::glass / glass_idx), never empty.
    glass: [Option<wgpu::Buffer>; 2],
    /// Texture bind groups by egui id and wrap: the egui texture they were
    /// made for, and the frame each was last used.
    tex_groups: std::collections::HashMap<(egui::TextureId, bool), (wgpu::Texture, wgpu::BindGroup, u64)>,
    /// Atlas upload revision from the preceding completed egui pass.
    pub(crate) font_texture_update: Option<(u64, Option<[u32; 4]>)>,
    /// Untextured effects: one white texel.
    white: wgpu::BindGroup,
    /// Last `gpu_health::oom_epoch()` reacted to by purging optional mips.
    last_oom_epoch: u64,
    /// Reused per-frame staging vectors for `upload` / `record`.
    scratch_vertices: Vec<GuiVertex>,
    scratch_indices: Vec<u32>,
    scratch_draws: Vec<(Kind, wgpu::BindGroup, u32, u32)>,
}

/// Studio's R10G10B10A2 sqrt-encoded scene target
/// (`e = sqrt(clamp(L * 0.25 * exposure, 0, 1))`, render.rs `SCENE_FORMAT`).
const FX_BUF_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgb10a2Unorm;

/// Uniform-array capacities when the adapter has no storage buffers (OpenGL 4.0):
/// 64 Glass entries (4096 B) and 64 vec4<u32> = 256 u32 glass indices (1024 B).
const UNIFORM_MAX_GLASS: usize = 64;
/// SurfaceGui placements without storage buffers: a uniform array of
/// `SurfacePlace` (96 bytes each) within the 16 KiB a uniform binding is
/// guaranteed.
const UNIFORM_MAX_PLACES: usize = 128;
const UNIFORM_MAX_GLASS_IDX: usize = 64 * 4;

fn ensure_fixed_uniform_buf(device: &wgpu::Device, slot: &mut Option<wgpu::Buffer>, size: usize) -> usize {
    if let Some(existing) = slot.as_ref() {
        return existing.size() as usize;
    }
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("world gui / effects uniform"),
        size: size as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if let Some(err) = crate::gpu_caps::block_on(oom.pop()) {
        crate::gpu_health::mark_oom("world gui / effects uniform", &err.to_string());
        0
    } else {
        let cap = buf.size() as usize;
        *slot = Some(buf);
        cap
    }
}

struct DepthBinding {
    views: [wgpu::TextureView; 4],
    buffers: [wgpu::Buffer; 4],
    group: wgpu::BindGroup,
}

/// `WorldGuiPass::upload`'s result.
struct Upload {
    depth_bg: wgpu::BindGroup,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gui,
    Strip,
    Particles,
    Sparkles,
    CurveAdd,
    CurveCrazy,
    CurveModulate,
    Surface,
}

fn stage(
    staging: &mut wgpu::util::StagingBelt,
    queue: &wgpu::Queue,
    direct_queue: bool,
    target: &wgpu::Buffer,
    encoder: &mut wgpu::CommandEncoder,
    data: &[u8],
) {
    if direct_queue {
        if !data.is_empty() {
            queue.write_buffer(target, 0, data);
        }
        return;
    }
    if let Some(size) = wgpu::BufferSize::new(data.len() as u64) {
        staging.write_buffer(encoder, target, 0, size).copy_from_slice(data);
    }
}

/// The effects' shader constants (mech.rs).
fn fx_constants() -> String {
    let w = egui::epaint::WHITE_UV;
    format!(
        "const FX_VOXEL: f32 = {:?};\nconst FX_GRID_BORDER: f32 = {:?};\nconst FX_LOCAL_REACH: f32 = {:?};\nconst FX_LOCAL_SLOPE: f32 = {:?};\nconst FX_LIGHT_INTENSITY: f32 = {:?};\nconst FX_LIGHT_CAP: f32 = {:?};\nconst FX_LIGHT_TOWARD_CAMERA: f32 = {:?};\nconst FX_WHITE_UV = vec2<f32>({:?}, {:?});\n",
        rustudio_core::terrain::VOXEL,
        rustudio_core::mech::LIGHTGRID_BORDER,
        rustudio_core::mech::FX_LOCAL_REACH,
        rustudio_core::mech::FX_LOCAL_SLOPE,
        rustudio_core::mech::LIGHT_INTENSITY,
        rustudio_core::mech::FX_LIGHT_CAP,
        rustudio_core::mech::FX_LIGHT_TOWARD_CAMERA,
        w.x,
        w.y,
    )
}

fn mip_tex_bytes(tex: &wgpu::Texture) -> usize {
    let s = tex.size();
    (s.width as usize).saturating_mul(s.height as usize).saturating_mul(16) / 3
}

/// Ensures `slot` holds a buffer of at least `len` bytes (growing to the next
/// power of two), catching `OutOfMemory` so an invalid buffer never poisons
/// the command encoder. On OOM, drops the old buffer first and retries exact /
/// reduced capacities so partial effects still draw instead of vanishing.
fn ensure_buf(
    device: &wgpu::Device,
    slot: &mut Option<wgpu::Buffer>,
    usage: wgpu::BufferUsages,
    len: usize,
) -> usize {
    if len == 0 {
        return slot.as_ref().map_or(0, |b| b.size() as usize);
    }
    if let Some(existing) = slot.as_ref() {
        if existing.size() >= len as u64 {
            return existing.size() as usize;
        }
    }
    let try_alloc = |size: u64| -> Option<wgpu::Buffer> {
        let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("world gui / effects"),
            size,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if let Some(err) = crate::gpu_caps::pop_error_scope(oom) {
            crate::gpu_health::mark_oom("world gui / effects", &err.to_string());
            None
        } else {
            Some(buf)
        }
    };
    let replace_slot = |slot: &mut Option<wgpu::Buffer>, next: Option<wgpu::Buffer>| {
        if let Some(old) = std::mem::replace(slot, next) {
            #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
            old.destroy();
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            drop(old);
        }
    };
    let need = (len as u64).next_power_of_two().max(4096);
    if let Some(buf) = try_alloc(need) {
        let cap = buf.size() as usize;
        replace_slot(slot, Some(buf));
        return cap;
    }
    // Keep existing buffer if it already has usable capacity and exact alloc
    // fails, or free old buffer first so exact/reduced size has room.
    let exact = ((len as u64).div_ceil(256) * 256).max(256);
    let old_size = slot.as_ref().map_or(0, |b| b.size());
    if exact < need {
        if let Some(buf) = try_alloc(exact) {
            let cap = buf.size() as usize;
            replace_slot(slot, Some(buf));
            return cap;
        }
    }
    if old_size > 0 {
        // Reclaim old buffer before retrying exact size; if that still fails,
        // fall back to smaller capacities down to 4 KiB.
        replace_slot(slot, None);
    }
    let mut attempt = exact;
    loop {
        if let Some(buf) = try_alloc(attempt) {
            let cap = buf.size() as usize;
            replace_slot(slot, Some(buf));
            return cap;
        }
        if attempt <= 4096 {
            return 0;
        }
        attempt = (attempt / 2).max(4096);
    }
}

/// Writes `data` into an already-sized buffer `slot` (see [`ensure_buf`]).
fn fill_existing(
    staging: &mut wgpu::util::StagingBelt,
    queue: &wgpu::Queue,
    direct_queue: bool,
    encoder: &mut wgpu::CommandEncoder,
    slot: &Option<wgpu::Buffer>,
    data: &[u8],
) {
    if data.is_empty() {
        return;
    }
    if let Some(b) = slot {
        stage(staging, queue, direct_queue, b, encoder, data);
    }
}

/// Downsamples one mip level into the next (each texel the average of the
/// 2 × 2 under it: a bilinear tap at their shared corner).
const MIP_SHADER: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VOut;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y);
    return o;
}
@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    return textureSampleLevel(src, samp, in.uv, 0.0);
}
"#;

/// Draws `mipped`'s levels from `tex` (level 0 a copy, each next level the
/// 2 x 2 average of the one before), only inside `dirty` (level-0 texels)
/// when given, else whole (cleared first).
fn draw_mips(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    tex: &wgpu::Texture,
    mipped: &wgpu::Texture,
    mut dirty: Option<[u32; 4]>,
) {
    let size = tex.size();
    let levels = mipped.mip_level_count();
    let level_view = |l: u32| {
        mipped.create_view(&wgpu::TextureViewDescriptor {
            base_mip_level: l,
            mip_level_count: Some(1),
            ..Default::default()
        })
    };
    let mut source_size = [size.width, size.height];
    for l in 0..levels {
        let dst_size = [(size.width >> l).max(1), (size.height >> l).max(1)];
        dirty = dirty.map(|rect| mip_dirty_rect(rect, source_size, dst_size));
        source_size = dst_size;
        let src = if l == 0 { tex.create_view(&Default::default()) } else { level_view(l - 1) };
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("world gui mips"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
            ],
        });
        let dst = level_view(l);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("world gui mip"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &dst,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: if dirty.is_some() { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) },
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some([left, top, right, bottom]) = dirty {
            let l = left.min(dst_size[0].saturating_sub(1));
            let t = top.min(dst_size[1].saturating_sub(1));
            let r = right.min(dst_size[0]);
            let b = bottom.min(dst_size[1]);
            if r > l && b > t {
                pass.set_scissor_rect(l, t, r - l, b - t);
            }
        }
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// The mip-chain copy `WorldGuiPass` makes of a `width` x `height` egui
/// texture (every level is drawn when it is first used).
pub fn mip_copy_key(width: u32, height: u32) -> egui_wgpu::prewarm::Key {
    egui_wgpu::prewarm::Key {
        width,
        height,
        mip_levels: 32 - width.max(height).max(1).leading_zeros(),
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
    }
}

/// egui's font atlas texture at `width` x `height` (vendored egui-wgpu).
pub fn font_atlas_key(width: u32, height: u32) -> egui_wgpu::prewarm::Key {
    egui_wgpu::prewarm::Key {
        width,
        height,
        mip_levels: 1,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
    }
}

/// A dirty rectangle in the source mip can affect a bilinear tap just
/// outside its scaled bounds. Include a texel of padding on each side.
fn mip_dirty_rect(rect: [u32; 4], source: [u32; 2], target: [u32; 2]) -> [u32; 4] {
    let max_x = target[0].max(1);
    let max_y = target[1].max(1);
    let src_x = source[0].max(1);
    let src_y = source[1].max(1);
    let lower = |v: u32, src: u32, dst: u32| -> u32 {
        let scaled = u64::from(v) * u64::from(dst) / u64::from(src);
        (scaled.min(u64::from(dst)) as u32).saturating_sub(1).min(dst - 1)
    };
    let upper = |v: u32, lo: u32, src: u32, dst: u32| -> u32 {
        let scaled = (u64::from(v) * u64::from(dst)).div_ceil(u64::from(src));
        (scaled.min(u64::from(dst)) as u32).saturating_add(1).clamp(lo + 1, dst)
    };
    let l = lower(rect[0], src_x, max_x);
    let t = lower(rect[1], src_y, max_y);
    let r = upper(rect[2], l, src_x, max_x);
    let b = upper(rect[3], t, src_y, max_y);
    [l, t, r, b]
}

impl WorldGuiPass {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: wgpu::TextureFormat,
        samples: u32,
        storage_buffers: bool,
    ) -> Self {
        let storage_buffers = storage_buffers && device.limits().max_storage_buffers_per_shader_stage >= 4;
        let mut source = if samples == 1 { SHADER.replace("texture_depth_multisampled_2d", "texture_depth_2d") } else { SHADER.to_owned() };
        if !storage_buffers {
            source = source
                .replace(
                    "@group(0) @binding(5) var<storage, read> lights: array<Light>;",
                    "@group(0) @binding(5) var<uniform> lights: array<Light, 64>;",
                )
                .replace(
                    "@group(0) @binding(6) var<storage, read> glass: array<Glass>;",
                    "@group(0) @binding(6) var<uniform> glass: array<Glass, 64>;",
                )
                .replace(
                    "@group(0) @binding(7) var<storage, read> glass_idx: array<u32>;",
                    "@group(0) @binding(7) var<uniform> glass_idx: array<vec4<u32>, 64>;",
                )
                .replace(
                    "@group(0) @binding(8) var<storage, read> places: array<Place>;",
                    "@group(0) @binding(8) var<uniform> places: array<Place, 128>;",
                )
                .replace(
                    "let n = u32(tone.amb.w);",
                    "let n = min(u32(tone.amb.w), 64u);",
                )
                .replace(
                    "let g = glass[glass_idx[list.x + i]];",
                    "let slot = list.x + i; if (slot >= 256u) { break; } let gi = glass_idx[slot >> 2u][slot & 3u]; if (gi >= 64u) { continue; } let g = glass[gi];",
                );
        }
        let source = crate::gpu_caps::shader_for(device, &source);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("world gui"),
            source: wgpu::ShaderSource::Wgsl(
                format!(
                    "const EVSM_POS_EXP: f32 = {:?};\nconst EVSM_NEG_EXP: f32 = {:?};\nconst EVSM_SHADOW_BIAS: f32 = {:?};\nconst EVSM_BLEED_CUT: f32 = {:?};\n{}{source}",
                    rustudio_core::mech::EVSM_POS_EXP,
                    rustudio_core::mech::EVSM_NEG_EXP,
                    rustudio_core::mech::EVSM_SHADOW_BIAS,
                    rustudio_core::mech::EVSM_BLEED_CUT,
                    fx_constants(),
                )
                .into(),
            ),
        });
        let fx_buf_binding = if storage_buffers {
            wgpu::BufferBindingType::Storage { read_only: true }
        } else {
            wgpu::BufferBindingType::Uniform
        };
        let depth_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world gui depth"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: crate::gpu_caps::depth_sample_type(device),
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: samples > 1,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2, visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D3, multisampled: false }, count: None,
                },
                // The frame's local lights (render.rs lights_buf).
                wgpu::BindGroupLayoutEntry {
                    binding: 5, visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: fx_buf_binding, has_dynamic_offset: false, min_binding_size: None }, count: None,
                },
                // Effects: the glass in view, and each effect's list of it.
                wgpu::BindGroupLayoutEntry {
                    binding: 6, visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: fx_buf_binding, has_dynamic_offset: false, min_binding_size: None }, count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 7, visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: fx_buf_binding, has_dynamic_offset: false, min_binding_size: None }, count: None,
                },
                // SurfaceGuis' placements (SurfacePlace) by slot.
                wgpu::BindGroupLayoutEntry {
                    binding: 8, visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: fx_buf_binding, has_dynamic_offset: false, min_binding_size: None }, count: None,
                },
                // Studio LightMapTexture (s6): 3D voxel local light radiance.
                wgpu::BindGroupLayoutEntry {
                    binding: 9, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D3, multisampled: false }, count: None,
                },
            ],
        });
        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("world gui texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("world gui"),
            bind_group_layouts: &[Some(&depth_bgl), Some(&tex_bgl)],
            immediate_size: 0,
        });
        let attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32, 2 => Float32x2, 3 => Unorm8x4, 4 => Float32x3, 5 => Float32, 6 => Float32x3, 7 => Float32x2];
        let strip_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32, 2 => Float32x3, 3 => Unorm8x4, 4 => Float32x2, 5 => Float32x4, 6 => Float32x3, 7 => Uint32x2, 8 => Float32x4, 9 => Float32];
        let particle_attrs = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32, 2 => Float32x3, 3 => Float32, 4 => Float32x3, 5 => Float32, 6 => Float32x2, 7 => Float32x2, 8 => Float32x2, 9 => Unorm8x4, 11 => Float32x4, 12 => Float32x3, 13 => Uint32x2];
        let surface_attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Unorm8x4, 3 => Uint32];
        let gui_into = |label: &str, vs_entry: &str, stride: usize, attributes: &[wgpu::VertexAttribute]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vs_entry),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: stride as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes,
                    })],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: target,
                        // egui's premultiplied blending.
                        blend: Some(wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                                dst_factor: wgpu::BlendFactor::One,
                                operation: wgpu::BlendOperation::Add,
                            },
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: crate::pipeline_cache::current(),
            })
        };
        let pipeline = gui_into("world gui", "vs", std::mem::size_of::<GuiVertex>(), &attrs);
        let surface_pipeline = gui_into("world gui surfaces", "vs_surface", std::mem::size_of::<SurfaceVertex>(), &surface_attrs);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("world gui"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let sampler_wrap = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("world gui wrap"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let tone_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("world gui tone"),
            size: 736,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mip_sampler_desc = |wrap: bool| wgpu::SamplerDescriptor {
            label: Some("world gui effects"),
            address_mode_u: if wrap { wgpu::AddressMode::Repeat } else { wgpu::AddressMode::ClampToEdge },
            address_mode_v: if wrap { wgpu::AddressMode::Repeat } else { wgpu::AddressMode::ClampToEdge },
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        };
        let sampler_mip = device.create_sampler(&mip_sampler_desc(false));
        let sampler_mip_wrap = device.create_sampler(&mip_sampler_desc(true));
        let mip_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("world gui mip build"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let mip_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("world gui mips"),
            source: wgpu::ShaderSource::Wgsl(MIP_SHADER.into()),
        });
        let mip_bgl = tex_bgl.clone();
        let mip_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("world gui mips"),
            bind_group_layouts: &[Some(&mip_bgl)],
            immediate_size: 0,
        });
        let mip_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("world gui mips"),
            layout: Some(&mip_layout),
            vertex: wgpu::VertexState {
                module: &mip_module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &mip_module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        // Into the R10G10B10A2 effects buffer (`effects`) or direct-to-HDR
        // fallback when VRAM cannot fit `fx_tex`: world GUIs, strips,
        // particles and sparkles, premultiplied, alpha kept.
        let fx_into = |label: &str, format: wgpu::TextureFormat, vs_entry: &str, fs_entry: &str, stride: usize, step: wgpu::VertexStepMode, attributes: &[wgpu::VertexAttribute]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vs_entry),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout { array_stride: stride as u64, step_mode: step, attributes })],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fs_entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState {
                            color: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::One,
                                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                                operation: wgpu::BlendOperation::Add,
                            },
                            alpha: wgpu::BlendComponent {
                                src_factor: wgpu::BlendFactor::Zero,
                                dst_factor: wgpu::BlendFactor::One,
                                operation: wgpu::BlendOperation::Add,
                            },
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: crate::pipeline_cache::current(),
            })
        };
        let fx_pipeline = fx_into("world gui effects", FX_BUF_FORMAT, "vs", "fs_fx_gui", std::mem::size_of::<GuiVertex>(), wgpu::VertexStepMode::Vertex, &attrs);
        let strip_pipeline = fx_into("effects strips", FX_BUF_FORMAT, "vs_strip", "fs_fx_strip", std::mem::size_of::<FxVertex>(), wgpu::VertexStepMode::Vertex, &strip_attrs);
        let particle_pipeline = fx_into("effects particles", FX_BUF_FORMAT, "vs_particle", "fs_fx_particle", std::mem::size_of::<FxParticle>(), wgpu::VertexStepMode::Instance, &particle_attrs);
        let sparkles_pipeline = fx_into("effects sparkles", FX_BUF_FORMAT, "vs_sparkles", "fs_fx_sparkles", std::mem::size_of::<FxParticle>(), wgpu::VertexStepMode::Instance, &particle_attrs);
        let curve_add_pipeline = fx_into("effects curve add", FX_BUF_FORMAT, "vs_sparkles", "fs_fx_curve_add", std::mem::size_of::<FxParticle>(), wgpu::VertexStepMode::Instance, &particle_attrs);
        let curve_crazy_pipeline = fx_into("effects curve crazy", FX_BUF_FORMAT, "vs_sparkles", "fs_fx_curve_crazy", std::mem::size_of::<FxParticle>(), wgpu::VertexStepMode::Instance, &particle_attrs);
        let curve_modulate_pipeline = fx_into("effects curve modulate", FX_BUF_FORMAT, "vs_particle", "fs_fx_curve_modulate", std::mem::size_of::<FxParticle>(), wgpu::VertexStepMode::Instance, &particle_attrs);
        let surface_pipelines = [
            surface_pipeline,
            fx_into("world gui surfaces effects", FX_BUF_FORMAT, "vs_surface", "fs_fx_gui", std::mem::size_of::<SurfaceVertex>(), wgpu::VertexStepMode::Vertex, &surface_attrs),
        ];
        let no_lights = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("effects no lights"),
            size: if storage_buffers {
                std::mem::size_of::<crate::render::LightRaw>() as u64
            } else {
                (crate::render::UNIFORM_MAX_LIGHTS * std::mem::size_of::<crate::render::LightRaw>()) as u64
            },
            usage: if storage_buffers {
                wgpu::BufferUsages::STORAGE
            } else {
                wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST
            },
            mapped_at_creation: false,
        });
        let white = {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("effects white"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                tex.as_image_copy(),
                &[255u8; 4],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            let view = tex.create_view(&Default::default());
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("effects white"),
                layout: &tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
                ],
            })
        };
        WorldGuiPass {
            white,
            fx_pipeline,
            strip_pipeline,
            particle_pipeline,
            sparkles_pipeline,
            curve_add_pipeline,
            curve_crazy_pipeline,
            curve_modulate_pipeline,
            surface_pipelines,
            surface: SurfaceStore { slot_cap: (!storage_buffers).then_some(UNIFORM_MAX_PLACES), ..Default::default() },
            places: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("world gui surface places"),
                size: if storage_buffers {
                    std::mem::size_of::<SurfacePlace>() as u64
                } else {
                    (UNIFORM_MAX_PLACES * std::mem::size_of::<SurfacePlace>()) as u64
                },
                usage: if storage_buffers {
                    wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST
                } else {
                    wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST
                },
                mapped_at_creation: false,
            }),
            lights: no_lights,
            n_lights: 0,
            storage_buffers,
            bufs: Default::default(),
            glass: Default::default(),
            tex_groups: Default::default(),
            font_texture_update: None,
            last_oom_epoch: crate::gpu_health::oom_epoch(),
            scratch_vertices: Vec::new(),
            scratch_indices: Vec::new(),
            scratch_draws: Vec::new(),
            sun_atlas: device.create_texture(&wgpu::TextureDescriptor {
                label: Some("unshadowed GUI fallback"), size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[],
            }).create_view(&Default::default()),
            sun_sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("sun shadow cascades"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            sun_grid: device.create_texture(&wgpu::TextureDescriptor {
                label: Some("unshadowed beam grid fallback"), size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D3,
                format: wgpu::TextureFormat::Rg8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[],
            }).create_view(&Default::default()),
            local_grid: device.create_texture(&wgpu::TextureDescriptor {
                label: Some("unlit local grid fallback"), size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D3,
                format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[],
            }).create_view(&Default::default()),
            lightgrid: [0.0; 4],
            sun_params: [0.0, 580.0, 0.05, 0.0],
            sun_cascades: Default::default(),
            gui_lighting: Default::default(),
            tone_buf,
            staging: wgpu::util::StagingBelt::new(device.clone(), 64 << 10),
            pipeline,
            depth_bgl,
            depth_binding: None,
            tex_bgl,
            sampler,
            sampler_wrap,
            mips: Default::default(),
            mips_making: Default::default(),
            mips_release: Default::default(),
            mip_pipeline,
            mip_bgl,
            mip_sampler,
            sampler_mip,
            sampler_mip_wrap,
            frame: 0,
        }
    }

    /// Copy and downsample a texture when its uploaded contents change.
    fn mips_vram_bytes(&self) -> usize {
        let resident: usize = self.mips.values().map(|(c, ..)| mip_tex_bytes(c)).sum();
        let in_flight: usize = self.mips_making.values().map(|(_, bytes)| *bytes).sum();
        let releasing: usize = self.mips_release.iter().map(|(c, _)| mip_tex_bytes(c)).sum();
        resident.saturating_add(in_flight).saturating_add(releasing)
    }

    /// Immediately frees all optional mipmap copies (and pending releases) so
    /// effects keep drawing directly from egui's base textures with zero extra
    /// mip VRAM.
    pub fn purge_mips(&mut self) {
        let mut freed = 0usize;
        let mut destroy = Vec::new();
        for (_, (copy, ..)) in self.mips.drain() {
            freed = freed.saturating_add(mip_tex_bytes(&copy));
            destroy.push(copy);
        }
        self.mips_making.clear();
        while let Some((copy, _)) = self.mips_release.pop_front() {
            freed = freed.saturating_add(mip_tex_bytes(&copy));
            destroy.push(copy);
        }
        // Clear cached bind groups so subsequent draws rebind to egui's base
        // texture rather than holding views into destroyed mip copies.
        let old_groups: Vec<_> = self.tex_groups.drain().collect();
        if !old_groups.is_empty() {
            egui_wgpu::prewarm::drop_gpu_later(old_groups);
        }
        if !destroy.is_empty() {
            egui_wgpu::prewarm::destroy_later(destroy, ());
            crate::gpu_health::note_vram_reclaimed("world gui effect mips", freed);
        }
    }

    /// Evicts least-recently-used mipmap copies that have been idle for at
    /// least ~2 seconds until `need` bytes fit within `world_gui_mips_budget()`.
    /// Avoiding eviction of textures used in the last couple seconds prevents
    /// frame-to-frame GPU allocation/destruction thrashing when the visible
    /// working set exceeds the mip budget (overflow textures sample mip 0 directly).
    fn evict_mips_for(&mut self, need: usize) {
        const LRU_MIN_IDLE_FRAMES: u64 = 60;
        let budget = crate::gpu_caps::world_gui_mips_budget();
        if budget == 0 || budget == usize::MAX || self.mips_vram_bytes().saturating_add(need) <= budget {
            return;
        }
        let target = budget.saturating_sub(need);
        let cur = self.frame;
        let mut candidates: Vec<(u64, usize, wgpu::Texture)> = self
            .mips
            .iter()
            .filter(|(_, (_, _, used, _))| cur.saturating_sub(*used) >= LRU_MIN_IDLE_FRAMES)
            .map(|(k, (copy, _, used, _))| (*used, mip_tex_bytes(copy), k.clone()))
            .collect();
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
        let mut used_bytes = self.mips_vram_bytes();
        let mut freed = 0usize;
        for (_, bytes, key) in candidates {
            if used_bytes <= target {
                break;
            }
            if let Some((copy, ..)) = self.mips.remove(&key) {
                self.tex_groups.retain(|_, (t, _, _)| *t != key);
                self.mips_release.push_back((copy, true));
                used_bytes = used_bytes.saturating_sub(bytes);
                freed = freed.saturating_add(bytes);
            }
        }
        if freed > 0 {
            crate::gpu_health::note_vram_reclaimed("world gui effect mips (LRU)", freed);
        }
    }

    fn sync_oom_pressure(&mut self) {
        let epoch = crate::gpu_health::oom_epoch();
        if epoch != self.last_oom_epoch {
            self.last_oom_epoch = epoch;
            self.purge_mips();
        }
    }

    fn mipped(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, tex: &wgpu::Texture, revision: TextureRevision) -> wgpu::TextureView {
        if crate::gpu_caps::world_gui_mips_budget() == 0 {
            return tex.create_view(&Default::default());
        }
        let frame = self.frame;
        let size = tex.size();
        let mut dirty = None;
        let reuse = if let Some((copy, view, used, last)) = self.mips.get_mut(tex) {
            *used = frame;
            if copy.size() != size {
                None
            } else {
                if *last == revision {
                    return view.clone();
                }
                // The Context only tracks its latest delta. After skipped
                // revisions, refill the full copy to include every missed write.
                if let (TextureRevision::Atlas(previous), TextureRevision::Atlas(current)) = (*last, revision) {
                    if previous.wrapping_add(1) == current {
                        dirty = self.font_texture_update.and_then(|(_, rect)| rect).filter(|r| {
                            r[0] < r[2] && r[1] < r[3] && r[2] <= size.width && r[3] <= size.height
                        });
                    }
                }
                *last = revision;
                Some((copy.clone(), view.clone()))
            }
        } else {
            None
        };
        if reuse.is_none() {
            if let Some((old_copy, ..)) = self.mips.remove(tex) {
                self.mips_release.push_back((old_copy, true));
            }
        }
        let levels = 32 - size.width.max(size.height).max(1).leading_zeros();
        let _scope = rustudio_core::bench::scope(if reuse.is_some() { "gui_mip_update" } else { "gui_mip_new" });
        if reuse.is_none() && std::env::var_os("RUSTUDIO_ATLAS_TRACE").is_some() {
            eprintln!("[mips] new {}x{} ({} levels) for {:?}", size.width, size.height, levels, revision);
        }
        let mipped = if let Some((copy, _)) = &reuse {
            copy.clone()
        } else {
            let need = mip_tex_bytes(tex);
            if !crate::gpu_health::oom_seen() {
                self.evict_mips_for(need);
            }
            if crate::gpu_health::oom_seen()
                || self.mips_vram_bytes().saturating_add(need) > crate::gpu_caps::world_gui_mips_budget()
            {
                return tex.create_view(&Default::default());
            }
            // (a grown font atlas's copy is made ahead of time: mip_copy_key)
            match egui_wgpu::prewarm::take(mip_copy_key(size.width, size.height)) {
                Some(t) => t,
                None => {
                    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                    let t = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("world gui effect texture"),
                        size: wgpu::Extent3d { width: size.width, height: size.height, depth_or_array_layers: 1 },
                        mip_level_count: levels,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[],
                    });
                    if let Some(err) = crate::gpu_caps::pop_error_scope(oom) {
                        crate::gpu_health::mark_oom("world gui effect texture", &err.to_string());
                        return tex.create_view(&Default::default());
                    }
                    t
                }
            }
        };
        draw_mips(device, encoder, &self.mip_pipeline, &self.mip_bgl, &self.mip_sampler, tex, &mipped, dirty);
        if let Some((_, view)) = reuse {
            return view;
        }
        let view = mipped.create_view(&Default::default());
        self.mips.insert(tex.clone(), (mipped, view.clone(), frame, revision));
        view
    }

    /// The world GUIs (`batches`) and, into the scene, the effects (`fx`),
    /// uploaded into the kept buffers: the depth / tone bind group, and per
    /// draw its kind, its texture's bind group and its index / instance
    /// range.
    #[allow(clippy::too_many_arguments)]
    fn upload(
        &mut self,
        rs: &egui_wgpu::RenderState,
        encoder: &mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
        batches: &[GuiBatch],
        fx: Option<&FxFrame>,
        tone_curve: Option<[f32; 5]>,
        fog: [f32; 4],
        fog_rgb: [f32; 3],
        exposure: f32,
    ) -> Option<Upload> {
        let fx_any = fx.is_some_and(|f| !f.draws.is_empty());
        if !fx_any && batches.iter().all(GuiBatch::is_empty) {
            return None;
        }
        let device = &rs.device;
        let t = tone_curve.unwrap_or([0.0; 5]);
        let exp_scale = 0.25 * exposure.max(1e-4);
        let u: [f32; 16] = [
            t[0], t[1], t[2], t[3], t[4], if tone_curve.is_some() { 1.0 } else { 0.0 }, rustudio_core::mech::NEAR, rustudio_core::mech::FX_LIGHT_CLAMP,
            fog[0], fog[1], fog[2], fog[3], fog_rgb[0], fog_rgb[1], fog_rgb[2], exp_scale,
        ];
        let mut u = u.to_vec();
        u.extend(self.sun_cascades.local.iter().flatten().flatten().copied());
        u.extend(self.sun_cascades.sphere.iter().flatten().copied());
        u.extend(self.sun_cascades.rect.iter().flatten().copied());
        u.extend(self.lightgrid);
        u.extend(self.sun_params);
        let empty = FxFrame::default();
        let f = fx.unwrap_or(&empty);
        u.extend(f.vp.iter().flatten().copied());
        let cam = if fx.is_some() && self.gui_lighting.cam_pos == [0.0; 3] {
            f.cam
        } else {
            [
                self.gui_lighting.cam_pos[0],
                self.gui_lighting.cam_pos[1],
                self.gui_lighting.cam_pos[2],
                f.cam[3],
            ]
        };
        u.extend(cam);
        let mut amb = f.light[0];
        amb[3] = if self.storage_buffers {
            self.n_lights as f32
        } else {
            self.n_lights.min(crate::render::UNIFORM_MAX_LIGHTS as u32) as f32
        };
        u.extend(amb);
        u.extend(f.light[1]);
        u.extend(f.light[2]);
        u.extend(f.light[3]);
        u.extend(f.right);
        u.extend(f.cam_back);
        u.extend([
            self.gui_lighting.ambient[0],
            self.gui_lighting.ambient[1],
            self.gui_lighting.ambient[2],
            rustudio_core::mech::GUI_LIGHT_CAP,
        ]);
        u.extend([
            self.gui_lighting.sky_ambient[0],
            self.gui_lighting.sky_ambient[1],
            self.gui_lighting.sky_ambient[2],
            0.0,
        ]);
        u.extend([
            self.gui_lighting.lamp0[0],
            self.gui_lighting.lamp0[1],
            self.gui_lighting.lamp0[2],
            0.0,
        ]);
        u.extend([
            self.gui_lighting.lamp1[0],
            self.gui_lighting.lamp1[1],
            self.gui_lighting.lamp1[2],
            0.0,
        ]);
        u.extend([
            self.gui_lighting.sun_dir[0],
            self.gui_lighting.sun_dir[1],
            self.gui_lighting.sun_dir[2],
            0.0,
        ]);
        let texture_groups = rustudio_core::bench::scope("fx_texture_groups");
        // A bind group per egui texture (and sampler).
        self.frame += 1;
        self.sync_oom_pressure();
        // (effects' textures unused for a while are let go)
        let frame = self.frame;
        // (let-go copies and bind groups are freed on another thread:
        // freeing a large texture costs an integrated GPU's driver tens of
        // milliseconds)
        let gone_mips: Vec<_> = self.mips.extract_if(|_, (_, _, used, _)| frame - *used >= 300).collect();
        let egui = rs.renderer.read();
        let gone_groups: Vec<_> = self.tex_groups.extract_if(|_, (_, _, used)| frame - *used >= 300).collect();
        if !gone_groups.is_empty() {
            egui_wgpu::prewarm::drop_gpu_later(gone_groups);
        }
        // The mip copies are this pass's own: destroyed on the drop thread,
        // about 8 MB a frame (wgpu holds its device lock while the driver
        // frees, so many at once still stall this thread), and only those no
        // kept bind group samples.
        for (tex, (copy, ..)) in gone_mips {
            let sampled = self.tex_groups.values().any(|(t, _, _)| *t == tex);
            self.mips_release.push_back((copy, !sampled));
        }
        let mut budget: u64 = if self.mips_release.len() > 8 { 32 << 20 } else { 16 << 20 };
        let mut first = true;
        while let Some((copy, _)) = self.mips_release.front() {
            let size = copy.size();
            let bytes = u64::from(size.width) * u64::from(size.height) * 16 / 3;
            if !first && bytes > budget {
                break;
            }
            first = false;
            budget = budget.saturating_sub(bytes);
            let (copy, destroy) = self.mips_release.pop_front().expect("front");
            if destroy {
                egui_wgpu::prewarm::destroy_later(vec![copy], ());
            } else {
                egui_wgpu::prewarm::drop_gpu_later(copy);
            }
        }
        // (kept from frame to frame while egui's texture for the id is the
        // same one: making the bind groups again each frame was most of
        // this pass's CPU time)
        let mut group = |this: &mut Self, id: egui::TextureId, wrap: bool| -> Option<wgpu::BindGroup> {
            let (tex, native_gen) = match egui.texture(&id).and_then(|t| t.texture.clone()) {
                Some(t) => (t, None),
                None => {
                    let (t, g) = native(id)?;
                    (t, Some(g))
                }
            };
            let mipped = tex.size().width.max(tex.size().height) > 1
                && crate::gpu_caps::world_gui_mips_budget() > 0;
            let revision = if let Some(generation) = native_gen {
                TextureRevision::Native(generation)
            } else if id == egui::TextureId::default() {
                this.font_texture_update.map_or(TextureRevision::UntrackedAtlas(frame), |(revision, _)| TextureRevision::Atlas(revision))
            } else {
                TextureRevision::Static
            };
            if let Some((t, bg, used)) = this.tex_groups.get_mut(&(id, wrap)) {
                if *t == tex {
                    let bg = bg.clone();
                    let first = std::mem::replace(used, frame) != frame;
                    if first && mipped {
                        this.mipped(device, encoder, &tex, revision);
                    }
                    return Some(bg);
                }
            }
            // (a static image's mip copy is made on another thread the first
            // time it is drawn; until it is, it draws as an image still
            // loading does: not at all. Fixed-step runs make it here.)
            const MAX_IN_FLIGHT_MIPS: usize = 4;
            if mipped
                && revision == TextureRevision::Static
                && !this.mips.contains_key(&tex)
                && !rustudio_core::sim_clock::on()
                && !crate::gpu_caps::single_context_backend(device)
                && !crate::gpu_health::oom_seen()
                && (this.mips_making.contains_key(&tex)
                    || (this.mips_making.len() < MAX_IN_FLIGHT_MIPS
                        && this.mips_vram_bytes().saturating_add(mip_tex_bytes(&tex))
                            <= crate::gpu_caps::world_gui_mips_budget()))
            {
                match this.mips_making.get(&tex).map(|(rx, _)| rx.try_recv()) {
                    Some(Ok((copy, view))) => {
                        this.mips_making.remove(&tex);
                        this.mips.insert(tex.clone(), (copy, view, frame, revision));
                    }
                    Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return None,
                    Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                        this.mips_making.remove(&tex);
                    }
                    None => {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let (device, queue) = (device.clone(), rs.queue.clone());
                        let (pipeline, bgl, sampler) = (this.mip_pipeline.clone(), this.mip_bgl.clone(), this.mip_sampler.clone());
                        let source = tex.clone();
                        let need = mip_tex_bytes(&tex);
                        let made = std::thread::Builder::new().name("gui-mips".into()).spawn(move || {
                            // (GPU objects drop before the hold: render_thread::quiesce)
                            let Some(_gpu) = crate::render_thread::gpu_work() else { return };
                            let (device, queue, pipeline, bgl, sampler, source, tx) = (device, queue, pipeline, bgl, sampler, source, tx);
                            let size = source.size();
                            let key = mip_copy_key(size.width, size.height);
                            let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                            let copy = device.create_texture(&wgpu::TextureDescriptor {
                                label: Some("world gui effect texture"),
                                size: wgpu::Extent3d { width: size.width, height: size.height, depth_or_array_layers: 1 },
                                mip_level_count: key.mip_levels,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format: key.format,
                                usage: key.usage,
                                view_formats: &[],
                            });
                            if let Some(err) = crate::gpu_caps::pop_error_scope(oom) {
                                crate::gpu_health::mark_oom("world gui effect texture", &err.to_string());
                                return;
                            }
                            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("world gui mips") });
                            draw_mips(&device, &mut enc, &pipeline, &bgl, &sampler, &source, &copy, None);
                            queue.submit([enc.finish()]);
                            let view = copy.create_view(&Default::default());
                            let _ = tx.send((copy, view));
                        });
                        if made.is_ok() {
                            this.mips_making.insert(tex.clone(), (rx, need));
                            return None;
                        }
                    }
                }
            }
            let val = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let (view, sampler) = if mipped {
                (this.mipped(device, encoder, &tex, revision), if wrap { &this.sampler_mip_wrap } else { &this.sampler_mip })
            } else {
                (tex.create_view(&Default::default()), if wrap { &this.sampler_wrap } else { &this.sampler })
            };
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("world gui texture"),
                layout: &this.tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                ],
            });
            if crate::gpu_caps::pop_error_scope(val).is_some() {
                return Some(this.white.clone());
            }
            if let Some((old_tex, old_bg, _)) = this.tex_groups.insert((id, wrap), (tex.clone(), bg.clone(), frame)) {
                if old_tex != tex {
                    egui_wgpu::prewarm::drop_gpu_later(old_bg);
                    // Release a replaced texture's mip copy immediately (e.g. a grown
                    // font atlas) if no other cached bind group still samples it.
                    if !this.tex_groups.values().any(|(t, _, _)| *t == old_tex) {
                        if let Some((copy, ..)) = this.mips.remove(&old_tex) {
                            this.mips_release.push_back((copy, true));
                        }
                    }
                }
            }
            Some(bg)
        };
        // SurfaceGuis: the meshes new this frame staged into the kept buffer.
        let mut surfaces = self.surface.prepare(batches, |slot, n| {
            ensure_buf(device, slot, wgpu::BufferUsages::VERTEX, n * std::mem::size_of::<SurfaceVertex>()) / std::mem::size_of::<SurfaceVertex>()
        });
        let mut vertices = std::mem::take(&mut self.scratch_vertices);
        let mut indices = std::mem::take(&mut self.scratch_indices);
        let mut draws = std::mem::take(&mut self.scratch_draws);
        vertices.clear();
        indices.clear();
        draws.clear();
        // (the texture of the last draw when it is a SurfaceGui's: runs of
        // several GUIs with one texture are one draw)
        let mut surface_texture = None;
        for b in batches {
            let Some(id) = b.texture else { continue };
            if let Some(run) = &b.surface {
                if !surfaces {
                    continue;
                }
                let start = indices.len() as u32;
                self.surface.indices(run, &mut indices);
                let end = indices.len() as u32;
                if end == start {
                    continue;
                }
                if let Some(last) = draws.last_mut().filter(|d| d.0 == Kind::Surface && d.3 == start && surface_texture == Some((id, b.wrap))) {
                    last.3 = end;
                    continue;
                }
                let Some(bg) = group(self, id, b.wrap) else {
                    indices.truncate(start as usize);
                    continue;
                };
                draws.push((Kind::Surface, bg, start, end));
                surface_texture = Some((id, b.wrap));
                continue;
            }
            if b.indices.is_empty() {
                continue;
            }
            let Some(bg) = group(self, id, b.wrap) else { continue };
            let base = vertices.len() as u32;
            let start = indices.len() as u32;
            vertices.extend_from_slice(&b.vertices);
            indices.extend(b.indices.iter().map(|i| base + i));
            draws.push((Kind::Gui, bg, start, indices.len() as u32));
            surface_texture = None;
        }
        // Effects after the world GUIs, far to near. (An untextured effect
        // reads egui's white texel: a 1×1 white texture, not the font
        // atlas, whose mips would be refilled every frame for it.)
        for d in &f.draws {
            let bg = if d.texture == egui::TextureId::default() { Some(self.white.clone()) } else { group(self, d.texture, d.wrap) };
            let Some(bg) = bg else { continue };
            let kind = match d.kind {
                FxKind::Strip => Kind::Strip,
                FxKind::Particles => Kind::Particles,
                FxKind::Sparkles => Kind::Sparkles,
                FxKind::CurveAdd => Kind::CurveAdd,
                FxKind::CurveCrazy => Kind::CurveCrazy,
                FxKind::CurveModulate => Kind::CurveModulate,
            };
            draws.push((kind, bg, d.start, d.end));
        }
        drop(texture_groups);
        drop(egui);
        self.scratch_vertices = vertices;
        self.scratch_indices = indices;
        self.scratch_draws = draws;
        if self.scratch_draws.is_empty() {
            return None;
        }
        // Size all vertex/index/storage buffers BEFORE touching `self.staging`,
        // so an OutOfMemory abort never leaves unfinished staging chunks or
        // invalid buffer copies in `encoder`. If any buffer cannot fit the full
        // frame under tight VRAM, clamp only that buffer's draws instead of
        // dropping every particle emitter, beam, trail, and world GUI.
        let st = wgpu::BufferUsages::STORAGE;
        let (v, i) = (wgpu::BufferUsages::VERTEX, wgpu::BufferUsages::INDEX);
        let pad = [FxGlass::default()];
        let mut uniform_glass = [FxGlass::default(); UNIFORM_MAX_GLASS];
        let mut uniform_glass_idx = [0u32; UNIFORM_MAX_GLASS_IDX];
        let (raw_glass, raw_glass_idx): (&[u8], &[u8]) = if self.storage_buffers {
            (
                bytemuck::cast_slice(if f.glass.is_empty() { &pad } else { &f.glass }),
                bytemuck::cast_slice(if f.glass_idx.is_empty() { &[0u32][..] } else { &f.glass_idx }),
            )
        } else {
            let n_glass = f.glass.len().min(UNIFORM_MAX_GLASS);
            uniform_glass[..n_glass].copy_from_slice(&f.glass[..n_glass]);
            let n_idx = f.glass_idx.len().min(UNIFORM_MAX_GLASS_IDX);
            uniform_glass_idx[..n_idx].copy_from_slice(&f.glass_idx[..n_idx]);
            (
                bytemuck::cast_slice(&uniform_glass),
                bytemuck::cast_slice(&uniform_glass_idx),
            )
        };
        let (g0_cap, g1_cap, b0_cap, b1_cap, b2_cap, b3_cap, b4_cap) = {
            let [g0, g1] = &mut self.glass;
            let [b0, b1, b2, b3, b4] = &mut self.bufs;
            let (g0_cap, g1_cap) = if self.storage_buffers {
                (
                    ensure_buf(device, g0, st, raw_glass.len()),
                    ensure_buf(device, g1, st, raw_glass_idx.len()),
                )
            } else {
                (
                    ensure_fixed_uniform_buf(device, g0, raw_glass.len()),
                    ensure_fixed_uniform_buf(device, g1, raw_glass_idx.len()),
                )
            };
            let (b0_cap, b1_cap) = if self.scratch_indices.is_empty() {
                (0, 0)
            } else {
                (
                    ensure_buf(device, b0, v, std::mem::size_of_val(self.scratch_vertices.as_slice())),
                    ensure_buf(device, b1, i, std::mem::size_of_val(self.scratch_indices.as_slice())),
                )
            };
            let b2_cap = ensure_buf(device, b2, v, std::mem::size_of_val(f.strips.as_slice()));
            let b3_cap = ensure_buf(device, b3, i, std::mem::size_of_val(f.indices.as_slice()));
            let b4_cap = ensure_buf(device, b4, v, std::mem::size_of_val(f.particles.as_slice()));
            (g0_cap, g1_cap, b0_cap, b1_cap, b2_cap, b3_cap, b4_cap)
        };
        let min_g0 = if self.storage_buffers { std::mem::size_of::<FxGlass>() } else { raw_glass.len() };
        let min_g1 = if self.storage_buffers { std::mem::size_of::<u32>() } else { raw_glass_idx.len() };
        if g0_cap < min_g0 || g1_cap < min_g1 {
            self.scratch_draws.clear();
            return None;
        }
        let place_bytes: &[u8] = bytemuck::cast_slice(&self.surface.places);
        if surfaces && (self.places.size() as usize) < place_bytes.len() {
            let mut grown = None;
            ensure_buf(device, &mut grown, st, place_bytes.len());
            match grown {
                Some(b) if b.size() as usize >= place_bytes.len() => self.places = b,
                _ => surfaces = false,
            }
        }
        let glass_bytes: &[u8] = if raw_glass.len() <= g0_cap && raw_glass_idx.len() <= g1_cap {
            raw_glass
        } else {
            bytemuck::cast_slice(&pad)
        };
        let glass_idx_bytes: &[u8] = if raw_glass.len() <= g0_cap && raw_glass_idx.len() <= g1_cap {
            raw_glass_idx
        } else {
            bytemuck::cast_slice(&[0u32][..])
        };
        let gui_v_count = (b0_cap / std::mem::size_of::<GuiVertex>()).min(self.scratch_vertices.len());
        let gui_i_count = (b1_cap / std::mem::size_of::<u32>()).min(self.scratch_indices.len());
        let strip_v_count = (b2_cap / std::mem::size_of::<FxVertex>()).min(f.strips.len());
        let strip_i_count = (b3_cap / std::mem::size_of::<u32>()).min(f.indices.len());
        let part_count = (b4_cap / std::mem::size_of::<FxParticle>()).min(f.particles.len());

        // Clamp/filter draw ranges to uploaded buffer bounds so out-of-bounds
        // GPU draws can never happen even under severe VRAM pressure.
        let vertices_len = self.scratch_vertices.len();
        let scratch_indices = &self.scratch_indices;
        self.scratch_draws.retain_mut(|(kind, _, start, end)| match kind {
            Kind::Gui => {
                if *end as usize > gui_i_count {
                    return false;
                }
                if gui_v_count < vertices_len {
                    scratch_indices[*start as usize..*end as usize].iter().all(|&idx| (idx as usize) < gui_v_count)
                } else {
                    true
                }
            }
            Kind::Surface => surfaces && *end as usize <= gui_i_count,
            Kind::Strip => {
                if *end as usize > strip_i_count {
                    return false;
                }
                if strip_v_count < f.strips.len() {
                    f.indices[*start as usize..*end as usize].iter().all(|&idx| (idx as usize) < strip_v_count)
                } else {
                    true
                }
            }
            Kind::Particles | Kind::Sparkles | Kind::CurveAdd | Kind::CurveCrazy | Kind::CurveModulate => {
                *end = (*end).min(part_count as u32);
                *start < *end
            }
        });
        if self.scratch_draws.is_empty() {
            return None;
        }
        // WebKit's WebGPU (iOS/macOS Safari) rejects `queue.submit` with
        // `Validation failure.` when a `StagingBelt` encodes multiple
        // `copyBufferToBuffer` commands from a still-mapped `mappedAtCreation`
        // chunk and schedules `map_buffer_on_submit`. Use `queue.write_buffer`
        // directly on `wasm32` (zero mapped staging chunks, also lower VRAM).
        let direct_queue = cfg!(target_arch = "wasm32");
        let queue = &rs.queue;
        let (Some(g0), Some(g1)) = (&self.glass[0], &self.glass[1]) else {
            self.scratch_draws.clear();
            return None;
        };
        let vert_bytes: &[u8] = bytemuck::cast_slice(&self.scratch_vertices[..gui_v_count]);
        let idx_bytes: &[u8] = bytemuck::cast_slice(&self.scratch_indices[..gui_i_count]);
        let strip_bytes: &[u8] = bytemuck::cast_slice(&f.strips[..strip_v_count]);
        let strip_idx_bytes: &[u8] = bytemuck::cast_slice(&f.indices[..strip_i_count]);
        let part_bytes: &[u8] = bytemuck::cast_slice(&f.particles[..part_count]);
        {
            let _scope = rustudio_core::bench::scope("fx_tone_write");
            stage(&mut self.staging, queue, direct_queue, &self.tone_buf, encoder, bytemuck::cast_slice(&u));
        }
        let glass_upload = rustudio_core::bench::scope("fx_glass_upload");
        // (storage bindings can't be empty)
        if !glass_bytes.is_empty() {
            stage(&mut self.staging, queue, direct_queue, g0, encoder, glass_bytes);
        }
        if !glass_idx_bytes.is_empty() {
            stage(&mut self.staging, queue, direct_queue, g1, encoder, glass_idx_bytes);
        }
        drop(glass_upload);
        let views = [depth, &self.sun_atlas, &self.sun_grid, &self.local_grid];
        let buffers = [&self.lights, g0, g1, &self.places];
        let depth_bg = {
            let _bind = rustudio_core::bench::scope("fx_depth_binding");
            if self.depth_binding.as_ref().is_none_or(|cached| {
                !cached.views.iter().eq(views) || !cached.buffers.iter().eq(buffers)
            }) {
                self.depth_binding = Some(DepthBinding {
                    views: views.map(Clone::clone),
                    buffers: buffers.map(Clone::clone),
                    group: device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("world gui depth"),
                        layout: &self.depth_bgl,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(depth) },
                            wgpu::BindGroupEntry { binding: 1, resource: self.tone_buf.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.sun_atlas) },
                            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.sun_sampler) },
                            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.sun_grid) },
                            wgpu::BindGroupEntry { binding: 5, resource: self.lights.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 6, resource: g0.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 7, resource: g1.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 8, resource: self.places.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(&self.local_grid) },
                        ],
                    }),
                });
            }
            self.depth_binding.as_ref().expect("depth bindings initialized").group.clone()
        };
        let _buffers = rustudio_core::bench::scope("fx_draw_buffer_upload");
        let [b0, b1, b2, b3, b4] = &self.bufs;
        if !self.scratch_indices.is_empty() {
            let _upload = rustudio_core::bench::scope("gui_world_mesh_upload");
            fill_existing(&mut self.staging, queue, direct_queue, encoder, b0, vert_bytes);
            fill_existing(&mut self.staging, queue, direct_queue, encoder, b1, idx_bytes);
        }
        fill_existing(&mut self.staging, queue, direct_queue, encoder, b2, strip_bytes);
        fill_existing(&mut self.staging, queue, direct_queue, encoder, b3, strip_idx_bytes);
        fill_existing(&mut self.staging, queue, direct_queue, encoder, b4, part_bytes);
        if !self.surface.pending.is_empty() {
            let _upload = rustudio_core::bench::scope("gui_surface_upload");
            rustudio_core::bench::add("count: gui_surface_new_verts", self.surface.pending.len() as f64, 1);
            let data: &[u8] = bytemuck::cast_slice(&self.surface.pending);
            if let (Some(buf), Some(size)) = (&self.surface.buf, wgpu::BufferSize::new(data.len() as u64)) {
                let at = (self.surface.write_at * std::mem::size_of::<SurfaceVertex>()) as u64;
                if direct_queue {
                    queue.write_buffer(buf, at, data);
                } else {
                    self.staging.write_buffer(encoder, buf, at, size).copy_from_slice(data);
                }
                self.surface.flushed();
            }
        }
        if surfaces {
            stage(&mut self.staging, queue, direct_queue, &self.places, encoder, bytemuck::cast_slice(&self.surface.places));
        }
        if !direct_queue {
            self.staging.finish_and_recall_on_submit(encoder);
        }
        Some(Upload { depth_bg })
    }

    fn clear_scratch(&mut self) {
        const MAX_VERTS_CAP: usize = 131_072;
        const MAX_INDICES_CAP: usize = 262_144;
        const MAX_DRAWS_CAP: usize = 4_096;
        self.scratch_draws.clear();
        if self.scratch_draws.capacity() > MAX_DRAWS_CAP {
            self.scratch_draws.shrink_to(MAX_DRAWS_CAP);
        }
        self.scratch_vertices.clear();
        if self.scratch_vertices.capacity() > MAX_VERTS_CAP {
            self.scratch_vertices.shrink_to(MAX_VERTS_CAP);
        }
        self.scratch_indices.clear();
        if self.scratch_indices.capacity() > MAX_INDICES_CAP {
            self.scratch_indices.shrink_to(MAX_INDICES_CAP);
        }
    }

    fn record(&self, pass: &mut wgpu::RenderPass<'_>, pipes: [&wgpu::RenderPipeline; 8], up: &Upload) {
        pass.set_bind_group(0, &up.depth_bg, &[]);
        let mut bound = None;
        for (kind, bg, start, end) in &self.scratch_draws {
            if bound != Some(*kind) {
                let [b0, b1, b2, b3, b4] = &self.bufs;
                match kind {
                    Kind::Gui => {
                        let (Some(vb), Some(ib)) = (b0, b1) else { continue };
                        pass.set_pipeline(pipes[0]);
                        pass.set_vertex_buffer(0, vb.slice(..));
                        pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                    }
                    Kind::Surface => {
                        let (Some(vb), Some(ib)) = (&self.surface.buf, b1) else { continue };
                        pass.set_pipeline(pipes[4]);
                        pass.set_vertex_buffer(0, vb.slice(..));
                        pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                    }
                    Kind::Strip => {
                        let (Some(vb), Some(ib)) = (b2, b3) else { continue };
                        pass.set_pipeline(pipes[1]);
                        pass.set_vertex_buffer(0, vb.slice(..));
                        pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                    }
                    Kind::Particles => {
                        let Some(vb) = b4 else { continue };
                        pass.set_pipeline(pipes[2]);
                        pass.set_vertex_buffer(0, vb.slice(..));
                    }
                    Kind::Sparkles => {
                        let Some(vb) = b4 else { continue };
                        pass.set_pipeline(pipes[3]);
                        pass.set_vertex_buffer(0, vb.slice(..));
                    }
                    Kind::CurveAdd => {
                        let Some(vb) = b4 else { continue };
                        pass.set_pipeline(pipes[5]);
                        pass.set_vertex_buffer(0, vb.slice(..));
                    }
                    Kind::CurveCrazy => {
                        let Some(vb) = b4 else { continue };
                        pass.set_pipeline(pipes[6]);
                        pass.set_vertex_buffer(0, vb.slice(..));
                    }
                    Kind::CurveModulate => {
                        let Some(vb) = b4 else { continue };
                        pass.set_pipeline(pipes[7]);
                        pass.set_vertex_buffer(0, vb.slice(..));
                    }
                }
                bound = Some(*kind);
            }
            pass.set_bind_group(1, bg, &[]);
            let tris = match kind {
                Kind::Particles | Kind::Sparkles | Kind::CurveAdd | Kind::CurveCrazy | Kind::CurveModulate => {
                    2 * (end - start)
                }
                _ => (end - start) / 3,
            };
            rustudio_core::bench::perf::draw(rustudio_core::bench::perf::UI3D, 1, tris as u64);
            match kind {
                Kind::Particles | Kind::Sparkles | Kind::CurveAdd | Kind::CurveCrazy | Kind::CurveModulate => {
                    pass.draw(0..6, *start..*end)
                }
                _ => pass.draw_indexed(*start..*end, 0, 0..1),
            }
        }
    }

    /// Draws the world GUIs among `batches` onto `target` (the shown view),
    /// tested against `depth`. Effects go through `effects`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        rs: &egui_wgpu::RenderState,
        target: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        batches: &[GuiBatch],
        tone_curve: Option<[f32; 5]>,
        fog: [f32; 4],
        fog_rgb: [f32; 3],
    ) {
        let mut enc = rs.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("world gui") });
        let Some(up) = self.upload(rs, &mut enc, depth, batches, None, tone_curve, fog, fog_rgb, 1.0) else { return };
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("world gui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.record(
                &mut pass,
                [
                    &self.pipeline,
                    &self.strip_pipeline,
                    &self.particle_pipeline,
                    &self.sparkles_pipeline,
                    &self.surface_pipelines[0],
                    &self.curve_add_pipeline,
                    &self.curve_crazy_pipeline,
                    &self.curve_modulate_pipeline,
                ],
                &up,
            );
        }
        self.clear_scratch();
        crate::gpu_timing::submit(&rs.device, &rs.queue, "gpu: world gui", [enc]);
    }

    /// Draws world GUIs and effects directly into the scene's R10G10B10A2
    /// sqrt-encoded buffer `hdr` (before postprocessing), recorded into `enc`.
    #[allow(clippy::too_many_arguments)]
    pub fn effects(
        &mut self,
        rs: &egui_wgpu::RenderState,
        enc: &mut wgpu::CommandEncoder,
        hdr: &wgpu::TextureView,
        size: [u32; 2],
        depth: &wgpu::TextureView,
        batches: &[GuiBatch],
        fx: Option<&FxFrame>,
        tone_curve: Option<[f32; 5]>,
        fog: [f32; 4],
        fog_rgb: [f32; 3],
        exposure: f32,
    ) {
        let fx_any = fx.is_some_and(|f| !f.draws.is_empty());
        if !fx_any && batches.iter().all(GuiBatch::is_empty) {
            return;
        }
        let _ = size;
        self.sync_oom_pressure();
        let up = {
            let _b = rustudio_core::bench::scope("fx_upload");
            self.upload(rs, enc, depth, batches, fx, tone_curve, fog, fog_rgb, exposure)
        };
        let Some(up) = up else { return };
        let _b = rustudio_core::bench::scope("fx_encode");
        // The main scene target (`hdr`) is already Studio's R10G10B10A2_UNORM
        // sqrt-encoded buffer, so world GUIs and effects blend directly into it
        // with zero intermediate texture VRAM or encode/decode passes.
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("effects"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: hdr,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.record(
                &mut pass,
                [
                    &self.fx_pipeline,
                    &self.strip_pipeline,
                    &self.particle_pipeline,
                    &self.sparkles_pipeline,
                    &self.surface_pipelines[1],
                    &self.curve_add_pipeline,
                    &self.curve_crazy_pipeline,
                    &self.curve_modulate_pipeline,
                ],
                &up,
            );
        }
        self.clear_scratch();
        crate::gpu_timing::mark(enc, "gpu: world gui effects");
    }
}

#[cfg(test)]
mod tests {
    use super::{mip_dirty_rect, push_surface, GuiBatch, SurfacePlace, SurfaceStore};
    use egui::epaint::{Mesh, Vertex};
    use rbx_dom_weak::types::Ref;
    use std::sync::Arc;

    fn fan(n: usize, texture: u64) -> Arc<Mesh> {
        let mut m = Mesh::with_texture(egui::TextureId::Managed(texture));
        for i in 0..n {
            m.vertices.push(Vertex { pos: egui::pos2(i as f32, texture as f32), uv: egui::pos2(0.5, 0.5), color: egui::Color32::WHITE });
        }
        for i in 1..n as u32 - 1 {
            m.indices.extend([0, i, i + 1]);
        }
        Arc::new(m)
    }

    /// A SurfaceGui's kept meshes are uploaded the first frame they are
    /// drawn, once per GUI, and drawn from there with nothing uploaded; a
    /// frame that draws nothing leaves its new vertices for the next one;
    /// a full buffer starts over with the frame's meshes alone.
    #[test]
    fn kept_surface_meshes_are_uploaded_once() {
        let mut dom = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
        let a = dom.insert(dom.root_ref(), rbx_dom_weak::InstanceBuilder::new("SurfaceGui"));
        let b = dom.insert(dom.root_ref(), rbx_dom_weak::InstanceBuilder::new("SurfaceGui"));
        let place = |k: f32| SurfacePlace { clip: [[k; 4]; 3], rel: [[k; 4]; 3] };
        let frame = |list: &[(Ref, f32, &Arc<Mesh>)]| {
            let mut out = Vec::new();
            for (root, k, m) in list {
                push_surface(&mut out, *root, place(*k), Arc::clone(m));
            }
            out
        };
        let indices = |store: &SurfaceStore, batches: &[GuiBatch]| {
            let mut out = Vec::new();
            for g in batches {
                store.indices(g.surface.as_ref().expect("surface"), &mut out);
            }
            out
        };
        let (m1, m2, m3) = (fan(4, 1), fan(6, 1), fan(5, 2));
        let mut store = SurfaceStore::default();
        let mut allocs = Vec::new();
        // Every mesh new; m1, drawn by both GUIs, kept once for each.
        let f1 = frame(&[(a, 1.0, &m1), (a, 1.0, &m2), (b, 2.0, &m3), (b, 2.0, &m1)]);
        assert_eq!(f1.len(), 3);
        assert!(store.prepare(&f1, |_, n| {
            allocs.push(n);
            n
        }));
        assert_eq!(allocs, [1 << 16]);
        assert_eq!((store.write_at, store.pending.len()), (0, 19));
        assert_eq!(store.places, [place(1.0), place(2.0)]);
        let first = indices(&store, &f1);
        let want: Vec<([f32; 2], u32)> = f1
            .iter()
            .flat_map(|g| {
                let s = g.surface.as_ref().unwrap();
                let slot = u32::from(s.root == b);
                s.meshes.iter().flat_map(move |m| m.indices.iter().map(move |&i| ([m.vertices[i as usize].pos.x, m.vertices[i as usize].pos.y], slot)))
            })
            .collect();
        let got: Vec<([f32; 2], u32)> = first.iter().map(|&i| (store.pending[i as usize].pos, store.pending[i as usize].slot)).collect();
        assert_eq!(got, want);
        store.flushed();
        // The same meshes, moved: nothing to upload, the same indices.
        let f2 = frame(&[(a, 3.0, &m1), (a, 3.0, &m2), (b, 2.0, &m3), (b, 2.0, &m1)]);
        assert!(store.prepare(&f2, |_, _| unreachable!()));
        assert!(store.pending.is_empty());
        assert_eq!(indices(&store, &f2), first);
        assert_eq!(store.places[0], place(3.0));
        // New meshes go after the kept ones; a frame that drew nothing
        // (not flushed) leaves its vertices to the next.
        let (m4, m5) = (fan(7, 1), fan(3, 1));
        assert!(store.prepare(&frame(&[(a, 1.0, &m1), (a, 1.0, &m4)]), |_, _| unreachable!()));
        assert_eq!((store.write_at, store.pending.len()), (19, 7));
        assert!(store.prepare(&frame(&[(a, 1.0, &m5)]), |_, _| unreachable!()));
        assert_eq!((store.write_at, store.pending.len()), (19, 10));
        store.flushed();
        // Full: the frame's meshes alone, from the start.
        let big = fan(70_000, 1);
        allocs.clear();
        assert!(store.prepare(&frame(&[(b, 1.0, &m3), (a, 1.0, &big)]), |_, n| {
            allocs.push(n);
            n
        }));
        assert_eq!(allocs, [(2 * 70_005usize).next_power_of_two()]);
        assert_eq!((store.write_at, store.pending.len()), (0, 70_005));
        assert_eq!((store.pending[0].slot, store.pending[5].slot), (0, 1));
    }

    #[test]
    fn partial_mips_cover_every_bilinear_tap_of_the_dirty_texel() {
        for source in 1u32..=33 {
            for target in [source, (source / 2).max(1)] {
                for dirty in 0..source {
                    let [left, _, right, _] = mip_dirty_rect(
                        [dirty, 0, dirty + 1, 1], [source, 1], [target, 1],
                    );
                    for dst in 0..target {
                        let sample = (f64::from(dst) + 0.5) * f64::from(source) / f64::from(target) - 0.5;
                        let first = (sample.floor() as i32).clamp(0, source as i32 - 1) as u32;
                        let second = (sample.ceil() as i32).clamp(0, source as i32 - 1) as u32;
                        if first == dirty || second == dirty {
                            assert!((left..right).contains(&dst), "{source} -> {target}, src {dirty}, dst {dst}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn mip_dirty_rect_clamps_out_of_bounds_inputs_safely() {
        // Out-of-bounds dirty rect (e.g. stale atlas rect against smaller texture)
        // must never underflow or exceed target bounds.
        let r = mip_dirty_rect([830, 400, 900, 450], [512, 256], [512, 256]);
        assert!(r[0] < r[2] && r[2] <= 512, "x out of bounds: {r:?}");
        assert!(r[1] < r[3] && r[3] <= 256, "y out of bounds: {r:?}");
        // Downsampled through every mip level down to 1x1 stays valid.
        let mut rect = [830, 400, 900, 450];
        let mut src = [1024, 512];
        for l in 0..=10 {
            let dst = [(1024u32 >> l).max(1), (512u32 >> l).max(1)];
            rect = mip_dirty_rect(rect, src, dst);
            assert!(rect[0] < rect[2] && rect[2] <= dst[0], "level {l}: {rect:?} vs {dst:?}");
            assert!(rect[1] < rect[3] && rect[3] <= dst[1], "level {l}: {rect:?} vs {dst:?}");
            src = dst;
        }
    }

    #[test]
    fn curve_add_shader_validates() {
        use egui_wgpu::wgpu;
        let base = super::SHADER.replace("texture_depth_multisampled_2d", "texture_depth_2d");
        let src = format!(
            "const EVSM_POS_EXP: f32 = {:?};\nconst EVSM_NEG_EXP: f32 = {:?};\nconst EVSM_SHADOW_BIAS: f32 = {:?};\nconst EVSM_BLEED_CUT: f32 = {:?};\n{}{base}",
            rustudio_core::mech::EVSM_POS_EXP,
            rustudio_core::mech::EVSM_NEG_EXP,
            rustudio_core::mech::EVSM_SHADOW_BIAS,
            rustudio_core::mech::EVSM_BLEED_CUT,
            super::fx_constants(),
        );
        let module = wgpu::naga::front::wgsl::parse_str(&src)
            .unwrap_or_else(|e| panic!("world_gui WGSL parse failed: {}", e.emit_to_string(&src)));
        let _info = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("world_gui WGSL validation failed");
        assert!(module.entry_points.iter().any(|e| e.name == "fs_fx_curve_add"));
        assert!(module.entry_points.iter().any(|e| e.name == "fs_hdr_curve_add"));
        assert!(module.entry_points.iter().any(|e| e.name == "fs_fx_curve_crazy"));
        assert!(module.entry_points.iter().any(|e| e.name == "fs_hdr_curve_crazy"));
        assert!(module.entry_points.iter().any(|e| e.name == "fs_fx_curve_modulate"));
        assert!(module.entry_points.iter().any(|e| e.name == "fs_hdr_curve_modulate"));
        assert!(module.entry_points.iter().any(|e| e.name == "vs_surface"));
        assert!(module.entry_points.iter().any(|e| e.name == "fs_fx_gui"));
        assert!(module.entry_points.iter().any(|e| e.name == "fs_hdr_gui"));
    }

    #[test]
    fn uniform_fallback_shader_validates_and_layouts_match() {
        use egui_wgpu::wgpu;
        assert_eq!(std::mem::size_of::<super::SurfacePlace>(), 96);
        assert_eq!(std::mem::size_of::<super::GuiVertex>(), 60);
        // Mirror WorldGuiPass::new's non-storage-buffer (WebGL2 / OpenGL 4.0) rewrite.
        let base = super::SHADER
            .replace("texture_depth_multisampled_2d", "texture_depth_2d")
            .replace(
                "@group(0) @binding(5) var<storage, read> lights: array<Light>;",
                "@group(0) @binding(5) var<uniform> lights: array<Light, 64>;",
            )
            .replace(
                "@group(0) @binding(6) var<storage, read> glass: array<Glass>;",
                "@group(0) @binding(6) var<uniform> glass: array<Glass, 64>;",
            )
            .replace(
                "@group(0) @binding(7) var<storage, read> glass_idx: array<u32>;",
                "@group(0) @binding(7) var<uniform> glass_idx: array<vec4<u32>, 64>;",
            )
            .replace(
                "@group(0) @binding(8) var<storage, read> places: array<Place>;",
                &format!(
                    "@group(0) @binding(8) var<uniform> places: array<Place, {}>;",
                    super::UNIFORM_MAX_PLACES
                ),
            )
            .replace(
                "let g = glass[glass_idx[list.x + i]];",
                "let slot = list.x + i; if (slot >= 256u) { break; } let gi = glass_idx[slot >> 2u][slot & 3u]; if (gi >= 64u) { continue; } let g = glass[gi];",
            );
        let src = format!(
            "const EVSM_POS_EXP: f32 = {:?};\nconst EVSM_NEG_EXP: f32 = {:?};\nconst EVSM_SHADOW_BIAS: f32 = {:?};\nconst EVSM_BLEED_CUT: f32 = {:?};\n{}{base}",
            rustudio_core::mech::EVSM_POS_EXP,
            rustudio_core::mech::EVSM_NEG_EXP,
            rustudio_core::mech::EVSM_SHADOW_BIAS,
            rustudio_core::mech::EVSM_BLEED_CUT,
            super::fx_constants(),
        );
        let module = wgpu::naga::front::wgsl::parse_str(&src)
            .unwrap_or_else(|e| panic!("world_gui uniform WGSL parse failed: {}", e.emit_to_string(&src)));
        let _info = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("world_gui uniform WGSL validation failed");
    }

    /// The world GUI pass and the main view (`postfx.wgsl` `apply_tonemap`,
    /// Default) use the exact same display-referred tone curve with no extra `sqrt`.
    #[test]
    fn world_gui_tone_curve_is_the_main_views() {
        let [a, b, c, d, e] = rustudio_core::mech::TONE_CURVE_DEFAULT;
        let postfx = include_str!("postfx.wgsl");
        let main = &postfx[postfx.find("// Studio Default tonemapper").unwrap()..];
        let main = &main[..main.find('}').unwrap()];
        assert!(main.contains(&format!("y * {a:?}")), "{main}");
        for k in [b, c, d] {
            assert!(main.contains(&format!("vec3<f32>({k:?})")), "{k} in {main}");
        }
        assert_eq!(e, 1.0, "postfx's Default branch has no output scale");
        let gui = &super::SHADER[super::SHADER.find("fn tonemap(").unwrap()..];
        let gui = &gui[..gui.find("\n}").unwrap()];
        let curved = &gui[gui.find("if (tone.e_on.y > 0.5)").unwrap()..];
        let curved = &curved[..curved.find('}').unwrap()];
        assert!(
            curved.contains("return clamp(y * (a * y + b) / (y * (a * y + c) + d) * tone.e_on.x"),
            "{curved}"
        );
        assert!(!curved.contains("sqrt"), "{curved}");
        let curve = |x: f32| x * (a * x + b) / (x * (a * x + c) + d) * e;
        for (x, level) in [(0.25, 129.5), (2.0, 245.2), (4.0, 253.4)] {
            assert!((curve(x) * 255.0 - level).abs() < 0.05, "{x}: {}", curve(x) * 255.0);
        }
    }
}
