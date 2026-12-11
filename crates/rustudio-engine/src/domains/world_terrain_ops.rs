//! Terrain's async voxel operations (Read / Write / Modify / Iterate /
//! ClearVoxelsAsync_beta and the TerrainRead / Write / Modify /
//! IterateOperation objects they return), over the same voxel grid as
//! FillBlock / ReadVoxels (`super::voxels`, flushed to SmoothGrid).
//!
//! Behavior summary:
//! - Creators: `Terrain:{Read,Write,Modify,Iterate}VoxelsAsync_beta(
//!   region: Region3, resolution: int, channelIds: Array)` return the
//!   operation; `ClearVoxelsAsync_beta(region, channelIds)` returns nil.
//! - Studio gates them all on FFlagMegaClusterDisableAsyncAPIs being false
//!   (and a terrain-config byte); Studio's StudioAppSettings.json serves it
//!   True, so Studio says "Beta is not enabled" before any argument check.
//!   rustudio does the same unless the beta is switched on
//!   (`RUSTUDIO_TERRAIN_ASYNC_BETA=1`; tests use `set_async_beta`).
//! - Argument checks and their messages, in Studio's order (its argument
//!   parser): Region3, resolution (a power of 2 in 4…8388608), region size
//!   (non-empty, at most TerrainMaxBufferSizeBytes voxels), 1…4 channel ids,
//!   each a known name; SolidSdf / LiquidSdf are refused on a grid without
//!   smooth voxels (rustudio's grid is the occupancy one); SolidMaterial and
//!   SolidMaterialIndex can't be asked for together.
//! - A block is `{Size = Vector3 (voxels), Channels = {[id] = buffer}}`, one
//!   byte per voxel per channel, x fastest then y then z (GetBlock: a
//!   zeroed buffer of Size.X·Size.Y·Size.Z bytes per channel; the copy's
//!   strides are 1, X, X·Y).
//! - The byte meanings are inferred, not read: SolidMaterial is the grid's
//!   material index (the SmoothGrid / materials.json slot order), the
//!   occupancies are the stored occupancy bytes (255 full), and
//!   SolidMaterialIndex is the material slot (Studio checks the slot is in
//!   range and set: "Out-of-bounds slot index can not be written" / "Empty
//!   slot can not be written").
//! - Write: GetBlock, then CommitBlock(block) writes it and returns the
//!   operation's completion signal; a second commit gives "Operation already
//!   committed". Read / Modify / Iterate fire Ready(block) when the voxels
//!   are read; Modify's CommitBlock before that is "Operation not ready", and
//!   once its job is done "Operation is no longer valid".
//!
//! Not modelled (no meaning here, or not readable statically):
//! - Studio runs the operations on its voxel job threads; here a block is
//!   read or written on the next frame (Ready, and the commit's completion
//!   signal, fire then) and a commit is applied at once.
//! - IterateVoxelsAsync_beta presumably walks the region in pieces, a Ready
//!   per piece; the piece size isn't known, so the whole region is one
//!   block and Ready fires once.
//! - TerrainReadOperation.Ready is a latched signal in Studio (a late
//!   Connect still gets the block); here it is a plain signal.
//! - Resolutions above 4: Studio reads its coarser grid levels; rustudio has
//!   only the 4-stud grid, so a coarse cell reads its lowest-corner voxel
//!   and a write fills every voxel of the cell (estimate).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::Ref;

use super::super::util::*;
use super::{put_back, voxels, SLOTS};
use crate::ltypes::*;
use crate::runtime::*;
use rustudio_core::terrain;

/// Studio's channel ids (its channel-name switch), the ones a grid without
/// smooth voxels takes.
const SOLID_MATERIAL: u8 = 0;
const SOLID_OCCUPANCY: u8 = 1;
const LIQUID_OCCUPANCY: u8 = 2;
const SOLID_MATERIAL_INDEX: u8 = 6;

/// `DFIntTerrainMaxBufferSizeBytes` default value (4 MiB) split over the
/// most channels one operation may ask for (4): the most voxels one
/// operation may cover, so its block stays within 4 MiB of buffers.
const MAX_VOXELS: u64 = 1 << 20;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Read,
    Write,
    Modify,
    Iterate,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    /// Ready not fired yet (Read / Modify / Iterate).
    Pending,
    Ready,
    Committed,
    /// Its job has finished: a Modify can't be committed any more.
    Done,
}

