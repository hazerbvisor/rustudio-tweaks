//! Which local light shadow faces to redraw this frame (render.rs draws
//! them), after Studio's ShadowMapSystem:
//!
//! - Each face (cube face, or a SurfaceLight's one projection) keeps its
//!   static casters in a cache and redraws them only when the light or the
//!   static scene it sees changes; moving casters are drawn on top of a copy
//!   of that cache, and only in the faces they touch [verified: Studio 0.748
//!   ShadowObjectPointNew::updateLegacyRenderNodes keeps a Timestamp per face
//!   of the sleeping nodes in that face's frustum (Timestamp::addNode when
//!   CullableSceneNode::isSleeping) and one of all its nodes, and marks a face
//!   1 (moving nodes changed) or 2 (sleeping ones too);
//!   ShadowMapSystemImplNew::updateStaticObjectDepthCache /
//!   SleepingShadowCasterDepthCache hold the sleeping casters' depth].
//! - At most `budget` lights are brought up to date per frame, the most
//!   urgent first: camera distance ÷ (frames waited + 1), a tenth of that
//!   for a light with nothing drawn yet [verified:
//!   ShadowMapSystemImpl::allocateShadowViewportsAndBuildFrustums sorts by
//!   distance × (0.1 without a chart) ÷ (frame − lastUpdateFrame + 1) ÷ chart
//!   size, lights already up to date last (100500), then updates the first
//!   FrameRateManager::getShadowMapUpdatesPerFrame; the rest keep their
//!   charts].
//! - A light's shadow fades in over LSHADOW_FADE_IN_S once first drawn
//!   [verified: allocateShadowViewportsAndBuildFrustums calls
//!   ShadowObjectBase::updateFade with clamp(FInt RenderLocalLightFadeInMs
//!   × 0.001, 0.1, 1) seconds; that it fades the shadow (not the light) is
//!   read from it living on the shadow object].

use glam::Vec3;

pub const FACES: usize = 6;

/// A shadowed light as gathered this frame.
#[derive(Clone, Debug)]
pub struct LightIn {
    /// Its atlas slot (LightRaw.extra.w).
    pub slot: usize,
    /// Hash of everything its face projections depend on.
    pub params: u64,
    pub pos: Vec3,
    pub range: f32,
    /// LightRaw.color.w: 0 point, 1 spot, 2 surface.
    pub kind: f32,
    /// Distance from the camera (priority).
    pub dist: f32,
    /// 6 cube faces, or 1 projected face.
    pub faces: usize,
    /// Per face: hash of the moving casters drawn into it (0 = none).
    pub movers: [u64; FACES],
    /// Where its faces are to be drawn (Atlas); a new place redraws all.
    pub place: Place,
}

/// One light to redraw: `statics` the faces whose static cache is redrawn,
/// `live` the faces copied from that cache with the moving casters drawn on
/// top (always including `statics`). Bit f = face f.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Update {
    pub slot: usize,
    pub statics: u8,
    pub live: u8,
}

#[derive(Clone, Debug, Default)]
struct SlotState {
    /// The light its cells hold (params), and where it was.
    params: Option<u64>,
    pos: Vec3,
    range: f32,
    kind: f32,
    /// The static scene generation its static cells were drawn at.
    statics: u64,
    /// Faces whose static casters changed in place since drawn.
    static_dirty: u8,
    movers: [u64; FACES],
    place: Option<Place>,
    last_update: u64,
    /// When the light was first drawn (its shadow fades in from then);
    /// None while its cells hold nothing of it.
    drawn_at: Option<f64>,
}

#[derive(Default)]
pub struct Planner {
    slots: Vec<SlotState>,
    frame: u64,
    /// Lights left waiting by the budget on the last plan.
    pub waiting: usize,
}

fn all_faces(n: usize) -> u8 {
    ((1u16 << n.min(FACES)) - 1) as u8
}

