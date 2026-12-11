//! Terrain voxels shared in place of a SmoothGrid blob, for a grid that
//! changes a few chunks at a time while it is large: a networked session's
//! terrain arriving chunk by chunk, or Play's streamed terrain gaining and
//! losing chunks as the character moves. Re-encoding the whole grid for
//! every change, and decoding it again in each reader, cost tens of ms a
//! frame on a big map, as Roblox's terrain is changed and read by chunk, not
//! as a whole.
//!
//! The grid lives in one [`Shared`]; the Terrain's `SmoothGrid` holds a
//! small stand-in naming it and its revision ([`Shared::stand_in`]), which
//! replication and snapshots copy like any value. A reader keeping its own
//! copy (the physics colliders, the drawn meshes) brings it up to date
//! with only the chunks that changed since it last looked
//! ([`Shared::update`]); one that needs the whole grid decodes the
//! stand-in as a blob (`Voxels::decode`, a copy of the grid). Saving writes
//! the real blob ([`materialize`]).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock, Weak};

use rbx_dom_weak::types::Variant;
use rbx_dom_weak::{ustr, WeakDom};

use crate::mech;
use crate::terrain::{ChunkChanges, Voxels};

/// The stand-in's first bytes: no SmoothGrid version is 0xFF.
const MAGIC: [u8; 4] = [0xFF, b'R', b'S', b'V'];
const STAND_IN_LEN: usize = 4 + 8 + 8;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

static REGISTRY: LazyLock<Mutex<rustc_hash::FxHashMap<u64, Weak<Shared>>>> = LazyLock::new(Default::default);

/// The chunks each revision changed, newest last; revisions up to `floor`
/// are no longer listed.
#[derive(Default)]
struct Log {
    rev: u64,
    floor: u64,
    entries: VecDeque<(u64, [i32; 3])>,
}

/// One shared grid. Dropping the last handle forgets it: a stand-in naming
/// it decodes as an error from then on.
pub struct Shared {
    id: u64,
    voxels: RwLock<Voxels>,
    log: Mutex<Log>,
}

/// What [`Shared::update`] did to a reader's copy.
#[derive(Debug, PartialEq)]
pub enum Update {
    /// Nothing changed since the reader last looked.
    Same,
    /// These chunks changed: the copy has them now.
    Chunks(ChunkChanges),
    /// The copy is the whole grid again (it was too far behind to list its
    /// changes): build everything from it.
    Whole,
}

impl Shared {
    pub fn new() -> Arc<Shared> {
        Self::from_voxels(Voxels::empty())
    }