struct Op {
    kind: Kind,
    terrain: Ref,
    lo: [i32; 3],
    size: [i32; 3],
    /// Voxels per block cell on each axis (resolution / 4).
    scale: i32,
    channels: Vec<u8>,
    stage: Stage,
    /// The commit's completion signal fires on the next frame.
    completing: bool,
}

thread_local! {
    static OPS: RefCell<HashMap<(u64, Ref), Op>> = RefCell::new(HashMap::new());
    static BETA: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether the async voxel API is on (Studio: off, FFlagMegaClusterDisableAsyncAPIs).
fn beta_on() -> bool {
    BETA.with(|b| {
        *b.get().get_or_insert_with(|| {
            std::env::var_os("RUSTUDIO_TERRAIN_ASYNC_BETA").is_some_and(|v| !v.is_empty() && v != "0")
        })
    })
}

/// Switches the async voxel API on or off for this thread's runtimes.
#[cfg(test)]
fn set_async_beta(on: bool) {
    BETA.with(|b| b.set(Some(on)));
}

fn channel_name(id: u8) -> &'static str {
    match id {
        SOLID_MATERIAL => "SolidMaterial",
        SOLID_OCCUPANCY => "SolidOccupancy",
        LIQUID_OCCUPANCY => "LiquidOccupancy",
        _ => "SolidMaterialIndex",
    }
}

fn arg(args: &MultiValue, i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

/// Studio's argument parser for the creators: (voxel min, size, scale, channels).
fn parse(args: &MultiValue, with_resolution: bool) -> mlua::Result<([i32; 3], [i32; 3], i32, Vec<u8>)> {
    let rg = ud::<LRegion3>(&arg(args, 1)).ok_or_else(|| rt_err("Argument 1 must be a Region3"))?;
    let (res, ids_at) = if with_resolution {
        let r = num_arg(args, 2).ok_or_else(|| rt_err("Argument 2 must be resolution"))? as i32;
        if r < 1 || r & (r - 1) != 0 {
            return Err(rt_err("Resolution must be a power of 2"));
        }
        if !(4..=0x80_0000).contains(&r) {
            return Err(rt_err(format!("Resolution must be >= 4 and <= {}", 0x80_0000)));
        }
        (r, 3)
    } else {
        (4, 2)
    };
    let scale = res / 4;
    let lo = (rg.min / terrain::VOXEL).round().as_ivec3().to_array();
    let hi = (rg.max / terrain::VOXEL).round().as_ivec3().to_array();
    let size = [0, 1, 2].map(|k| (hi[k] - lo[k]).max(0) / scale);
    let volume = size.iter().map(|&n| n as u64).product::<u64>();
    if volume > MAX_VOXELS {
        return Err(rt_err("Region is too large"));
    }
    if volume == 0 {
        return Err(rt_err("Region's size must be as large as the resolution on all sides"));
    }
    let names: Vec<Value> = match arg(args, ids_at) {
        Value::Table(t) => t.sequence_values::<Value>().collect::<mlua::Result<_>>()?,
        _ => Vec::new(),
    };
    if names.is_empty() {
        return Err(rt_err(format!("Argument {ids_at} must be array of channel ids")));
    }
    if names.len() > 4 {
        return Err(rt_err("Maximum of 4 channel ids supported"));
    }
    let mut ids = Vec::new();
    for (i, v) in names.iter().enumerate() {
        let Value::String(s) = v else {
            return Err(rt_err(format!("Invalid channel id at index {}", i + 1)));
        };
        let s = s.to_str()?.to_string();
        let id = match s.as_str() {
            "SolidMaterial" => SOLID_MATERIAL,
            "SolidOccupancy" => SOLID_OCCUPANCY,
            "LiquidOccupancy" => LIQUID_OCCUPANCY,
            "SolidMaterialIndex" => SOLID_MATERIAL_INDEX,
            "SolidSdf" | "LiquidSdf" => {
                return Err(rt_err(
                    "Unsupported channel: smooth voxel is not enabled, use occupancy channels instead of sdf",
                ))
            }
            _ => return Err(rt_err(format!("Unknown channel id '{s}'"))),
        };
        ids.push(id);
    }
    if ids.contains(&SOLID_MATERIAL) && ids.contains(&SOLID_MATERIAL_INDEX) {
        return Err(rt_err("Cannot request both SolidMaterial and SolidMaterialIndex in the same operation"));
    }
    Ok((lo, size, scale, ids))
}

/// The creators on Terrain; None for any other member.
pub fn terrain_call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let kind = match name {
        "ReadVoxelsAsync_beta" => Kind::Read,
        "WriteVoxelsAsync_beta" => Kind::Write,
        "ModifyVoxelsAsync_beta" => Kind::Modify,
        "IterateVoxelsAsync_beta" => Kind::Iterate,
        "ClearVoxelsAsync_beta" => return Some(clear(lua, this, args)),
        _ => return None,
    };
    Some((|| {
        if !beta_on() {
            return Err(rt_err("Beta is not enabled"));
        }
        let (lo, size, scale, channels) = parse(args, true)?;
        let class = match kind {
            Kind::Read => "TerrainReadOperation",
            Kind::Write => "TerrainWriteOperation",
            Kind::Modify => "TerrainModifyOperation",
            Kind::Iterate => "TerrainIterateOperation",
        };
        let (doc, r) = {
            let mut w = world(lua)?;
            let r = w.dm().dom.insert(Ref::none(), rbx_dom_weak::InstanceBuilder::new(class).with_name(class));
            w.orphans.insert(r);
            (w.d().id, r)
        };
        let stage = if kind == Kind::Write { Stage::Ready } else { Stage::Pending };
        let op = Op { kind, terrain: this, lo, size, scale, channels, stage, completing: false };
        OPS.with(|o| o.borrow_mut().insert((doc, r), op));
        one(inst_value(lua, r)?)
    })())
}