impl Planner {
    fn slot(&mut self, slot: usize) -> &mut SlotState {
        if self.slots.len() <= slot {
            self.slots.resize_with(slot + 1, SlotState::default);
        }
        &mut self.slots[slot]
    }

    /// Static casters changed in place in these faces of `slot`.
    pub fn mark_static_dirty(&mut self, slot: usize, faces: u8) {
        self.slot(slot).static_dirty |= faces;
    }

    /// Plans made so far (changes every frame).
    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// The slot's light is gone (its faces' place freed): nothing of it
    /// is drawn any more.
    pub fn forget(&mut self, slot: usize) {
        if let Some(s) = self.slots.get_mut(slot) {
            *s = SlotState::default();
        }
    }

    /// The updates for this frame, most urgent first, at most `budget`.
    /// `statics` is the static scene's generation; `now` seconds.
    pub fn plan(&mut self, lights: &[LightIn], statics: u64, budget: usize, now: f64) -> Vec<Update> {
        self.frame += 1;
        let frame = self.frame;
        let mut due: Vec<(f32, Update)> = Vec::new();
        for l in lights {
            let st = self.slot(l.slot);
            // A different light in the slot (it was given to another, or
            // this one teleported far away): nothing of it is drawn yet.
            let max_range = l.range.max(st.range);
            let same = st.params.is_some()
                && st.kind == l.kind
                && (l.pos - st.pos).length() <= max_range
                && (l.range - st.range).abs() <= max_range;
            if !same {
                st.drawn_at = None;
            }
            let all = all_faces(l.faces);
            let moved = st.place != Some(l.place);
            let statics_mask = if moved || st.params != Some(l.params) || st.statics != statics || st.drawn_at.is_none() {
                all
            } else {
                st.static_dirty & all
            };
            let mut live = statics_mask;
            for f in 0..l.faces.min(FACES) {
                if st.movers[f] != l.movers[f] {
                    live |= 1 << f;
                }
            }
            if live == 0 {
                st.last_update = frame;
                continue;
            }
            // (Studio also divides by the chart's size: big faces first)
            let fresh = if st.drawn_at.is_none() { 0.1 } else { 1.0 };
            let waited = frame.saturating_sub(st.last_update) as f32;
            let size = if l.place.big { 2.0 } else { 1.0 };
            due.push((l.dist.max(0.01) * fresh / waited.max(1.0) / size, Update { slot: l.slot, statics: statics_mask, live }));
        }
        due.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.waiting = due.len().saturating_sub(budget);
        due.truncate(budget);
        let by_slot: std::collections::HashMap<usize, &LightIn> = lights.iter().map(|l| (l.slot, l)).collect();
        let mut out = Vec::with_capacity(due.len());
        for (_, u) in due {
            let l = by_slot[&u.slot];
            let st = self.slot(u.slot);
            st.params = Some(l.params);
            st.pos = l.pos;
            st.range = l.range;
            st.kind = l.kind;
            st.statics = statics;
            st.static_dirty &= !u.statics;
            st.movers = l.movers;
            st.place = Some(l.place);
            st.last_update = frame;
            st.drawn_at.get_or_insert(now);
            out.push(u);
        }
        out
    }

    /// Whether `slot` has been drawn at least once for its current light.
    pub fn is_drawn(&self, slot: usize) -> bool {
        self.slots.get(slot).and_then(|s| s.drawn_at).is_some()
    }

    /// How much of the slot's shadow shows (0 while nothing of its light is
    /// drawn, then up to 1 over LSHADOW_FADE_IN_S).
    pub fn fade(&self, slot: usize, now: f64) -> f32 {
        match self.slots.get(slot).and_then(|s| s.drawn_at) {
            Some(t) => ((now - t) as f32 / rustudio_core::mech::LSHADOW_FADE_IN_S).clamp(0.0, 1.0),
            None => 0.0,
        }
    }
}

