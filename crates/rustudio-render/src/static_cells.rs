//! The static batches, kept per cell of `RENDER_CELL` studs.
//!
//! Each cell holds the anchored parts whose first draw lies in it and owns a
//! region of the static instance buffer, sorted by (pass, mesh/texture,
//! size) so each (pass, mesh/texture) is one instanced draw. A part joining
//! or leaving touches only its cell: a cell whose new parts have settled is
//! rebuilt on its own, nearest the camera first, within a per-frame budget.
//! The frame only snapshots the cell's draws and, once the static-cells
//! worker has sorted them into batches and occluders, writes the region and
//! uploads it. Roblox updates changed parts the same way, within
//! `FIntGfxPartInvalidationBudgetMs` = 4 a frame, by cluster rather than
//! the whole scene [verified: matches Roblox].
//!
//! The batches stay drawn in (pass, mesh/texture, cell) order, as one
//! whole-scene sort drew them.

use super::{
    morton, pass_of, radius_of, raw_aabb, raw_is_solid_occluder, shows, to_raw, total_order_bits, Batch, InstanceRaw, Item,
    ItemState, Pass, RefSet, Renderer, StaticLayout, CELL, HIDDEN, NO_CELL,
};
use crate::occlusion::{OccluderBox, OccluderCell};
use egui_wgpu::wgpu;
use glam::Vec3;
use rbx_dom_weak::types::Ref;
use rustudio_core::time::Instant;
use std::sync::mpsc;

/// The smallest region a cell is given (slots).
const MIN_REGION: u32 = 16;

/// One cell: its parts, its region of the static buffer and its build.
pub(super) struct Cell {
    coord: [i32; 3],
    morton: u64,
    /// The region (first slot, capacity; capacity 0: none).
    start: u32,
    cap: u32,
    /// Slots its batches use, from `start`.
    used: u32,
    /// Pending and static items whose first draw is in it.
    members: RefSet,
    /// Members waiting to join its batches (drawn per frame meanwhile).
    pending: usize,
    /// When the first of them started waiting since its last build.
    dirty_at: Option<Instant>,
    /// Slots in its batches whose part left (drawn as nothing).
    pub(super) hidden: u32,
    /// Bumped whenever its members change: a build started before is
    /// dropped (and the cell built again).
    gen: u64,
    building: bool,
    /// Its occluders (absolute slots) and their cells (`start` into these).
    occluders: Vec<OccluderBox>,
    occluder_cells: Vec<OccluderCell>,
    /// The box its batches cover.
    pub(super) bounds: Option<(Vec3, Vec3)>,
}

/// The cells, the free regions of the static buffer and the builds in
/// flight on the worker.
pub(super) struct Cells {
    pub(super) list: Vec<Cell>,
    index: std::collections::HashMap<[i32; 3], u32>,
    /// Free regions by size class (log2 of their capacity).
    free: Vec<Vec<u32>>,
    results: (mpsc::Sender<Built>, mpsc::Receiver<Built>),
    in_flight: usize,
}

impl Default for Cells {
    fn default() -> Self {
        Cells { list: Vec::new(), index: Default::default(), free: Vec::new(), results: mpsc::channel(), in_flight: 0 }
    }
}

/// One draw of a cell's snapshot.
pub(super) struct Row {
    pass: Pass,
    key: (usize, usize),
    radius: f32,
    /// The instance as snapshotted (its box and occluder; the frame writes
    /// the item's current one).
    raw: InstanceRaw,
    /// (index into the build's owners, draw index)
    owner: u32,
    draw: u32,
    /// The mesh's inscribed box when the draw can occlude.
    occluder: Option<(Vec3, Vec3)>,
}

/// A cell sorted into batches on the worker: relative slots.
pub(super) struct Built {
    cell: u32,
    gen: u64,
    owners: Vec<Ref>,
    /// Per slot: (owner, draw, radius).
    slots: Vec<(u32, u32, f32)>,
    batches: Vec<Batch>,
    occluders: Vec<OccluderBox>,
    occluder_cells: Vec<OccluderCell>,
    bounds: Option<(Vec3, Vec3)>,
}