    /// Creates a shared grid initialized with `voxels`.
    pub fn from_voxels(voxels: Voxels) -> Arc<Shared> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(Shared { id, voxels: RwLock::new(voxels), log: Mutex::default() });
        REGISTRY.lock().unwrap().insert(id, Arc::downgrade(&shared));
        shared
    }

    /// Writes raw cells (`Voxels::write_raw_cells`); the chunks that
    /// changed are listed under a new revision. Whether any did.
    pub fn write(&self, cells: impl IntoIterator<Item = ([i32; 3], (u8, u8, u16))>) -> bool {
        let mut voxels = self.voxels.write().unwrap();
        let keys = voxels.write_raw_cells(cells);
        self.log(keys)
    }

    /// Writes filled axis-aligned boxes (`Voxels::write_raw_boxes`); the
    /// chunks that changed are listed under a new revision. Whether any did.
    pub fn write_boxes(
        &self,
        boxes: impl IntoIterator<Item = ([i32; 3], [i32; 3], (u8, u8, u16))>,
    ) -> bool {
        let mut voxels = self.voxels.write().unwrap();
        let keys = voxels.write_raw_boxes(boxes);
        self.log(keys)
    }

    /// Makes chunks `keys` what they are in `src` where `keep` accepts them
    /// and gone where it doesn't (`Voxels::mirror_chunks`): a grid holding
    /// the chunks of another that are streamed in. The chunks that changed
    /// are listed under a new revision. Whether any did.
    pub fn mirror(&self, src: &Voxels, keys: impl IntoIterator<Item = [i32; 3]>, keep: impl Fn([i32; 3]) -> bool) -> bool {
        let mut voxels = self.voxels.write().unwrap();
        let keys = voxels.mirror_chunks(src, keys, keep);
        self.log(keys)
    }

    /// Lists `keys`, the chunks a write changed, under a new revision (the
    /// grid's write lock held, so readers see the chunks and their listing
    /// together).
    fn log(&self, keys: Vec<[i32; 3]>) -> bool {
        if keys.is_empty() {
            return false;
        }
        let mut log = self.log.lock().unwrap();
        log.rev += 1;
        let rev = log.rev;
        log.entries.extend(keys.into_iter().map(|k| (rev, k)));
        while log.entries.len() > mech::TERRAIN_STORE_LOG_MAX {
            let Some((dropped, _)) = log.entries.pop_front() else { break };
            log.floor = log.floor.max(dropped);
        }
        true
    }

    /// The SmoothGrid value that stands for this grid at its revision now.
    pub fn stand_in(&self) -> Vec<u8> {
        let rev = self.log.lock().unwrap().rev;
        let mut out = Vec::with_capacity(STAND_IN_LEN);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&rev.to_le_bytes());
        out
    }

    /// A copy of the grid and the revision it is at.
    pub fn snapshot(&self) -> (Voxels, u64) {
        let voxels = self.voxels.read().unwrap();
        let rev = self.log.lock().unwrap().rev;
        (voxels.clone(), rev)
    }

    /// Reads the grid as it is now.
    pub fn read<R>(&self, f: impl FnOnce(&Voxels) -> R) -> R {
        f(&self.voxels.read().unwrap())
    }

    /// Brings `copy`, a copy of this grid as of revision `synced`, up to
    /// date: copies in the chunks changed since (or the whole grid when they
    /// are no longer listed) and moves `synced` to the revision it is now.
    pub fn update(&self, copy: &mut Voxels, synced: &mut u64) -> Update {
        let voxels = self.voxels.read().unwrap();
        let log = self.log.lock().unwrap();
        if *synced == log.rev {
            return Update::Same;
        }
        if *synced < log.floor || *synced > log.rev {
            *copy = voxels.clone();
            *synced = log.rev;
            return Update::Whole;
        }
        let since = *synced;
        let first = log.entries.partition_point(|(rev, _)| *rev <= since);
        let mut keys: Vec<[i32; 3]> = log.entries.range(first..).map(|(_, k)| *k).collect();
        keys.sort_unstable();
        keys.dedup();
        *synced = log.rev;
        Update::Chunks(copy.copy_chunks(&voxels, &keys))
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Ok(mut r) = REGISTRY.lock() {
            r.remove(&self.id);
        }
    }
}

/// The grid id and revision a SmoothGrid stand-in names, if `bytes` is one.
pub fn stand_in_of(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() != STAND_IN_LEN || bytes[..4] != MAGIC {
        return None;
    }
    let id = u64::from_le_bytes(bytes[4..12].try_into().ok()?);
    let rev = u64::from_le_bytes(bytes[12..20].try_into().ok()?);
    Some((id, rev))
}

/// The grid a SmoothGrid stand-in names: None when `bytes` is no stand-in,
/// an error when its grid is gone.
pub fn resolve(bytes: &[u8]) -> Option<Result<Arc<Shared>, String>> {
    let (id, _) = stand_in_of(bytes)?;
    let found = REGISTRY.lock().unwrap().get(&id).and_then(Weak::upgrade);
    Some(found.ok_or_else(|| "SmoothGrid: the shared terrain it names is gone".to_string()))
}

/// The Terrains in `dom` whose SmoothGrid is a stand-in.
fn stand_ins(dom: &WeakDom) -> Vec<rbx_dom_weak::types::Ref> {
    dom.descendants()
        .filter(|i| i.class == "Terrain")
        .filter(|i| matches!(i.properties.get(&ustr("SmoothGrid")), Some(Variant::BinaryString(b)) if stand_in_of(b.as_ref()).is_some()))
        .map(|i| i.referent())
        .collect()
}