/// Studio's per-frame light update budget at quality `level` (1..=21):
/// FInt RenderLocalLightUpdatesMin 2 to Max 8, linear in level / 21
/// [verified: FrameRateManager::getShadowMapUpdatesPerFrame_INTERNAL;
/// the flag defaults are in assets/engine-flag-defaults.json].
pub fn updates_per_frame(level: u8) -> usize {
    use rustudio_core::mech::{LSHADOW_UPDATES_MAX, LSHADOW_UPDATES_MIN};
    let lo = LSHADOW_UPDATES_MIN.min(8);
    let lo = if lo >= 2 { lo } else { 1 };
    let hi = LSHADOW_UPDATES_MAX.min(8).max(lo);
    (lo as f32 + (hi - lo) as f32 * f32::from(level) / 21.0) as usize
}

/// Whether a caster of radius `r` whose centre is `dist` studs from the
/// light covers fewer than `cull_texels` texels of radius in a `face_px`
/// face (Studio culls each light frustum's casters by their projected
/// size: getCullPixelsOverTargetHeightShadowMap(chart height) in
/// ShadowFrustumDispatchView::reset, the same pixel rule as the sun's
/// cascades, quality::Profile::shadow_cull_texels).
pub fn too_small(r: f32, dist: f32, face_px: f32, cull_texels: f32) -> bool {
    let d = (dist - r).max(rustudio_core::mech::LSHADOW_NEAR);
    r / (d * rustudio_core::mech::LSHADOW_TAN_HALF_FOV) * face_px * 0.5 < cull_texels
}

/// A light's faces in the atlas: a block of 3 × 2 faces at block (col,
/// row) of the small-block grid; a big block takes 2 × 2 small blocks and
/// faces twice the side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub col: u8,
    pub row: u8,
    pub big: bool,
}

impl Place {
    /// The face side in pixels (`unit` a small face's).
    pub fn face_px(self, unit: u32) -> u32 {
        if self.big { unit * 2 } else { unit }
    }

    /// Face `f`'s top-left pixel.
    pub fn face_origin(self, f: usize, unit: u32) -> (u32, u32) {
        let s = self.face_px(unit);
        (u32::from(self.col) * 3 * unit + (f % 3) as u32 * s, u32::from(self.row) * 2 * unit + (f / 3) as u32 * s)
    }

    fn blocks(self) -> impl Iterator<Item = (usize, usize)> {
        let n = if self.big { 2 } else { 1 };
        (0..n).flat_map(move |dy| (0..n).map(move |dx| (usize::from(self.col) + dx, usize::from(self.row) + dy)))
    }
}

/// Which small blocks of the atlas each light's Place holds.
pub struct Atlas {
    cols: usize,
    rows: usize,
    owner: Vec<Option<usize>>,
    placed: std::collections::HashMap<usize, Place>,
}