/// Sorts a cell's draws into its region's order: (pass, mesh/texture,
/// radius descending), ties by position so the order is the same each run.
pub(super) fn build(cell: u32, gen: u64, owners: Vec<Ref>, rows: Vec<Row>) -> Built {
    let pos_bits = |r: &InstanceRaw| [r.r0[3], r.r1[3], r.r2[3]].map(total_order_bits);
    let mut order: Vec<u32> = (0..rows.len() as u32).collect();
    order.sort_unstable_by(|&a, &b| {
        let (a, b) = (&rows[a as usize], &rows[b as usize]);
        (a.pass, a.key, !total_order_bits(a.radius), pos_bits(&a.raw), a.owner, a.draw)
            .cmp(&(b.pass, b.key, !total_order_bits(b.radius), pos_bits(&b.raw), b.owner, b.draw))
    });
    let mut slots = Vec::with_capacity(rows.len());
    let mut batches: Vec<Batch> = Vec::new();
    let mut occluders = Vec::new();
    let mut bounds: Option<(Vec3, Vec3)> = None;
    for (slot, &i) in order.iter().enumerate() {
        let row = &rows[i as usize];
        let slot = slot as u32;
        slots.push((row.owner, row.draw, row.radius));
        let (lo, hi) = raw_aabb(&row.raw);
        bounds = Some(bounds.map_or((lo, hi), |(l, h)| (l.min(lo), h.max(hi))));
        match batches.last_mut() {
            Some(b) if b.pass == row.pass && b.key == row.key => {
                b.count += 1;
                b.lo = b.lo.min(lo);
                b.hi = b.hi.max(hi);
            }
            _ => batches.push(Batch { pass: row.pass, key: row.key, lo, hi, start: slot, count: 1, cell }),
        }
        if let Some((olo, ohi)) = row.occluder {
            let r = &row.raw;
            if let Some(ob) = OccluderBox::from_part(slot, r.r0, r.r1, r.r2, [r.size[0], r.size[1], r.size[2]], olo, ohi) {
                occluders.push(ob);
            }
        }
    }
    let occluder_cells = crate::occlusion::build_occluder_cells(&mut occluders, CELL);
    Built { cell, gen, owners, slots, batches, occluders, occluder_cells, bounds }
}

/// Runs `job` on the static-cells worker (inline on wasm32).
fn spawn(job: impl FnOnce() + Send + 'static) {
    #[cfg(target_arch = "wasm32")]
    {
        job();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        type Job = Box<dyn FnOnce() + Send>;
        static TX: std::sync::LazyLock<std::sync::Mutex<mpsc::Sender<Job>>> = std::sync::LazyLock::new(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            let _ = std::thread::Builder::new().name("static-cells".into()).spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                }
            });
            std::sync::Mutex::new(tx)
        });
        if let Ok(tx) = TX.lock() {
            let _ = tx.send(Box::new(job));
        }
    }
}

impl StaticLayout {
    fn cell_at(&mut self, pos: Vec3) -> u32 {
        let c = (pos / CELL).floor();
        let coord = if c.is_finite() { [c.x as i32, c.y as i32, c.z as i32] } else { [0; 3] };
        let cells = &mut self.cells;
        *cells.index.entry(coord).or_insert_with(|| {
            cells.list.push(Cell {
                coord,
                morton: morton(coord),
                start: 0,
                cap: 0,
                used: 0,
                members: RefSet::default(),
                pending: 0,
                dirty_at: None,
                hidden: 0,
                gen: 0,
                building: false,
                occluders: Vec::new(),
                occluder_cells: Vec::new(),
                bounds: None,
            });
            (cells.list.len() - 1) as u32
        })
    }

    /// `item` (just made Pending) waits to join the batches of the cell
    /// its first draw is in.
    pub(super) fn join(&mut self, r: Ref, item: &mut Item) {
        debug_assert!(item.state == ItemState::Pending && item.cell == NO_CELL);
        let pos = item.draws.first().map_or(Vec3::ZERO, |d| d.xf.pos);
        let c = self.cell_at(pos);
        item.cell = c;
        let cell = &mut self.cells.list[c as usize];
        cell.members.insert(r);
        cell.pending += 1;
        cell.gen += 1;
        cell.dirty_at.get_or_insert_with(Instant::now);
    }