fn clear(lua: &Lua, this: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    if !beta_on() {
        return Err(rt_err("Beta is not enabled"));
    }
    let (lo, size, _, channels) = parse(args, false)?;
    let mut v = voxels(lua, this)?;
    let mut cells = Vec::new();
    for_each(size, |c, _| {
        let p = [0, 1, 2].map(|k| lo[k] + c[k]);
        let (m, so, lq) = read_cell(&v, p);
        let so = if channels.contains(&SOLID_OCCUPANCY) || channels.contains(&SOLID_MATERIAL) { 0 } else { so };
        let lq = if channels.contains(&LIQUID_OCCUPANCY) { 0 } else { lq };
        cells.push((p, compose(m, so, lq)));
    });
    v.set_raw_many(cells);
    put_back(lua, this, v)?;
    none()
}

/// Calls `f(block cell, flat index)` for every cell, x fastest.
fn for_each(size: [i32; 3], mut f: impl FnMut([i32; 3], usize)) {
    let mut i = 0;
    for z in 0..size[2] {
        for y in 0..size[1] {
            for x in 0..size[0] {
                f([x, y, z], i);
                i += 1;
            }
        }
    }
}

/// A voxel as the three channel bytes: (solid material, solid occupancy,
/// liquid occupancy).
fn read_cell(v: &terrain::Voxels, p: [i32; 3]) -> (u8, u8, u8) {
    let (m, occ, water) = v.get_raw(p);
    match m {
        0 => (0, 0, 0),
        terrain::WATER => (0, 0, occ),
        m => (m, occ, water.saturating_sub(1).min(255) as u8),
    }
}

/// The stored cell for channel bytes, as WriteVoxelChannels stores them: a
/// full solid holds no water, water alone is a Water voxel.
fn compose(m: u8, so: u8, lq: u8) -> (u8, u8, u16) {
    if m != 0 && so > 0 {
        (m, so, if so == 255 || lq == 0 { 0 } else { lq as u16 + 1 })
    } else if lq > 0 {
        (terrain::WATER, lq, 0)
    } else {
        (0, 0, 0)
    }
}