impl Atlas {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self { cols, rows, owner: vec![None; cols * rows], placed: Default::default() }
    }

    /// Small blocks in all.
    pub fn blocks(&self) -> usize {
        self.cols * self.rows
    }

    /// Where `slot`'s faces are.
    pub fn place(&self, slot: usize) -> Option<Place> {
        self.placed.get(&slot).copied()
    }

    fn free(&self, p: Place) -> bool {
        p.blocks().all(|(c, r)| c < self.cols && r < self.rows && self.owner[r * self.cols + c].is_none())
    }

    /// Takes a free place for `slot` (kept apart until `commit` or
    /// `release`): big ones from the start, small ones from the end, so
    /// the small don't break up the room the big need.
    pub fn reserve(&mut self, slot: usize, big: bool) -> Option<Place> {
        let found = if big {
            (0..self.rows / 2)
                .flat_map(|r| (0..self.cols / 2).map(move |c| Place { col: (c * 2) as u8, row: (r * 2) as u8, big: true }))
                .find(|p| self.free(*p))
        } else {
            (0..self.cols * self.rows).rev().map(|i| Place { col: (i % self.cols) as u8, row: (i / self.cols) as u8, big: false }).find(|p| self.free(*p))
        }?;
        for (c, r) in found.blocks() {
            self.owner[r * self.cols + c] = Some(slot);
        }
        Some(found)
    }

    pub fn release(&mut self, p: Place) {
        for (c, r) in p.blocks() {
            self.owner[r * self.cols + c] = None;
        }
    }

    /// `slot`'s faces are now drawn at `p` (a reserved place): its old place is freed.
    pub fn commit(&mut self, slot: usize, p: Place) {
        if let Some(old) = self.placed.insert(slot, p) {
            if old != p {
                self.release(old);
            }
        }
    }

    /// Frees the places of the slots not in `keep`; returns those slots.
    pub fn retain(&mut self, keep: impl Fn(usize) -> bool) -> Vec<usize> {
        let gone: Vec<(usize, Place)> = self.placed.iter().filter(|(s, _)| !keep(**s)).map(|(s, p)| (*s, *p)).collect();
        for &(s, p) in &gone {
            self.placed.remove(&s);
            self.release(p);
        }
        gone.into_iter().map(|(s, _)| s).collect()
    }
}

/// Studio's shadow chart side for a light, with its hysteresis: the light's
/// sphere projected on screen (its radius ÷ (depth × tan(fov / 2)), 1 when
/// the camera is inside it or behind) × 300 px, rounded up to 128 px, 64 to
/// 384 [verified: Studio 0.748 projectLightAndGetShadowMapSize, called by
/// ShadowObjectPoint/Spot::estimateShadowmapSize with getPointSize 384:
/// AtlasAllocator::alignChartSize(128/64) steps and bounds, a third of a
/// step of hysteresis toward the last change while within it].
#[derive(Clone, Copy, Debug, Default)]
pub struct ChartSize {
    pub px: f32,
    dir: f32,
}

impl ChartSize {
    pub fn update(&mut self, proj: f32) -> f32 {
        let target = proj.clamp(0.0, 1.0) * 300.0;
        let band = 128.0 / 3.0;
        if (self.px - target).abs() > band {
            self.dir = 0.0;
        }
        let size = (((target + band * self.dir) / 128.0).ceil() * 128.0).clamp(64.0, 384.0);
        if size != self.px {
            self.dir = if size < self.px { -1.0 } else { 1.0 };
            self.px = size;
        }
        size
    }
}