    /// A stationary pending mesh can become visible or change draw keys
    /// after the worker has snapshotted the cell. Its old rows no longer
    /// describe this item, even though the cell membership hasn't changed.
    pub(super) fn invalidate_pending_draws(&mut self, item: &Item) {
        let cell = &mut self.cells.list[item.cell as usize];
        if cell.building {
            cell.gen += 1;
        }
    }

    /// `item` leaves its cell (before its state changes): its slots, if
    /// any, must be hidden first (`hide`).
    pub(super) fn leave(&mut self, r: Ref, item: &mut Item) {
        if item.cell == NO_CELL {
            return;
        }
        let cell = &mut self.cells.list[item.cell as usize];
        cell.members.remove(&r);
        if item.state == ItemState::Pending {
            cell.pending = cell.pending.saturating_sub(1);
        }
        cell.gen += 1;
        item.cell = NO_CELL;
    }

    /// A static item's slots draw nothing from the next frame on.
    pub(super) fn hide(&mut self, item: &Item) {
        let ItemState::Static(slots) = &item.state else { return };
        for &s in slots {
            if s == u32::MAX {
                continue;
            }
            let old = super::raw_sphere(&self.raw[s as usize], self.radii[s as usize]);
            self.caster_dirty.push(old);
            self.raw[s as usize] = HIDDEN;
            self.writes.push(s);
            self.caster_writes = true;
            self.hidden += 1;
            if let Some(cell) = self.cells.list.get_mut(item.cell as usize) {
                cell.hidden += 1;
            }
        }
    }

    /// `old`'s membership passes to `new` (Renderer::rekey_item).
    pub(super) fn rename(&mut self, old: Ref, new: Ref, item: &Item) {
        if let Some(cell) = self.cells.list.get_mut(item.cell as usize) {
            cell.members.remove(&old);
            cell.members.insert(new);
            cell.gen += 1;
        }
    }

    /// Bulk-remaps cell member `Ref`s in place across an Edit ↔ Play document
    /// switch without invalidating already-built GPU static batches or buffers.
    /// Any cell currently being built on the background worker has its `gen`
    /// bumped so the stale in-flight build (which references old `Ref`s) is
    /// discarded and re-dispatched with the new `Ref`s.
    pub(super) fn rekey_members(&mut self, map: &rustc_hash::FxHashMap<Ref, Ref>) {
        for cell in &mut self.cells.list {
            if cell.members.is_empty() {
                continue;
            }
            let old = std::mem::take(&mut cell.members);
            cell.members.reserve(old.len());
            for r in old {
                if let Some(&nr) = map.get(&r) {
                    cell.members.insert(nr);
                }
            }
            if cell.building {
                cell.gen += 1;
                cell.dirty_at.get_or_insert_with(Instant::now);
            }
        }
    }

    /// A free region of at least `n` slots: (start, capacity).
    fn alloc(&mut self, n: u32) -> (u32, u32) {
        let cap = n.max(MIN_REGION).next_power_of_two();
        let class = cap.trailing_zeros() as usize;
        if let Some(start) = self.cells.free.get_mut(class).and_then(Vec::pop) {
            return (start, cap);
        }
        let start = self.raw.len() as u32;
        self.raw.resize(self.raw.len() + cap as usize, HIDDEN);
        self.radii.resize(self.raw.len(), 0.0);
        (start, cap)
    }

    fn free(&mut self, start: u32, cap: u32) {
        if cap == 0 {
            return;
        }
        let class = cap.trailing_zeros() as usize;
        if self.cells.free.len() <= class {
            self.cells.free.resize_with(class + 1, Vec::new);
        }
        self.raw[start as usize..(start + cap) as usize].fill(HIDDEN);
        self.cells.free[class].push(start);
    }
}