/// Whether Workspace.Terrain holds a stand-in instead of its voxels (the
/// one Terrain a DataModel has).
pub fn has_stand_in(dom: &WeakDom) -> bool {
    crate::terrain::Voxels::smooth_grid_bytes(dom).and_then(Result::ok).is_some_and(|b| stand_in_of(b).is_some())
}

/// Captures point-in-time copies of any live shared-terrain stand-ins reachable
/// from `roots` so terrain encoding can run on a background save worker without
/// blocking the UI thread or racing with subsequent edits / document teardown.
pub fn snapshot_stand_ins(
    dom: &WeakDom,
    roots: &[rbx_dom_weak::types::Ref],
) -> Vec<(rbx_dom_weak::types::Ref, Voxels)> {
    if !has_stand_in(dom) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut stack: Vec<rbx_dom_weak::types::Ref> = roots.to_vec();
    while let Some(r) = stack.pop() {
        let Some(inst) = dom.get_by_ref(r) else { continue };
        if inst.class == "Terrain" {
            if let Some(Variant::BinaryString(b)) = inst.properties.get(&ustr("SmoothGrid")) {
                if stand_in_of(b.as_ref()).is_some() {
                    let voxels = match resolve(b.as_ref()) {
                        Some(Ok(shared)) => shared.snapshot().0,
                        _ => Voxels::empty(),
                    };
                    out.push((r, voxels));
                }
            }
        }
        stack.extend_from_slice(inst.children());
    }
    out
}

/// Encodes captured terrain snapshots and writes their `SmoothGrid` blobs into `dom`.
pub fn materialize_snapshots(
    dom: &mut WeakDom,
    snapshots: Vec<(rbx_dom_weak::types::Ref, Voxels)>,
) {
    for (r, voxels) in snapshots {
        let blob = voxels.encode();
        if let Some(i) = dom.get_by_ref_mut(r) {
            i.properties.insert(ustr("SmoothGrid"), Variant::BinaryString(blob.into()));
        }
    }
}

