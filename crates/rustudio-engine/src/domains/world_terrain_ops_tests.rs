//! The async voxel operations, run as a script in the real runtime.

use rbx_dom_weak::InstanceBuilder;

use super::set_async_beta;
use crate::runtime::{RunMode, Runtime, World};
use rustudio_core::doc::Document;

/// Runs `src` as a server Script in a new place for a few frames; the output.
fn run(src: &str) -> String {
    let mut d = Document::new_place();
    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(s);
    for _ in 0..12 {
        rt.step(1.0 / 60.0);
    }
    let w = rt.leave();
    w.output.into_iter().map(|(_, t)| t).collect::<Vec<_>>().join("\n")
}

fn beta(src: &str) -> String {
    set_async_beta(true);
    let out = run(src);
    set_async_beta(false);
    out
}

/// GetBlock → change → CommitBlock lands in the grid ReadVoxels, GetCell and
/// the mesh read, as a FillBlock does.
#[test]
fn write_operation_commit_shows_in_read_voxels() {
    let out = beta(r#"
local T = workspace.Terrain
local op = T:WriteVoxelsAsync_beta(Region3.new(Vector3.new(0,0,0), Vector3.new(8,4,4)), 4, {"SolidMaterial", "SolidOccupancy"})
print("class", typeof(op), op.ClassName)
local b = op:GetBlock()
print("size", b.Size, buffer.len(b.Channels.SolidMaterial), buffer.len(b.Channels.SolidOccupancy))
-- voxel (1,0,0): x is the fastest axis
buffer.writeu8(b.Channels.SolidMaterial, 1, 2) -- Grass
buffer.writeu8(b.Channels.SolidOccupancy, 1, 255)
local done = op:CommitBlock(b)
print("done", typeof(done))
local m, o = T:ReadVoxels(Region3.new(Vector3.new(0,0,0), Vector3.new(8,4,4)), 4)
print("read", m[1][1][1].Name, o[1][1][1], m[2][1][1].Name, o[2][1][1])
print("cell", T:GetCell(1,0,0))
print("count", T:CountCells())
print(pcall(function() op:CommitBlock(b) end))
"#);
    for want in [
        // (Superclass Object in the dump: typeof says Object.)
        "class Object TerrainWriteOperation",
        "size 2, 1, 1 2 2",
        "done RBXScriptSignal",
        "read Air 0 Grass 1",
        "cell Enum.CellMaterial.Grass Enum.CellBlock.Solid Enum.CellOrientation.NegZ",
        "count 1",
        "false Operation already committed",
    ] {
        assert!(out.contains(want), "missing {want:?} in:\n{out}");
    }
}

/// Ready fires once, a frame later, with the block read from the grid; a
/// Modify commit before then is refused, after it writes, and after the
/// job is done it is no longer valid.
#[test]
fn modify_operation_ready_fires_once_with_the_block() {
    let out = beta(r#"
local T = workspace.Terrain
T:FillBlock(CFrame.new(6,2,2), Vector3.new(4,4,4), Enum.Material.Sand)
local op = T:ModifyVoxelsAsync_beta(Region3.new(Vector3.new(0,0,0), Vector3.new(8,4,4)), 4, {"SolidMaterial", "SolidOccupancy"})
print(pcall(function() op:CommitBlock({}) end))
local n = 0
op.Ready:Connect(function(block)
    n += 1
    local mat = block.Channels.SolidMaterial
    print("ready", n, block.Size, buffer.readu8(mat, 0), buffer.readu8(mat, 1), buffer.readu8(block.Channels.SolidOccupancy, 1))
    buffer.writeu8(mat, 0, 18) -- Ice
    buffer.writeu8(block.Channels.SolidOccupancy, 0, 255)
    op:CommitBlock(block)
    local m = T:ReadVoxels(Region3.new(Vector3.new(0,0,0), Vector3.new(8,4,4)), 4)
    print("after", m[1][1][1].Name, m[2][1][1].Name)
end)
task.wait(0.1)
print("fired", n)
print(pcall(function() op:CommitBlock({}) end))
"#);
    for want in [
        "false Operation not ready",
        "ready 1 2, 1, 1 0 6 255",
        "after Ice Sand",
        "fired 1",
        "false Operation is no longer valid",
    ] {
        assert!(out.contains(want), "missing {want:?} in:\n{out}");
    }
    assert_eq!(out.lines().filter(|l| l.starts_with("ready ")).count(), 1, "Ready fired more than once:\n{out}");
}

/// Read and Iterate operations fire Ready(block) the same way.
#[test]
fn read_and_iterate_operations_fire_ready() {
    let out = beta(r#"
local T = workspace.Terrain
T:FillBlock(CFrame.new(2,2,2), Vector3.new(4,4,4), Enum.Material.Water)
local r = Region3.new(Vector3.new(0,0,0), Vector3.new(4,4,4))
local rop = T:ReadVoxelsAsync_beta(r, 4, {"LiquidOccupancy", "SolidMaterial"})
rop.Ready:Connect(function(b) print("read", buffer.readu8(b.Channels.LiquidOccupancy, 0), buffer.readu8(b.Channels.SolidMaterial, 0)) end)
local iop = T:IterateVoxelsAsync_beta(r, 4, {"SolidOccupancy"})
iop.Ready:Connect(function(b) print("iter", b.Size) end)
task.wait(0.1)
"#);
    for want in ["read 255 0", "iter 1, 1, 1"] {
        assert!(out.contains(want), "missing {want:?} in:\n{out}");
    }
}

/// The creators' argument errors (Studio's messages, in its order), and
/// the commit's block checks.
#[test]
fn invalid_arguments_and_blocks_error() {
    let out = beta(r#"
local T = workspace.Terrain
local R = Region3.new(Vector3.new(0,0,0), Vector3.new(4,4,4))
local function e(f) local ok, m = pcall(f) print("E", ok, m) end
e(function() T:WriteVoxelsAsync_beta(5, 4, {"SolidMaterial"}) end)
e(function() T:WriteVoxelsAsync_beta(R, nil, {"SolidMaterial"}) end)
e(function() T:WriteVoxelsAsync_beta(R, 6, {"SolidMaterial"}) end)
e(function() T:WriteVoxelsAsync_beta(R, 2, {"SolidMaterial"}) end)
e(function() T:WriteVoxelsAsync_beta(R, 8, {"SolidMaterial"}) end)
e(function() T:WriteVoxelsAsync_beta(R, 4, {}) end)
e(function() T:WriteVoxelsAsync_beta(R, 4, {"Bogus"}) end)
e(function() T:WriteVoxelsAsync_beta(R, 4, {"SolidSdf"}) end)
e(function() T:WriteVoxelsAsync_beta(R, 4, {"SolidMaterial", "SolidMaterialIndex"}) end)
e(function() T:WriteVoxelsAsync_beta(R, 4, {1, 2, 3, 4, 5}) end)
local op = T:WriteVoxelsAsync_beta(R, 4, {"SolidMaterialIndex"})
e(function() op:CommitBlock(5) end)
e(function() op:CommitBlock({Size = Vector3.one}) end)
local b = op:GetBlock()
buffer.writeu8(b.Channels.SolidMaterialIndex, 0, 40)
e(function() op:CommitBlock(b) end)
buffer.writeu8(b.Channels.SolidMaterialIndex, 0, 70)
e(function() op:CommitBlock(b) end)
"#);
    for want in [
        "E false Argument 1 must be a Region3",
        "E false Argument 2 must be resolution",
        "E false Resolution must be a power of 2",
        "E false Resolution must be >= 4 and <= 8388608",
        "E false Region's size must be as large as the resolution on all sides",
        "E false Argument 3 must be array of channel ids",
        "E false Unknown channel id 'Bogus'",
        "E false Unsupported channel: smooth voxel is not enabled, use occupancy channels instead of sdf",
        "E false Cannot request both SolidMaterial and SolidMaterialIndex in the same operation",
        "E false Maximum of 4 channel ids supported",
        "E false Unable to cast double to Dictionary",
        "E false invalid unordered_map<K, T> key",
        "E false Empty slot can not be written",
        "E false Out-of-bounds slot index can not be written",
    ] {
        assert!(out.contains(want), "missing {want:?} in:\n{out}");
    }
}

/// A commit is flushed to Terrain.SmoothGrid like a FillBlock, so the saved
/// grid (what the mesh is built from) has the voxel.
#[test]
fn write_commit_reaches_smooth_grid_and_mesh() {
    set_async_beta(true);
    let mut d = Document::new_place();
    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    let src = r#"
local op = workspace.Terrain:WriteVoxelsAsync_beta(Region3.new(Vector3.new(0,0,0), Vector3.new(4,4,4)), 4, {"SolidMaterial", "SolidOccupancy"})
local b = op:GetBlock()
buffer.writeu8(b.Channels.SolidMaterial, 0, 6) -- Sand
buffer.writeu8(b.Channels.SolidOccupancy, 0, 255)
op:CommitBlock(b)
"#;
    let s = d.dom.insert(sss, InstanceBuilder::new("Script").with_name("T").with_property("Source", src.to_string()));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(s);
    for _ in 0..3 {
        rt.step(1.0 / 60.0);
    }
    let w = rt.leave();
    set_async_beta(false);
    let v = rustudio_core::terrain::Voxels::from_dom(&w.d().dom).expect("SmoothGrid").expect("decodes");
    assert_eq!(v.get(0, 0, 0), (6, 1.0));
    let meshes = rustudio_core::terrain::build_meshes(&v);
    assert!(meshes.iter().any(|m| m.material == 6 && !m.indices.is_empty()), "no Sand mesh");
}

/// Without the beta (Studio's own setting) every creator is refused first.
#[test]
fn creators_refuse_without_the_beta() {
    set_async_beta(false);
    let out = run(r#"
local T = workspace.Terrain
for _, n in {"ReadVoxelsAsync_beta", "WriteVoxelsAsync_beta", "ModifyVoxelsAsync_beta", "IterateVoxelsAsync_beta", "ClearVoxelsAsync_beta"} do
    print(n, pcall(function() return T[n](T) end))
end
"#);
    assert_eq!(out.matches("false Beta is not enabled").count(), 5, "{out}");
}

/// One operation covers at most MAX_VOXELS voxels (4 MiB of buffers over
/// 4 channels); a region past it is refused before any buffer is made.
#[test]
fn region_size_is_capped_at_the_buffer_limit() {
    let out = beta(r#"
local T = workspace.Terrain
local function e(r) local ok, m = pcall(function() return T:WriteVoxelsAsync_beta(r, 4, {"SolidMaterial"}) end) print("E", ok, typeof(m) == "string" and m or typeof(m)) end
e(Region3.new(Vector3.zero, Vector3.new(4096, 4096, 4)))
e(Region3.new(Vector3.zero, Vector3.new(4096, 4096, 8)))
"#);
    assert!(out.contains("E true Object"), "{out}");
    assert!(out.contains("E false Region is too large"), "{out}");
}