/// Which lights get big faces: those whose Studio chart is 256 px or more,
/// nearest first, while the atlas stays at most LSHADOW_ATLAS_USE full in
/// small blocks [verified: Studio downscales charts past FInt
/// RenderMaxShadowAtlasUsageBeforeDownscale 650 ‰
/// (ShadowObjectBase::downscaleShadowmap)]. `wants` is (chart px, camera
/// distance) per light.
pub fn big_faces(wants: &[(f32, f32)], blocks: usize) -> Vec<bool> {
    let room = (blocks as f32 * rustudio_core::mech::LSHADOW_ATLAS_USE) as usize;
    let mut spare = room.saturating_sub(wants.len());
    let mut order: Vec<usize> = (0..wants.len()).filter(|&i| wants[i].0 >= 256.0).collect();
    order.sort_by(|&a, &b| wants[a].1.total_cmp(&wants[b].1));
    let mut out = vec![false; wants.len()];
    for i in order {
        if spare < 3 {
            break;
        }
        spare -= 3;
        out[i] = true;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn light(slot: usize, dist: f32) -> LightIn {
        let place = Place { col: slot as u8, row: 0, big: false };
        LightIn { slot, params: 7 + slot as u64, pos: Vec3::new(slot as f32 * 100.0, 0.0, 0.0), range: 16.0, kind: 0.0, dist, faces: 6, movers: [0; 6], place }
    }

    #[test]
    fn a_light_moved_in_the_atlas_is_drawn_again_whole() {
        let mut p = Planner::default();
        let mut lights = [light(0, 5.0)];
        p.plan(&lights, 1, 8, 0.0);
        lights[0].place = Place { col: 0, row: 0, big: true };
        assert_eq!(p.plan(&lights, 1, 8, 0.1), vec![Update { slot: 0, statics: 0x3f, live: 0x3f }]);
    }

    #[test]
    fn atlas_places_big_from_the_start_and_small_from_the_end() {
        let mut a = Atlas::new(4, 4);
        let big = a.reserve(0, true).unwrap();
        assert_eq!(big, Place { col: 0, row: 0, big: true });
        let small = a.reserve(1, false).unwrap();
        assert_eq!(small, Place { col: 3, row: 3, big: false });
        a.commit(0, big);
        a.commit(1, small);
        // Three more big fit around the small one: 2 × 2 at (2,0), (0,2); not (2,2).
        assert_eq!(a.reserve(2, true), Some(Place { col: 2, row: 0, big: true }));
        assert_eq!(a.reserve(3, true), Some(Place { col: 0, row: 2, big: true }));
        assert_eq!(a.reserve(4, true), None);
        // Slot 1's light leaves: its block is free again.
        a.retain(|s| s != 1);
        assert_eq!(a.place(1), None);
        assert_eq!(a.reserve(4, true), Some(Place { col: 2, row: 2, big: true }));
        // Re-placing a light frees where it was.
        a.commit(0, Place { col: 0, row: 0, big: true });
        let moved = a.reserve(0, false);
        assert_eq!(moved, None, "full");
    }

    #[test]
    fn chart_size_follows_the_lights_screen_size_with_hysteresis() {
        let mut c = ChartSize::default();
        assert_eq!(c.update(0.0), 64.0);
        assert_eq!(c.update(0.2), 128.0);
        assert_eq!(c.update(0.5), 256.0);
        assert_eq!(c.update(1.0), 384.0);
        // Shrunk to 128, a light that grows a little past the step stays at
        // 128 (a third of a step back toward the last change)...
        assert_eq!(c.update(0.3), 128.0);
        assert_eq!(c.update(0.44), 128.0);
        // ...but one well past it grows.
        assert_eq!(c.update(0.6), 256.0);
        // ...and a light's sphere filling the screen is 384.
        let mut c = ChartSize::default();
        assert_eq!(c.update(2.0), 384.0);
    }

    #[test]
    fn big_faces_go_to_the_nearest_while_the_atlas_has_room() {
        // 10 blocks at 65 %: 6 usable; 3 lights take 3, one big takes 3 more.
        let wants = [(256.0, 30.0), (384.0, 10.0), (128.0, 5.0)];
        assert_eq!(big_faces(&wants, 10), vec![false, true, false]);
        assert_eq!(big_faces(&wants, 20), vec![true, true, false]);
    }

    #[test]
    fn untouched_lights_are_drawn_once() {
        let mut p = Planner::default();
        let lights = [light(0, 5.0), light(1, 50.0)];
        let first = p.plan(&lights, 1, 8, 0.0);
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|u| u.statics == 0x3f && u.live == 0x3f));
        assert!(p.plan(&lights, 1, 8, 0.1).is_empty());
    }

    #[test]
    fn a_moving_caster_redraws_only_the_faces_it_touches() {
        let mut p = Planner::default();
        let mut lights = [light(0, 5.0), light(1, 50.0)];
        p.plan(&lights, 1, 8, 0.0);
        lights[1].movers[2] = 99;
        assert_eq!(p.plan(&lights, 1, 8, 0.1), vec![Update { slot: 1, statics: 0, live: 0b100 }]);
        // It leaves: the face goes back to the static cache alone.
        lights[1].movers[2] = 0;
        assert_eq!(p.plan(&lights, 1, 8, 0.2), vec![Update { slot: 1, statics: 0, live: 0b100 }]);
        assert!(p.plan(&lights, 1, 8, 0.3).is_empty());
    }

    #[test]
    fn static_changes_redraw_the_static_cache() {
        let mut p = Planner::default();
        let lights = [light(0, 5.0)];
        p.plan(&lights, 1, 8, 0.0);
        p.mark_static_dirty(0, 0b10);
        assert_eq!(p.plan(&lights, 1, 8, 0.1), vec![Update { slot: 0, statics: 0b10, live: 0b10 }]);
        assert_eq!(p.plan(&lights, 2, 8, 0.2), vec![Update { slot: 0, statics: 0x3f, live: 0x3f }]);
    }

    #[test]
    fn the_budget_takes_the_nearest_and_the_longest_waiting() {
        let mut p = Planner::default();
        let mut lights: Vec<LightIn> = (0..4).map(|i| light(i, 10.0 * (i + 1) as f32)).collect();
        p.plan(&lights, 1, 8, 0.0);
        // Every light has a moving caster each frame; one update a frame.
        let mut order = Vec::new();
        for frame in 0..16u64 {
            for l in &mut lights {
                l.movers[0] = frame + 1;
            }
            let u = p.plan(&lights, 1, 1, 0.1);
            assert_eq!(u.len(), 1);
            assert_eq!(p.waiting, 3);
            order.push(u[0].slot);
        }
        assert_eq!(order[0], 0, "nearest first");
        for slot in 0..4 {
            assert!(order.contains(&slot), "every light gets its turn: {order:?}");
        }
    }

    #[test]
    fn a_new_light_jumps_the_queue_and_fades_in() {
        let mut p = Planner::default();
        let mut lights = vec![light(0, 5.0)];
        p.plan(&lights, 1, 8, 0.0);
        lights[0].movers[0] = 1;
        lights.push(light(1, 40.0));
        // 40 × 0.1 ÷ 2 frames waited = 2 beats 5 ÷ 1.
        assert_eq!(p.plan(&lights, 1, 1, 1.0)[0].slot, 1);
        assert_eq!(p.fade(1, 1.0), 0.0);
        assert!((p.fade(1, 1.0 + rustudio_core::mech::LSHADOW_FADE_IN_S as f64 * 0.5) - 0.5).abs() < 1e-3);
        assert_eq!(p.fade(1, 10.0), 1.0);
    }

    #[test]
    fn a_slot_given_to_another_light_hides_its_old_shadow() {
        let mut p = Planner::default();
        let mut lights = vec![light(0, 5.0), light(1, 6.0)];
        p.plan(&lights, 1, 8, 0.0);
        assert_eq!(p.fade(0, 5.0), 1.0);
        // Slot 0 now holds a light far from the old one; the budget is spent.
        lights[0].pos = Vec3::new(500.0, 0.0, 0.0);
        lights[0].params = 1234;
        lights[1].movers[0] = 3;
        let u = p.plan(&lights, 1, 0, 5.0);
        assert!(u.is_empty());
        assert_eq!(p.fade(0, 5.0), 0.0, "never sampled as the old light");
        // A lamp swinging a little keeps showing its last shadow meanwhile.
        lights[1].pos += Vec3::splat(0.2);
        lights[1].params = 99;
        p.plan(&lights, 1, 0, 5.1);
        assert_eq!(p.fade(1, 5.1), 1.0);
    }

    #[test]
    fn budget_follows_quality() {
        assert_eq!(updates_per_frame(21), 8);
        assert_eq!(updates_per_frame(1), 2);
        assert_eq!(updates_per_frame(11), 5);
    }

    #[test]
    fn tiny_casters_far_from_the_light_are_skipped() {
        // A 0.1-stud bolt 20 studs out covers ~0.24 texels of a 64 px face.
        assert!(too_small(0.1, 20.0, 64.0, 1.0));
        // A character 10 studs out covers ~6 texels.
        assert!(!too_small(2.0, 10.0, 64.0, 1.0));
    }
}