/// Replaces the stand-ins in `dom`'s Terrains with the blobs of the grids
/// they name (an empty grid where that is gone), for a file.
pub fn materialize(dom: &mut WeakDom) {
    for r in stand_ins(dom) {
        let Some(Variant::BinaryString(b)) = dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr("SmoothGrid"))) else { continue };
        let blob = match resolve(b.as_ref()) {
            Some(Ok(shared)) => shared.read(Voxels::encode),
            _ => Voxels::empty().encode(),
        };
        if let Some(i) = dom.get_by_ref_mut(r) {
            i.properties.insert(ustr("SmoothGrid"), Variant::BinaryString(blob.into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    fn rock() -> u8 {
        crate::terrain::material_index("Rock").unwrap()
    }

    fn water() -> u8 {
        crate::terrain::material_index("Water").unwrap()
    }

    /// Cells of a slab of `mat` (`occ`) over `x` × `z` voxels at height `y`.
    fn slab(x: std::ops::Range<i32>, y: i32, z: std::ops::Range<i32>, mat: u8, occ: u8) -> Vec<([i32; 3], (u8, u8, u16))> {
        let mut cells = Vec::new();
        for xi in x {
            for zi in z.clone() {
                cells.push(([xi, y, zi], (mat, occ, 0)));
            }
        }
        cells
    }

    #[test]
    fn writing_by_chunk_ends_as_a_full_recount_does() {
        let mut whole = Voxels::empty();
        let mut by_chunk = Voxels::empty();
        for cells in [slab(-40..40, 0, -40..40, rock(), 255), slab(-8..8, 0, -8..8, 0, 0), slab(0..4, 3, 0..4, water(), 128)] {
            whole.set_raw_many(cells.clone());
            let changed = by_chunk.write_raw_cells(cells);
            assert!(!changed.is_empty());
            assert_eq!(by_chunk.encode(), whole.encode());
            assert_eq!(by_chunk.count(), whole.count());
            assert_eq!(by_chunk.chunk_count(), whole.chunk_count());
        }
        // the dug-out area spans the four chunks around the origin
        assert_eq!(by_chunk.write_raw_cells(slab(-8..8, 1, -8..8, rock(), 255)), vec![[-1, 0, -1], [-1, 0, 0], [0, 0, -1], [0, 0, 0]]);
    }

    #[test]
    fn a_readers_copy_follows_by_chunk_as_a_full_rebuild_would() {
        let shared = Shared::new();
        shared.write(slab(-40..40, 0, -40..40, rock(), 255));
        let (mut copy, mut synced) = shared.snapshot();
        let before = copy.clone();
        // a few changes: rock dug out, water poured, a new chunk far off
        shared.write(slab(0..10, 0, 0..10, 0, 0));
        shared.write(slab(-20..-5, 1, -20..-5, water(), 255));
        shared.write(slab(200..204, 64, 200..204, rock(), 128));
        let Update::Chunks(changes) = shared.update(&mut copy, &mut synced) else { panic!("expected chunk changes") };
        let (now, rev) = shared.snapshot();
        assert_eq!(synced, rev);
        assert_eq!(copy.encode(), now.encode(), "the copy is the grid");
        assert_eq!(copy.count(), now.count());
        assert_eq!(changes.solid, crate::terrain::dirty_solid_chunks(&before, &now));
        assert_eq!(changes.water, crate::terrain::dirty_water_chunks(&before, &now));
        assert!(!changes.solid.is_empty() && !changes.water.is_empty());
        assert_eq!(shared.update(&mut copy, &mut synced), Update::Same);
        // writing what is there already changes nothing
        assert!(!shared.write(slab(200..204, 64, 200..204, rock(), 128)));
        assert_eq!(shared.update(&mut copy, &mut synced), Update::Same);
    }

    #[test]
    fn a_reader_too_far_behind_gets_the_whole_grid() {
        let shared = Shared::new();
        let (mut copy, mut synced) = shared.snapshot();
        // more changes than the log keeps (one voxel of one chunk each)
        let writes = mech::TERRAIN_STORE_LOG_MAX as i32 + 8;
        for i in 0..writes {
            shared.write([([i % 32, i / 1024, i / 32 % 32], (rock(), 255, 0))]);
        }
        assert_eq!(shared.update(&mut copy, &mut synced), Update::Whole);
        assert_eq!(copy.count(), writes as usize);
        assert_eq!(synced, shared.snapshot().1);
    }

    #[test]
    fn a_stand_in_decodes_and_saves_as_its_grid() {
        let shared = Shared::new();
        shared.write(slab(0..8, 0, 0..8, rock(), 255));
        let stand_in = shared.stand_in();
        assert_eq!(stand_in_of(&stand_in), Some((shared.id(), 1)));
        assert_eq!(Voxels::decode(&stand_in).unwrap().count(), 64);
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let t = dom.insert(ws, InstanceBuilder::new("Terrain").with_property("SmoothGrid", rbx_dom_weak::types::BinaryString::from(stand_in.clone())));
        assert!(has_stand_in(&dom));
        materialize(&mut dom);
        assert!(!has_stand_in(&dom));
        let Some(Variant::BinaryString(b)) = dom.get_by_ref(t).unwrap().properties.get(&ustr("SmoothGrid")) else { panic!() };
        assert_eq!(Voxels::decode(b.as_ref()).unwrap().encode(), shared.read(Voxels::encode));
        drop(shared);
        assert!(Voxels::decode(&stand_in).is_err(), "a stand-in for a dropped grid");
    }

    #[test]
    fn write_boxes_logs_changed_chunks() {
        let shared = Shared::new();
        assert!(shared.write_boxes([([0, 0, 0], [8, 2, 8], (rock(), 255, 0))]));
        assert!(!shared.write_boxes([([0, 0, 0], [8, 2, 8], (rock(), 255, 0))]));
        assert_eq!(shared.read(|v| v.count()), 128);
    }
}