/// A block of the op's channels: zeroed (Write's GetBlock) or read from
/// the terrain.
fn make_block(lua: &Lua, op: &Op, filled: bool) -> mlua::Result<Value> {
    let n = op.size.iter().map(|&k| k as usize).product::<usize>();
    let mut bufs: Vec<Vec<u8>> = vec![vec![0; n]; op.channels.len()];
    if filled {
        let v = voxels(lua, op.terrain)?;
        for_each(op.size, |c, i| {
            let p = [0, 1, 2].map(|k| op.lo[k] + c[k] * op.scale);
            let (m, so, lq) = read_cell(&v, p);
            for (b, ch) in bufs.iter_mut().zip(&op.channels) {
                b[i] = match *ch {
                    SOLID_OCCUPANCY => so,
                    LIQUID_OCCUPANCY => lq,
                    _ => m,
                };
            }
        });
        put_back(lua, op.terrain, v)?;
    }
    let chans = lua.create_table()?;
    for (b, ch) in bufs.into_iter().zip(&op.channels) {
        chans.raw_set(channel_name(*ch), Value::Buffer(lua.create_buffer(b)?))?;
    }
    let block = lua.create_table()?;
    let s = op.size.map(|k| k as f32);
    block.raw_set("Size", LVector3(glam::Vec3::from(s)).into_value())?;
    block.raw_set("Channels", chans)?;
    Ok(Value::Table(block))
}

/// Writes a block into the terrain.
fn commit(lua: &Lua, op: &Op, block: &Value) -> mlua::Result<()> {
    let block = match block {
        Value::Table(t) => t.clone(),
        Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
        v => return Err(rt_err(format!("Unable to cast {} to Dictionary", cast_name(v)))),
    };
    // Studio looks each channel up in the block's map; a missing key is the
    // C++ map's own error.
    let chans: Table = match block.raw_get::<Value>("Channels")? {
        Value::Table(t) => t,
        _ => return Err(rt_err("invalid unordered_map<K, T> key")),
    };
    let n = op.size.iter().map(|&k| k as usize).product::<usize>();
    let mut data = Vec::new();
    for ch in &op.channels {
        let bytes = match chans.raw_get::<Value>(channel_name(*ch))? {
            Value::Buffer(b) => b.to_vec(),
            Value::Nil => return Err(rt_err("invalid unordered_map<K, T> key")),
            // (rustudio's message: Studio's for a non-buffer wasn't read.)
            v => return Err(rt_err(format!("Channels.{} must be a buffer, got {}", channel_name(*ch), cast_name(&v)))),
        };
        if bytes.len() < n {
            return Err(rt_err(format!("Channels.{} must hold {n} bytes, got {}", channel_name(*ch), bytes.len())));
        }
        data.push((*ch, bytes));
    }
    // SolidMaterialIndex: a slot in range and set (Studio's checks).
    let slots = if op.channels.contains(&SOLID_MATERIAL_INDEX) {
        let doc = world(lua)?.d().id;
        SLOTS.with(|s| s.borrow().get(&(doc, op.terrain)).map(|m| m.iter().map(|(k, v)| (*k, v.0)).collect::<HashMap<_, _>>()))
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    let mut v = voxels(lua, op.terrain)?;
    let mut cells = Vec::new();
    let mut bad = None;
    for_each(op.size, |c, i| {
        let base = [0, 1, 2].map(|k| op.lo[k] + c[k] * op.scale);
        let (mut m, mut so, mut lq) = read_cell(&v, base);
        for (ch, b) in &data {
            let x = b[i];
            match *ch {
                SOLID_OCCUPANCY => so = x,
                LIQUID_OCCUPANCY => lq = x,
                SOLID_MATERIAL_INDEX => {
                    let slot = x as i64;
                    m = match slots.get(&slot) {
                        Some(mat) => *mat,
                        None if slot < 23 => slot as u8,
                        None if slot < 64 => {
                            bad.get_or_insert("Empty slot can not be written".to_string());
                            0
                        }
                        None => {
                            bad.get_or_insert("Out-of-bounds slot index can not be written".to_string());
                            0
                        }
                    };
                }
                _ => {
                    if terrain::material_name(x) == "Unknown" {
                        bad.get_or_insert(format!("SolidMaterial value {x} is not a terrain material"));
                    }
                    m = x;
                }
            }
        }
        // Water is the liquid channel, never a solid material.
        if m == terrain::WATER {
            m = 0;
        }
        let cell = compose(m, so, lq);
        for dz in 0..op.scale {
            for dy in 0..op.scale {
                for dx in 0..op.scale {
                    cells.push(([base[0] + dx, base[1] + dy, base[2] + dz], cell));
                }
            }
        }
    });
    if let Some(e) = bad {
        put_back(lua, op.terrain, v)?;
        return Err(rt_err(e));
    }
    v.set_raw_many(cells);
    put_back(lua, op.terrain, v)
}

fn cast_name(v: &Value) -> &'static str {
    match v {
        Value::Boolean(_) => "bool",
        Value::Integer(_) | Value::Number(_) => "double",
        Value::String(_) => "string",
        Value::Function(_) => "Function",
        Value::Buffer(_) => "buffer",
        _ => "value",
    }
}