impl Renderer {
    /// Applies the cell builds the worker finished and starts the next
    /// ones, nearest the camera first, within `STATIC_CELL_BUDGET_MS` of
    /// this frame. Returns how many cells were rebuilt.
    pub(super) fn update_static(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, cam: Vec3) -> u64 {
        use rustudio_core::mech;
        let started = Instant::now();
        let budget = std::time::Duration::from_secs_f32(mech::STATIC_CELL_BUDGET_MS / 1000.0);
        let mut new_batches: Vec<Batch> = Vec::new();
        let mut rebuilt: Vec<u32> = Vec::new();
        while started.elapsed() < budget {
            let Ok(built) = self.st.cells.results.1.try_recv() else { break };
            self.st.cells.in_flight -= 1;
            let cell = &mut self.st.cells.list[built.cell as usize];
            cell.building = false;
            // (its members changed since: built again from a new snapshot)
            if cell.gen != built.gen {
                continue;
            }
            rebuilt.push(built.cell);
            self.apply_cell(device, queue, built, &mut new_batches);
        }
        if !rebuilt.is_empty() {
            let _s = rustudio_core::bench::scope("rs_cells_merge");
            self.merge_cell_batches(&rebuilt, new_batches);
            self.static_gen += 1;
            // (what changed is in `caster_dirty`, as for in-place writes)
            self.caster_gen += 1;
            self.caster_flushes += 1;
        }
        // Cells to build: new parts settled (or the scene's first), or many
        // of its slots hidden.
        let first = self.st.batches.is_empty();
        let settle = mech::STATIC_SETTLE_S;
        let mut due: Vec<(f32, u32)> = self
            .st
            .cells
            .list
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                !c.building
                    && ((c.pending > 0
                        && (first
                            || c.pending >= mech::PENDING_MAX
                            || c.dirty_at.is_some_and(|t| t.elapsed().as_secs_f32() >= settle)))
                        || (c.hidden as usize >= mech::STATIC_COMPACT_MIN && c.hidden * 4 > c.used))
            })
            .map(|(i, c)| {
                let centre = (Vec3::new(c.coord[0] as f32, c.coord[1] as f32, c.coord[2] as f32) + 0.5) * CELL;
                (if cam.is_finite() { centre.distance_squared(cam) } else { 0.0 }, i as u32)
            })
            .collect();
        due.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        for (_, c) in due {
            if self.st.cells.in_flight >= mech::STATIC_CELL_BUILDS || started.elapsed() >= budget {
                break;
            }
            self.start_cell(c);
        }
        rebuilt.len() as u64
    }

    /// Snapshots cell `c`'s draws and hands them to the worker.
    fn start_cell(&mut self, c: u32) {
        let _s = rustudio_core::bench::scope("rs_cell_snapshot");
        // Members whose draws can't be static (see-through now) are drawn
        // per frame instead.
        let members: Vec<Ref> = self.st.cells.list[c as usize].members.iter().copied().collect();
        for r in &members {
            let Some(item) = self.items.get_mut(r) else { continue };
            if item.draws.iter().all(|d| !shows(d) || pass_of(d).is_some()) {
                continue;
            }
            self.st.hide(item);
            self.st.leave(*r, item);
            item.state = ItemState::Dynamic;
            self.per_frame.insert(*r);
        }
        let cell = &self.st.cells.list[c as usize];
        let owners: Vec<Ref> = cell.members.iter().copied().collect();
        let mut rows = Vec::new();
        for (o, r) in owners.iter().enumerate() {
            let Some(item) = self.items.get(r) else { continue };
            for (i, d) in item.draws.iter().enumerate() {
                let Some(pass) = pass_of(d).filter(|_| shows(d)) else { continue };
                let raw = to_raw(d, item.bias);
                let key = super::draw_key(d);
                let occluder = (pass == Pass::Opaque && raw_is_solid_occluder(&raw))
                    .then(|| self.meshes.get(key.0))
                    .flatten()
                    .filter(|m| !m.storage && m.cull != Some(false))
                    .and_then(|m| m.occluder);
                rows.push(Row { pass, key, radius: radius_of(d), raw, owner: o as u32, draw: i as u32, occluder });
            }
        }
        let gen = cell.gen;
        self.st.cells.list[c as usize].building = true;
        self.st.cells.in_flight += 1;
        let tx = self.st.cells.results.0.clone();
        spawn(move || {
            let _ = tx.send(build(c, gen, owners, rows));
        });
    }

    /// Writes a finished build into its cell's region and uploads it.
    fn apply_cell(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, b: Built, new_batches: &mut Vec<Batch>) {
        let _s = rustudio_core::bench::scope("rs_cell_apply");
        let c = b.cell as usize;
        let n = b.slots.len() as u32;
        let (old_start, old_cap, old_used, old_hidden, old_bounds) = {
            let cell = &self.st.cells.list[c];
            (cell.start, cell.cap, cell.used, cell.hidden, cell.bounds)
        };
        let (start, cap) = if n == 0 {
            self.st.free(old_start, old_cap);
            (0, 0)
        } else if n <= old_cap && (old_cap <= MIN_REGION || n * 4 > old_cap) {
            (old_start, old_cap)
        } else {
            self.st.free(old_start, old_cap);
            self.st.alloc(n)
        };
        self.ensure_static_capacity(device, queue, self.st.raw.len());
        for r in &b.owners {
            let Some(item) = self.items.get_mut(r) else { continue };
            item.state = ItemState::Static(vec![u32::MAX; item.draws.len()]);
            self.per_frame.remove(r);
            self.dyn_occluders.remove(r);
        }
        for (i, &(o, d, radius)) in b.slots.iter().enumerate() {
            let slot = start + i as u32;
            let Some(item) = self.items.get_mut(&b.owners[o as usize]) else { continue };
            let raw = item.draws.get(d as usize).map_or(HIDDEN, |draw| to_raw(draw, item.bias));
            self.st.raw[slot as usize] = raw;
            self.st.radii[slot as usize] = radius;
            if let ItemState::Static(slots) = &mut item.state {
                slots[d as usize] = slot;
            }
        }
        // (the rest of a reused region draws nothing)
        if start == old_start && n < old_used {
            self.st.raw[(start + n) as usize..(start + old_used) as usize].fill(HIDDEN);
        }
        if n > 0 {
            let size = std::mem::size_of::<InstanceRaw>();
            let bytes = bytemuck::cast_slice(&self.st.raw[start as usize..(start + n) as usize]);
            rustudio_core::bench::add("rs_upload_bytes", 0.0, bytes.len() as u64);
            queue.write_buffer(&self.static_buf, start as u64 * size as u64, bytes);
        }
        self.st.used = self.st.used + n as usize - old_used as usize;
        self.st.hidden -= old_hidden as usize;
        // The shadow maps redraw where the cell's casters were and are.
        for (lo, hi) in old_bounds.into_iter().chain(b.bounds) {
            self.st.caster_dirty.push(((lo + hi) * 0.5, (hi - lo).length() * 0.5));
        }
        let cell = &mut self.st.cells.list[c];
        cell.start = start;
        cell.cap = cap;
        cell.used = n;
        cell.hidden = 0;
        cell.pending = 0;
        cell.dirty_at = None;
        cell.bounds = b.bounds;
        cell.occluders = b.occluders;
        for o in &mut cell.occluders {
            o.slot += start;
        }
        cell.occluder_cells = b.occluder_cells;
        new_batches.extend(b.batches.into_iter().map(|mut batch| {
            batch.start += start;
            batch
        }));
    }

    /// Replaces the rebuilt cells' batches with `new` in the drawing order
    /// (pass, mesh/texture, cell), and gathers the occluders again.
    fn merge_cell_batches(&mut self, rebuilt: &[u32], mut new: Vec<Batch>) {
        let cells = &self.st.cells.list;
        let order = |b: &Batch| (b.pass, b.key, cells[b.cell as usize].morton);
        let gone: std::collections::HashSet<u32> = rebuilt.iter().copied().collect();
        let old = std::mem::take(&mut self.st.batches);
        new.sort_unstable_by(|a, b| order(a).cmp(&order(b)));
        let mut merged = Vec::with_capacity(old.len() + new.len());
        let mut new = new.into_iter().peekable();
        for b in old.into_iter().filter(|b| !gone.contains(&b.cell)) {
            while new.peek().is_some_and(|n| order(n) < order(&b)) {
                merged.extend(new.next());
            }
            merged.push(b);
        }
        merged.extend(new);
        self.st.batches = merged;
        let st = &mut self.st;
        st.occluders.clear();
        st.occluder_cells.clear();
        for cell in &st.cells.list {
            let base = st.occluders.len() as u32;
            st.occluders.extend_from_slice(&cell.occluders);
            st.occluder_cells.extend(cell.occluder_cells.iter().map(|oc| OccluderCell { start: oc.start + base, ..*oc }));
        }
    }

    /// Grows the static instance buffer to hold `slots`, copying what it
    /// holds on the GPU.
    fn ensure_static_capacity(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, slots: usize) {
        if slots <= self.static_cap {
            return;
        }
        let size = std::mem::size_of::<InstanceRaw>();
        let cap = slots.next_power_of_two();
        let grown = Self::make_static_buf(device, cap * size);
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("static instances grow") });
        enc.copy_buffer_to_buffer(&self.static_buf, 0, &grown, 0, Some((self.static_cap * size) as u64));
        queue.submit(Some(enc.finish()));
        let old = std::mem::replace(&mut self.static_buf, grown);
        self.static_cap = cap;
        #[cfg(target_arch = "wasm32")]
        old.destroy();
        #[cfg(not(target_arch = "wasm32"))]
        drop(old);
    }
}