/// The operation objects' members.
pub fn op_call(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    match (class, name) {
        ("TerrainWriteOperation", "CommitBlock" | "GetBlock")
        | ("TerrainModifyOperation", "CommitBlock")
        | ("TerrainIterateOperation", "CommitBlock") => {}
        _ => return None,
    }
    Some((|| {
        let doc = world(lua)?.d().id;
        let key = (doc, this);
        // Read the state out: the commit reaches the runtime again.
        let state = OPS.with(|o| {
            o.borrow().get(&key).map(|op| Op {
                kind: op.kind,
                terrain: op.terrain,
                lo: op.lo,
                size: op.size,
                scale: op.scale,
                channels: op.channels.clone(),
                stage: op.stage,
                completing: op.completing,
            })
        });
        // An operation object no creator made (rustudio's coverage probe
        // builds one of every class): no terrain behind it.
        let Some(op) = state else {
            return Err(rt_err("Terrain missing"));
        };
        if name == "GetBlock" {
            return one(make_block(lua, &op, false)?);
        }
        match (op.kind, op.stage) {
            (Kind::Write, Stage::Committed | Stage::Done) => return Err(rt_err("Operation already committed")),
            (Kind::Modify | Kind::Iterate, Stage::Pending) => return Err(rt_err("Operation not ready")),
            (Kind::Modify, Stage::Committed | Stage::Done) => return Err(rt_err("Operation is no longer valid")),
            _ => {}
        }
        let exists = world(lua)?.d().exists(op.terrain);
        if !exists {
            return Err(rt_err("Terrain missing"));
        }
        commit(lua, &op, &arg(args, 1))?;
        OPS.with(|o| {
            if let Some(op) = o.borrow_mut().get_mut(&key) {
                if op.kind != Kind::Iterate {
                    op.stage = Stage::Committed;
                }
                op.completing = true;
            }
        });
        let sig: mlua::Function = lua.globals().get("__rs_new_signal")?;
        one(sig.call::<Value>((inst_value(lua, this)?, "Completed"))?)
    })())
}

/// Once a frame: reads the blocks of new operations (Ready) and finishes
/// last frame's commits (their completion signal).
pub fn step(lua: &Lua) -> mlua::Result<()> {
    let Ok(doc) = world(lua).map(|w| w.d().id) else {
        return Ok(());
    };
    let live = |r: Ref| world(lua).is_ok_and(|w| w.d().exists(r));
    let gone: Vec<(u64, Ref)> =
        OPS.with(|o| o.borrow().keys().filter(|(d, _)| *d == doc).copied().collect::<Vec<_>>())
            .into_iter()
            .filter(|(_, r)| !live(*r))
            .collect();
    OPS.with(|o| {
        let mut o = o.borrow_mut();
        for k in &gone {
            o.remove(k);
        }
    });
    let due: Vec<(Ref, Option<Op>, bool)> = OPS.with(|o| {
        let mut o = o.borrow_mut();
        let mut out = Vec::new();
        for ((d, r), op) in o.iter_mut() {
            if *d != doc {
                continue;
            }
            let ready = (op.stage == Stage::Pending).then(|| {
                op.stage = Stage::Ready;
                Op {
                    kind: op.kind,
                    terrain: op.terrain,
                    lo: op.lo,
                    size: op.size,
                    scale: op.scale,
                    channels: op.channels.clone(),
                    stage: Stage::Ready,
                    completing: false,
                }
            });
            let completed = std::mem::take(&mut op.completing);
            if completed && op.stage == Stage::Committed {
                op.stage = Stage::Done;
            }
            if ready.is_some() || completed {
                out.push((*r, ready, completed));
            }
        }
        out
    });
    for (r, ready, completed) in due {
        if completed {
            world(lua)?.fire(r, "Completed", vec![]);
        }
        if let Some(op) = ready {
            let exists = world(lua)?.d().exists(op.terrain);
            if exists {
                let block = make_block(lua, &op, true)?;
                world(lua)?.fire(r, "Ready", vec![block]);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "world_terrain_ops_tests.rs"]
mod tests;