#[cfg(test)]
impl Renderer {
    /// Every part waiting for its cell is in its batches (none building).
    pub(super) fn statics_settled(&self) -> bool {
        self.st.cells.in_flight == 0 && self.st.cells.list.iter().all(|c| c.pending == 0 && !c.building)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_at(x: f32, size: f32) -> InstanceRaw {
        InstanceRaw {
            r0: [1.0, 0.0, 0.0, x],
            r1: [0.0, 1.0, 0.0, 0.0],
            r2: [0.0, 0.0, 1.0, 0.0],
            size: [size, size, size, 0.0],
            color: [1.0; 4],
            ..HIDDEN
        }
    }

    fn row(pass: Pass, mesh: usize, x: f32, size: f32, owner: u32) -> Row {
        let raw = raw_at(x, size);
        Row { pass, key: (mesh, 0), radius: size * 0.866, raw, owner, draw: 0, occluder: None }
    }

    #[test]
    fn pending_mesh_arrival_invalidates_invisible_snapshot() {
        let mut layout = StaticLayout::default();
        let mut pending = RefSet::default();
        let r = Ref::new();
        let mut item = Item {
            draws: Vec::new(),
            bias: 0.0,
            state: ItemState::Pending,
            moved: Instant::now(),
            cell: NO_CELL,
        };
        layout.join(r, &mut item);
        pending.insert(r);
        let c = item.cell as usize;
        layout.cells.list[c].building = true;
        let snapshot = build(item.cell, layout.cells.list[c].gen, vec![r], vec![]);
        // Same bounds, different key/visibility while the worker is busy.
        super::super::update_item_slots(r, &mut item, &mut layout, &mut pending, false, true, true);
        assert_ne!(snapshot.gen, layout.cells.list[c].gen);
        assert_eq!(layout.cells.list[c].pending, 1);
        assert!(pending.contains(&r));
    }

    /// A cell's draws come out grouped by (pass, mesh/texture), each group
    /// one batch with its largest parts first and a box around its parts.
    #[test]
    fn a_cell_sorts_into_batches_largest_first() {
        let rows = vec![
            row(Pass::Opaque, 7, 0.0, 1.0, 0),
            row(Pass::Cutout, 7, 4.0, 3.0, 1),
            row(Pass::Opaque, 7, 8.0, 4.0, 2),
            row(Pass::Opaque, 2, 12.0, 2.0, 3),
        ];
        let b = build(5, 9, Vec::new(), rows);
        assert_eq!((b.cell, b.gen), (5, 9));
        let owners: Vec<u32> = b.slots.iter().map(|s| s.0).collect();
        assert_eq!(owners, vec![3, 2, 0, 1]);
        let batches: Vec<(Pass, usize, u32, u32)> = b.batches.iter().map(|b| (b.pass, b.key.0, b.start, b.count)).collect();
        assert_eq!(batches, vec![(Pass::Opaque, 2, 0, 1), (Pass::Opaque, 7, 1, 2), (Pass::Cutout, 7, 3, 1)]);
        assert!(b.batches.iter().all(|b| b.cell == 5));
        let mesh7 = &b.batches[1];
        assert_eq!(mesh7.lo, Vec3::new(-0.5, -2.0, -2.0));
        assert_eq!(mesh7.hi, Vec3::new(10.0, 2.0, 2.0));
        assert_eq!(b.bounds, Some((Vec3::new(-0.5, -2.0, -2.0), Vec3::new(13.0, 2.0, 2.0))));
    }

    /// Equal parts sort by place, not by the order they were snapshotted
    /// (a cell's member set iterates in a different order each run).
    #[test]
    fn equal_parts_sort_the_same_whatever_their_snapshot_order() {
        let a = build(0, 0, Vec::new(), vec![row(Pass::Opaque, 1, 3.0, 1.0, 0), row(Pass::Opaque, 1, -2.0, 1.0, 1)]);
        let b = build(0, 0, Vec::new(), vec![row(Pass::Opaque, 1, -2.0, 1.0, 1), row(Pass::Opaque, 1, 3.0, 1.0, 0)]);
        let xs = |b: &Built, rows_x: [f32; 2]| b.slots.iter().map(|s| rows_x[s.0 as usize]).collect::<Vec<_>>();
        assert_eq!(xs(&a, [3.0, -2.0]), xs(&b, [3.0, -2.0]));
    }

    /// The drawn frame is the same whether the parts are still drawn per
    /// frame (waiting for their cells), in their cells' batches, or in cells
    /// rebuilt after parts left and joined, as a renderer given only the
    /// final parts draws them.
    #[test]
    fn cells_rebuilt_as_parts_come_and_go_draw_the_same_frame() {
        use super::super::{gpu_check, Frame, MeshKind, PartDraw};
        let _guard = gpu_check::LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let instance = wgpu::Instance::default();
        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        let Some(adapter) = crate::gpu_caps::rank_adapters(&adapters, None).into_iter().next() else {
            return;
        };
        let limits = crate::gpu_caps::required_limits(&adapter.limits());
        let desc = wgpu::DeviceDescriptor {
            required_limits: limits,
            required_features: adapter.features() & wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            ..Default::default()
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&desc)).unwrap();
        let caps = crate::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let rs = egui_wgpu::RenderState {
            adapter: adapter.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            available_adapters: vec![adapter.clone()],
            instance: instance.clone(),
            device: device.clone(),
            queue: queue.clone(),
            target_format: wgpu::TextureFormat::Rgba8Unorm,
            renderer: std::sync::Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
                &device,
                wgpu::TextureFormat::Rgba8Unorm,
                Default::default(),
            ))),
            surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        };
        let size = [320u32, 240u32];
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0] as f32, size[1] as f32));
        let doc = rustudio_core::doc::Document::new_place();
        let mut cam = crate::camera::Camera::default();
        cam.fov_deg = 70.0;
        cam.pos = Vec3::new(0.0, 420.0, 1.0);
        cam.pitch = -1.55;
        let sky_irr = [Vec3::splat(0.2); 6];
        let draw = |r: &mut Renderer| -> Vec<u8> {
            let fl = crate::lighting::globals(&doc, &cam, rect, 0, false, &sky_irr, &sky_irr);
            let cascades = crate::sun_shadow::cascades(cam.pos, cam.forward(), [0.5, 0.9], fl.sun, 0.2);
            let frame = Frame {
                globals: fl.globals,
                postfx: fl.postfx,
                quality: None,
                cull_view_proj: cam.view_proj(rect),
                fov_y: cam.fov_deg.to_radians(),
                lights: &[],
                shadows: false,
                immediate_shadows: false,
                sun_cascades: cascades,
                lines: &[],
                sky: true,
                water: Default::default(),
                clouds: None,
                probe: None,
                wireframe: false,
            };
            r.render(&rs, size, &frame);
            r.finish_frame(&rs);
            crate::render_thread::wait();
            r.read_frame(&rs).expect("read_frame").2
        };
        // Draws until every part is in its cell's batches.
        let settle = |r: &mut Renderer| -> Vec<u8> {
            let t0 = std::time::Instant::now();
            loop {
                draw(r);
                let compact = |c: &Cell| c.hidden as usize >= rustudio_core::mech::STATIC_COMPACT_MIN && c.hidden * 4 > c.used;
                let waiting = r.st.cells.in_flight > 0 || r.st.cells.list.iter().any(|c| c.pending > 0 || c.building || compact(c));
                if !waiting {
                    return draw(r);
                }
                assert!(t0.elapsed().as_secs() < 20, "cells never settled");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let mut place = rustudio_core::doc::Document::new_place();
        let mut scene = crate::scene::Scene::default();
        scene.sync(&mut place);
        let base = PartDraw {
            mesh: MeshKind::Block,
            custom_mesh: None,
            texture: None,
            tex_mode: super::super::TexMode::None,
            mat_layer: -1,
            alpha: 1.0,
            ..scene.parts[0].draw
        };
        // A grid of blocks across several cells, coloured by place.
        let part = |i: i32, j: i32| PartDraw {
            xf: rustudio_core::math::Xform { pos: Vec3::new(i as f32 * 24.0, 1.0, j as f32 * 24.0), rot: glam::Mat3::IDENTITY },
            size: Vec3::new(10.0 + (i & 3) as f32 * 2.0, 2.0, 10.0),
            color: [((i + 12) as f32 / 24.0).clamp(0.0, 1.0), 0.5, ((j + 12) as f32 / 24.0).clamp(0.0, 1.0)],
            mesh: if (i + j) % 3 == 0 { MeshKind::Cylinder } else { MeshKind::Block },
            ..base
        };
        let refs: std::collections::HashMap<(i32, i32), Ref> =
            (-10..=10).flat_map(|i| (-8..=8).map(move |j| (i, j))).map(|ij| (ij, Ref::new())).collect();
        let mut a = Renderer::with_caps(&device, &queue, &caps);
        for (&(i, j), &r) in &refs {
            a.set_item(r, vec![part(i, j)]);
        }
        let per_frame = draw(&mut a);
        let batched = settle(&mut a);
        assert!(a.st.used > 300 && a.st.batches.len() > 4, "the grid is batched in several cells");
        assert!(per_frame == batched, "parts drawn per frame and in their cells' batches look the same");
        // Parts leave (whole rows, so cells compact) and others join.
        let gone: Vec<(i32, i32)> = refs.keys().copied().filter(|&(i, j)| i % 2 == 0 || j == 3).collect();
        for ij in &gone {
            a.remove_item(refs[ij]);
        }
        let joined: Vec<((i32, i32), Ref)> = (-10..=10).map(|i| ((i, 9), Ref::new())).collect();
        for &((i, j), r) in &joined {
            a.set_item(r, vec![part(i, j)]);
        }
        let rebuilt = settle(&mut a);
        let mut b = Renderer::with_caps(&device, &queue, &caps);
        for (ij, &r) in &refs {
            if !gone.contains(ij) {
                b.set_item(r, vec![part(ij.0, ij.1)]);
            }
        }
        for &((i, j), r) in &joined {
            b.set_item(r, vec![part(i, j)]);
        }
        let fresh = settle(&mut b);
        assert!(rebuilt != batched, "the parts that left and joined show");
        assert!(rebuilt == fresh, "cells rebuilt in place draw what a fresh build draws");
        assert_eq!(a.st.used - a.st.hidden, b.st.used - b.st.hidden);
        crate::render_thread::wait();
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        drop((a, b));
        let err = crate::gpu_caps::pop_error_scope(scope);
        assert!(err.is_none(), "GPU validation error: {err:?}");
    }
}
