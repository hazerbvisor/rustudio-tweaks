//! BasePart physics (mass, assemblies, network ownership, impulses), Model
//! (ScaleTo, identity orientation, persistent players), WorldRoot
//! (ArePartsTouchingOthers, IsRegion3Empty) and Workspace members, as
//! Studio 0.705 does them (measured in an offline Studio; numbers in
//! checks/parity/world.md).
//!
//! Mass: PhysicalProperties density (CustomPhysicalProperties, else the
//! material's) × the shape's volume (Ball: the smallest side is the
//! diameter; Cylinder: X long, min(Y, Z) across; Wedge ½, CornerWedge ⅓ of
//! the box; MeshParts / unions their box), each side at least 0.05 stud. A
//! Massless part weighs nothing unless it is its assembly's root.
//! Assemblies: parts joined by enabled rigid joints (JointInstances other
//! than the Rotate* / VelocityMotor hinges, WeldConstraints) under
//! Workspace. Root: an anchored part is its own root (and every unanchored
//! part joined to one takes the first anchored part); otherwise
//! Massless=false first, then RootPriority, then a part named
//! HumanoidRootPart, then the largest volume (ties: the longest side).
//! Inertia is the shape's (box for wedges) about the assembly's centre of
//! mass; AngularAccelerationToTorque = I·α + ω×(I·ω), as Studio returns.
//!
//! Network ownership: no clients own anything in a Run session; the API
//! keeps Studio's checks and messages, remembers SetNetworkOwner /
//! SetNetworkOwnershipAuto per assembly, and a player's character answers
//! its player under automatic ownership; loose assemblies go to the closest
//! player within its simulation radius (`auto_owner`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};

use glam::{Mat3, Vec3};
use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use super::util::*;
use rustudio_core::doc::{self, Document};
use crate::ltypes::*;
use rustudio_core::math::Xform;
use crate::runtime::*;

// ------------------------------------------------------------- assemblies

/// What one joint or constraint under Workspace adds to the graph, kept so
/// a change to it can be undone without walking the workspace.
#[derive(Default, Clone, PartialEq, Debug)]
struct JointRec {
    /// The parts it is listed under in `joints` (GetJoints), only when active.
    named: Vec<Ref>,
    /// Every part endpoint referenced by the joint (active or inactive), so
    /// moving a part into/out of a world re-evaluates its joints.
    watched: Vec<Ref>,
    atts: Vec<Ref>,
    /// The rigid edge it makes between non-(anchored,anchored) parts (assembly graph).
    edge: Option<(Ref, Ref)>,
    /// The active linking pair (including anchored-anchored rigid joints, for GetConnectedParts).
    link: Option<(Ref, Ref)>,
    /// Joint class union rank (adapted from roblox-engine-emulator src/world/joints.rs).
    rank: u8,
}

/// Parts, the rigid joints between them and the assemblies they form. Kept
/// current from the change journal like Studio's assemblies, which follow
/// joint connects and disconnects (only the assemblies a change touches are
/// redone; a full walk of the workspace only when the journal can't say).
#[derive(Default)]
pub struct Graph {
    /// Part → its group (rigidly joined parts).
    group: HashMap<Ref, usize>,
    /// Groups by index (an emptied slot is in `free`).
    groups: Vec<Vec<Ref>>,
    free: Vec<usize>,
    /// Part → parts it is rigidly joined to directly (one entry per joint).
    rigid: HashMap<Ref, Vec<Ref>>,
    /// Part → active joints and constraints naming it (GetJoints).
    joints: HashMap<Ref, Vec<Ref>>,
    /// Part → every joint in `recs` referencing this part (active or inactive).
    watch: HashMap<Ref, Vec<Ref>>,
    roots: Vec<(Ref, bool)>,
    /// Unanchored part in a multi-anchored component → the anchored part that claimed it.
    claimed_roots: HashMap<Ref, Ref>,
    /// Joint or constraint under Workspace/WorldModel/JointsService → what it adds.
    recs: HashMap<Ref, JointRec>,
    /// Attachment → the constraints naming it (moving one moves the constraint).
    att: HashMap<Ref, Vec<Ref>>,
    /// Part → the joint its place in its assembly's member order came from
    /// when last keyed (`MemberKeys`).
    best: HashMap<Ref, Ref>,
    /// Monotonic stamp counter + per-part / per-joint stamps for tie-breaking
    /// and multi-anchor claiming (adapted from roblox-engine-emulator src/world/joints.rs).
    next_stamp: u64,
    part_stamp: HashMap<Ref, u64>,
    joint_stamp: HashMap<Ref, u64>,
    /// Part → its own mass (`part_mass`), kept until the part changes (its
    /// CFrame and velocities aside) or moves in the tree.
    masses: std::cell::RefCell<HashMap<Ref, rustudio_physics::physics::PMass>>,
}

/// Property changes that leave a part's own mass as it was.
fn massless_change(name: &str) -> bool {
    matches!(
        name,
        "CFrame" | "AssemblyLinearVelocity" | "AssemblyAngularVelocity" | "Velocity" | "RotVelocity"
    )
}

fn rigid_joint(class: &str) -> bool {
    matches!(class, "WeldConstraint" | "RigidConstraint")
        || doc::is_a(class, "JointInstance")
            && !matches!(class, "Rotate" | "RotateP" | "RotateV" | "VelocityMotor")
}

fn anchored(d: &Document, r: Ref) -> bool {
    boolp(d, r, "Anchored", false) || d.class_of(r).is_some_and(|c| c == "Terrain")
}

/// 0 other, 1 part, 2 Part0/Part1 joint, 3 Attachment0/Attachment1 constraint.
fn kind_of(class: &str) -> u8 {
    if doc::is_a(class, "BasePart") {
        1
    } else if class == "WeldConstraint"
        || (doc::is_a(class, "JointInstance") && class != "VelocityMotor")
    {
        2
    } else if doc::is_a(class, "Constraint") && class != "NoCollisionConstraint" {
        3
    } else {
        0
    }
}

/// Nearest enclosing WorldRoot (`Workspace` or `WorldModel`) of `r`, if any.
fn world_root_of(d: &Document, r: Ref) -> Option<Ref> {
    let mut cur = d.dom.get_by_ref(r)?.parent();
    while cur.is_some() {
        let inst = d.dom.get_by_ref(cur)?;
        if doc::is_a(inst.class.as_str(), "WorldRoot") {
            return Some(cur);
        }
        cur = inst.parent();
    }
    None
}

/// WorldRoot that a joint/constraint belongs to: its enclosing WorldRoot, or
/// `Workspace` when parented inside `JointsService` (matching Roblox).
fn joint_world_root(d: &Document, r: Ref) -> Option<Ref> {
    let mut cur = d.dom.get_by_ref(r)?.parent();
    while cur.is_some() {
        let inst = d.dom.get_by_ref(cur)?;
        if doc::is_a(inst.class.as_str(), "WorldRoot") {
            return Some(cur);
        }
        if inst.class.as_str() == "JointsService" {
            return d.workspace();
        }
        cur = inst.parent();
    }
    None
}

/// Joint class priority for multi-anchor claiming and spanning-tree selection
/// (adapted from roblox-engine-emulator src/world/joints.rs).
fn union_rank(class: &str) -> u8 {
    match class {
        "Weld" | "ManualWeld" | "Snap" | "Glue" | "ManualGlue" => 0,
        "RigidConstraint" => 1,
        "WeldConstraint" => 2,
        "Motor" => 3,
        "Motor6D" => 4,
        "AnimationConstraint" => 5,
        _ => 6,
    }
}

/// What joint `r` (of `kind` 2 or 3, inside a WorldRoot or JointsService) adds now.
fn joint_rec(d: &Document, wr: Ref, r: Ref, kind: u8, class: &str) -> JointRec {
    let mut rec = JointRec { rank: union_rank(class), ..Default::default() };
    let pair = if kind == 2 {
        (refp(d, r, "Part0"), refp(d, r, "Part1"))
    } else {
        for k in ["Attachment0", "Attachment1"] {
            if let Some(a) = refp(d, r, k) {
                rec.atts.push(a);
            }
        }
        let pp = |k: &str| refp(d, r, k).and_then(|a| rustudio_core::body::attachment_part(d, a));
        (pp("Attachment0"), pp("Attachment1"))
    };
    if let Some(a) = pair.0 {
        rec.watched.push(a);
    }
    if let Some(b) = pair.1 {
        if pair.0 != Some(b) {
            rec.watched.push(b);
        }
    }
    if let (Some(a), Some(b)) = pair {
        let kinematic_ac = class == "AnimationConstraint" && boolp(d, r, "IsKinematic", false);
        let active_endpoints = a != b
            && rustudio_core::body::joint_enabled(d, r)
            && is_part(d, a)
            && is_part(d, b)
            && world_root_of(d, a) == Some(wr)
            && world_root_of(d, b) == Some(wr);
        if active_endpoints {
            rec.named.push(a);
            rec.named.push(b);
            if rigid_joint(class) || kinematic_ac {
                rec.link = Some((a, b));
                if !(anchored(d, a) && anchored(d, b)) {
                    rec.edge = Some((a, b));
                }
            }
        }
    }
    rec
}

fn remove_one(map: &mut HashMap<Ref, Vec<Ref>>, k: Ref, v: Ref) {
    if let Some(list) = map.get_mut(&k) {
        if let Some(i) = list.iter().position(|x| *x == v) {
            list.remove(i);
        }
        if list.is_empty() {
            map.remove(&k);
        }
    }
}

/// Where `r` comes in `descendants_of` (breadth first, children in order):
/// its depth, then its path of child positions. `at` remembers each
/// visited parent's child positions: an assembly of a big model's parts
/// asks about the same parents for every joint, and a scan of a parent
/// with thousands of children per joint made re-sorting such an assembly
/// quadratic (a welded map arriving in pieces).
fn bfs_key(d: &Document, r: Ref, at: &mut ChildPositions) -> (usize, Vec<u32>) {
    let mut path = Vec::new();
    let mut cur = r;
    while let Some(i) = d.dom.get_by_ref(cur) {
        let parent = i.parent();
        let Some(p) = d.dom.get_by_ref(parent) else { break };
        if at.parents.insert(parent) {
            at.pos.extend(p.children().iter().enumerate().map(|(k, c)| (*c, k as u32)));
        }
        path.push(at.pos.get(&cur).copied().unwrap_or(0));
        cur = parent;
    }
    path.reverse();
    (path.len(), path)
}

/// Child positions of the parents `bfs_key` has seen (one document state).
#[derive(Default)]
struct ChildPositions {
    parents: rustc_hash::FxHashSet<Ref>,
    pos: rustc_hash::FxHashMap<Ref, u32>,
}

/// A part's place in a full build's member order: its first rigid joint's
/// `bfs_key`, then 0 as that joint's Part0, 1 as its Part1.
type MemberKey = ((usize, Vec<u32>), u8);

/// `MemberKey`s, each joint's and part's key worked out once (one
/// document state).
#[derive(Default)]
struct MemberKeys {
    joints: HashMap<Ref, (usize, Vec<u32>)>,
    /// Parts keyed by `cached`, and the joint each key came from.
    parts: HashMap<Ref, Option<(MemberKey, Ref)>>,
    at: ChildPositions,
}

impl MemberKeys {
    /// `p`'s key from joint `j` (None: `j` makes no rigid edge with `p`).
    fn joint_key(&mut self, g: &Graph, d: &Document, j: Ref, p: Ref) -> Option<MemberKey> {
        let (a, b) = g.recs.get(&j).and_then(|r| r.edge)?;
        let side = if a == p { 0 } else if b == p { 1 } else { return None };
        let at = &mut self.at;
        Some((self.joints.entry(j).or_insert_with(|| bfs_key(d, j, at)).clone(), side))
    }

    /// `p`'s key and the joint it comes from, from all of `p`'s joints.
    fn of(&mut self, g: &Graph, d: &Document, p: Ref) -> Option<(MemberKey, Ref)> {
        let mut best: Option<(MemberKey, Ref)> = None;
        for &j in g.joints.get(&p).into_iter().flatten() {
            let Some(k) = self.joint_key(g, d, j, p) else { continue };
            if best.as_ref().is_none_or(|(bk, _)| k < *bk) {
                best = Some((k, j));
            }
        }
        best
    }

    /// `p`'s key after an edit that added joints and took none away (`dj`:
    /// the joints the edit touched): the better of its last key's joint's
    /// (when that one didn't change: the others kept their order behind it)
    /// and its changed joints', else from all of its joints. A part with
    /// many joints (a map's every part welded to one base) costs a key or
    /// two, not one per weld. Also whether the joint it comes from changed
    /// (its place in the order may have).
    fn updated(&mut self, g: &Graph, d: &Document, p: Ref, dj: &HashSet<Ref>) -> (Option<(MemberKey, Ref)>, bool) {
        let last = g.best.get(&p).copied().filter(|j| !dj.contains(j));
        if let Some(k) = self.parts.get(&p) {
            return (k.clone(), k.as_ref().map(|k| k.1) != last);
        }
        let (k, moved) = match last.and_then(|j| Some((self.joint_key(g, d, j, p)?, j))) {
            Some(mut best) => {
                for &j in g.joints.get(&p).into_iter().flatten().filter(|j| dj.contains(*j)) {
                    if let Some(k) = self.joint_key(g, d, j, p).filter(|k| *k < best.0) {
                        best = (k, j);
                    }
                }
                let moved = Some(best.1) != last;
                (Some(best), moved)
            }
            None => (self.of(g, d, p), true),
        };
        self.parts.insert(p, k.clone());
        (k, moved)
    }

    fn cached(&mut self, g: &Graph, d: &Document, p: Ref, dj: &HashSet<Ref>) -> Option<(MemberKey, Ref)> {
        self.updated(g, d, p, dj).0
    }
}

fn build(d: &Document) -> Graph {
    let _b = rustudio_core::bench::scope("joint_graph");
    let mut g = Graph::default();
    let mut kinds: rustc_hash::FxHashMap<rbx_dom_weak::Ustr, u8> = Default::default();
    let mut edges: Vec<(Ref, Ref)> = Vec::new();
    let ws = d.workspace();
    // Iterative DFS tracking the active WorldRoot (Workspace, WorldModel, or
    // JointsService -> Workspace) so we skip parent-chain walks and avoid
    // stamping parts outside any WorldRoot (e.g. CorePackages / ServerStorage).
    let mut stack: Vec<(Ref, Option<Ref>)> = Vec::with_capacity(256);
    stack.push((d.dom.root_ref(), None));
    while let Some((r, active_wr)) = stack.pop() {
        let Some(inst) = d.dom.get_by_ref(r) else { continue };
        let class = inst.class;
        let cstr = class.as_str();
        if active_wr.is_none() && cstr == "CorePackages" {
            continue;
        }
        let next_wr = if cstr == "Workspace" || cstr == "WorldModel" {
            Some(r)
        } else if cstr == "JointsService" {
            ws
        } else {
            active_wr
        };
        if let Some(wr) = active_wr {
            let kind = *kinds.entry(class).or_insert_with(|| kind_of(cstr));
            if kind == 1 {
                g.next_stamp += 1;
                g.part_stamp.insert(r, g.next_stamp);
            } else if kind >= 2 {
                let rec = joint_rec(d, wr, r, kind, cstr);
                g.next_stamp += 1;
                g.joint_stamp.insert(r, g.next_stamp);
                if let Some((a, b)) = rec.edge {
                    g.best.entry(a).or_insert(r);
                    g.best.entry(b).or_insert(r);
                    edges.push((a, b));
                }
                g.add_rec(r, rec);
            }
        }
        let children = inst.children();
        for &c in children.iter().rev() {
            stack.push((c, next_wr));
        }
    }
    // single-part assemblies: the lookups' fallback, so they get no entry.
    let mut parts: Vec<Ref> = Vec::new();
    let mut idx: HashMap<Ref, usize> = HashMap::new();
    let mut id_of = |r: Ref, parts: &mut Vec<Ref>| {
        *idx.entry(r).or_insert_with(|| {
            parts.push(r);
            parts.len() - 1
        })
    };
    let edges: Vec<(usize, usize)> = edges.into_iter().map(|(a, b)| (id_of(a, &mut parts), id_of(b, &mut parts))).collect();
    let mut up: Vec<usize> = (0..parts.len()).collect();
    fn find(up: &mut [usize], mut i: usize) -> usize {
        while up[i] != i {
            up[i] = up[up[i]];
            i = up[i];
        }
        i
    }
    for (ia, ib) in edges {
        let (ra, rb) = (find(&mut up, ia), find(&mut up, ib));
        if ra != rb {
            up[ra] = rb;
        }
    }
    let mut slot: HashMap<usize, usize> = HashMap::new();
    for (i, r) in parts.iter().enumerate() {
        let root = find(&mut up, i);
        let gi = *slot.entry(root).or_insert_with(|| {
            g.groups.push(Vec::new());
            g.groups.len() - 1
        });
        g.groups[gi].push(*r);
        g.group.insert(*r, gi);
    }
    let group_count = g.groups.len();
    g.roots.resize(group_count, (Ref::none(), false));
    for gi in 0..group_count {
        g.refresh_group_roots(d, gi);
    }
    g
}

fn part_root_key(d: &Document, r: Ref, stamps: &HashMap<Ref, u64>) -> (bool, i32, f32, u64) {
    (
        !boolp(d, r, "Massless", false),
        rustudio_render::scene::f32_of(d.prop(r, "RootPriority")).unwrap_or(0.0) as i32,
        rustudio_physics::physics::root_weight(d, r),
        stamps.get(&r).copied().unwrap_or(0),
    )
}

fn pick_root(d: &Document, members: &[Ref], stamps: &HashMap<Ref, u64>) -> (Ref, bool) {
    if let Some(a) = members.iter().find(|r| anchored(d, **r)) {
        return (*a, true);
    }
    // Roblox (adapted from roblox-engine-emulator src/world/joints.rs):
    // Anchored > non-Massless > RootPriority > largest face * seat/HRP/Torso weight > later-made.
    let mut best = members[0];
    let mut bk = part_root_key(d, best, stamps);
    for &r in &members[1..] {
        let k = part_root_key(d, r, stamps);
        let better = (k.0, k.1) > (bk.0, bk.1)
            || (k.0, k.1) == (bk.0, bk.1)
                && (k.2 > bk.2 + 1e-6 || (k.2 - bk.2).abs() <= 1e-6 && k.3 > bk.3);
        if better {
            best = r;
            bk = k;
        }
    }
    (best, false)
}

thread_local! {
    /// Document id → its joint graph (server and client documents share a thread).
    static GRAPHS: RefCell<Vec<(u64, Graph)>> = const { RefCell::new(Vec::new()) };
}

/// Properties that change which parts are joined, or which part is a root.
fn structural_prop(name: &str) -> bool {
    matches!(
        name,
        "Part0"
            | "Part1"
            | "Attachment0"
            | "Attachment1"
            | "Enabled"
            | "State"
            | "IsKinematic"
            | "Anchored"
            | "Massless"
            | "RootPriority"
            | "Parent"
    )
}

impl Graph {
    fn in_multi(&self, r: Ref) -> bool {
        self.group.get(&r).is_some_and(|gi| self.groups[*gi].len() > 1)
    }

    fn add_rec(&mut self, r: Ref, rec: JointRec) {
        for p in &rec.named {
            self.joints.entry(*p).or_default().push(r);
        }
        for p in &rec.watched {
            self.watch.entry(*p).or_default().push(r);
        }
        for a in &rec.atts {
            self.att.entry(*a).or_default().push(r);
        }
        if let Some((a, b)) = rec.edge {
            self.rigid.entry(a).or_default().push(b);
            self.rigid.entry(b).or_default().push(a);
        }
        self.recs.insert(r, rec);
    }

    fn remove_rec(&mut self, r: Ref) -> Option<JointRec> {
        let rec = self.recs.remove(&r)?;
        for p in &rec.named {
            remove_one(&mut self.joints, *p, r);
        }
        for p in &rec.watched {
            remove_one(&mut self.watch, *p, r);
        }
        for a in &rec.atts {
            remove_one(&mut self.att, *a, r);
        }
        if let Some((a, b)) = rec.edge {
            remove_one(&mut self.rigid, a, b);
            remove_one(&mut self.rigid, b, a);
        }
        Some(rec)
    }

    /// Recomputes `self.roots[gi]` and (for multi-anchored components)
    /// `self.claimed_roots` using Roblox's `(union_rank, Reverse(joint_stamp))`
    /// claiming order (adapted from roblox-engine-emulator src/world/joints.rs).
    fn refresh_group_roots(&mut self, d: &Document, gi: usize) {
        let members = &self.groups[gi];
        if members.is_empty() {
            self.roots[gi] = (Ref::none(), false);
            return;
        }
        for &m in members {
            self.claimed_roots.remove(&m);
        }
        let anchors: Vec<Ref> = members.iter().copied().filter(|&p| anchored(d, p)).collect();
        if anchors.len() <= 1 {
            self.roots[gi] = pick_root(d, members, &self.part_stamp);
            return;
        }
        let index: HashMap<Ref, usize> = members.iter().enumerate().map(|(i, &p)| (p, i)).collect();
        let mut parent: Vec<usize> = (0..members.len()).collect();
        let mut fixed: Vec<Option<Ref>> = vec![None; members.len()];
        for &a in &anchors {
            if let Some(&slot) = index.get(&a) {
                fixed[slot] = Some(a);
            }
        }
        fn find(parent: &mut [usize], mut at: usize) -> usize {
            while parent[at] != at {
                parent[at] = parent[parent[at]];
                at = parent[at];
            }
            at
        }
        let mut seen_j: HashSet<Ref> = HashSet::new();
        let mut order: Vec<(u8, std::cmp::Reverse<u64>, usize, usize)> = Vec::new();
        for &p in members {
            for &j in self.joints.get(&p).into_iter().flatten() {
                if !seen_j.insert(j) {
                    continue;
                }
                let Some(rec) = self.recs.get(&j) else { continue };
                let Some((a, b)) = rec.edge else { continue };
                let (Some(&ia), Some(&ib)) = (index.get(&a), index.get(&b)) else { continue };
                let st = self.joint_stamp.get(&j).copied().unwrap_or(0);
                order.push((rec.rank, std::cmp::Reverse(st), ia, ib));
            }
        }
        order.sort_unstable_by_key(|&(rank, rev_st, _, _)| (rank, rev_st));
        for (_, _, a, b) in order {
            let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
            if ra == rb || (fixed[ra].is_some() && fixed[rb].is_some()) {
                continue;
            }
            parent[rb] = ra;
            fixed[ra] = fixed[ra].or(fixed[rb]);
        }
        for (&p, &slot) in &index {
            let set = find(&mut parent, slot);
            if let Some(root) = fixed[set] {
                self.claimed_roots.insert(p, root);
            }
        }
        self.roots[gi] = (anchors[0], true);
    }

    /// Notes what a change to `x` can affect: joints to look at again, parts
    /// whose assembly (or its root) to redo.
    fn touch(&self, d: &Document, x: Ref, dj: &mut HashSet<Ref>, dp: &mut HashSet<Ref>) {
        if self.recs.contains_key(&x) || d.class_of(x).is_some_and(|c| joint_class(c.as_str())) {
            dj.insert(x);
        }
        if let Some(js) = self.att.get(&x) {
            dj.extend(js.iter().copied());
        }
        if let Some(js) = self.joints.get(&x) {
            dj.extend(js.iter().copied());
            dp.insert(x);
        }
        if let Some(js) = self.watch.get(&x) {
            dj.extend(js.iter().copied());
            dp.insert(x);
        }
        if self.group.contains_key(&x) {
            dp.insert(x);
        }
    }
    /// Brings the graph up to date with journal marks: only the joints they
    /// touch are read again, only the assemblies those change are redone.
    fn update(&mut self, d: &Document, marks: &[doc::Mark]) {
        let mut dj: HashSet<Ref> = HashSet::new();
        let mut dp: HashSet<Ref> = HashSet::new();
        let touching = rustudio_core::bench::scope("jg_touch");
        for m in marks {
            match *m {
                doc::Mark::Prop(r, name) => {
                    let n = name.as_str();
                    if !massless_change(n) {
                        self.masses.get_mut().remove(&r);
                    }
                    if structural_prop(n) {
                        self.touch(d, r, &mut dj, &mut dp);
                    } else if (n == "Size" || n == "Name") && self.in_multi(r) {
                        // the root pick weighs each joined part's largest face,
                        // and its name (HumanoidRootPart, Torso)
                        dp.insert(r);
                    }
                }
                doc::Mark::Tree(r) => {
                    let masses = self.masses.get_mut();
                    if !masses.is_empty() {
                        masses.remove(&r);
                        for x in d.subtree(r) {
                            masses.remove(&x);
                        }
                    }
                    if d.class_of(r).is_some_and(|c| doc::is_a(c.as_str(), "BasePart"))
                        && !self.part_stamp.contains_key(&r)
                    {
                        self.next_stamp += 1;
                        self.part_stamp.insert(r, self.next_stamp);
                    }
                    self.touch(d, r, &mut dj, &mut dp);
                    for x in d.subtree(r) {
                        if d.class_of(x).is_some_and(|c| doc::is_a(c.as_str(), "BasePart"))
                            && !self.part_stamp.contains_key(&x)
                        {
                            self.next_stamp += 1;
                            self.part_stamp.insert(x, self.next_stamp);
                        }
                        self.touch(d, x, &mut dj, &mut dp);
                    }
                }
            }
        }
        drop(touching);
        if dj.is_empty() && dp.is_empty() {
            return;
        }
        let _b = rustudio_core::bench::scope("joint_graph_update");
        rustudio_core::bench::add("count: jg_marks", marks.len() as f64, 1);
        rustudio_core::bench::add("count: jg_joints", dj.len() as f64, 1);
        rustudio_core::bench::add("count: jg_parts", dp.len() as f64, 1);
        let recs = rustudio_core::bench::scope("jg_recs");
        let ws = d.workspace();
        // Rigid edges that went away (assemblies may split: redone whole)
        // and edges new to the graph (assemblies only merge: `merge_in`).
        let mut removed = false;
        let mut added: Vec<(Ref, Ref)> = Vec::new();
        let same = |x: Option<(Ref, Ref)>, y: Option<(Ref, Ref)>| match (x, y) {
            (Some((a, b)), Some((c, e))) => (a, b) == (c, e) || (a, b) == (e, c),
            (None, None) => true,
            _ => false,
        };
        for &j in &dj {
            let old = self.remove_rec(j).and_then(|old| old.edge);
            if let Some((a, b)) = old {
                dp.insert(a);
                dp.insert(b);
            }
            let mut new = None;
            if let Some(inst) = d.dom.get_by_ref(j) {
                let kind = kind_of(inst.class.as_str());
                if kind >= 2 {
                    if let Some(wr) = joint_world_root(d, j) {
                        let rec = joint_rec(d, wr, j, kind, inst.class.as_str());
                        new = rec.edge;
                        if let Some((a, b)) = rec.edge {
                            dp.insert(a);
                            dp.insert(b);
                        }
                        if !same(old, new) || !self.joint_stamp.contains_key(&j) {
                            self.next_stamp += 1;
                            self.joint_stamp.insert(j, self.next_stamp);
                        }
                        self.add_rec(j, rec);
                    }
                }
            }
            if !same(old, new) {
                removed |= old.is_some();
                added.extend(new);
            }
        }
        drop(recs);
        let _r = rustudio_core::bench::scope("jg_regroup");
        if removed {
            rustudio_core::bench::add("count: jg_removed", 1.0, 1);
            self.regroup(d, dp, &dj);
        } else {
            self.merge_in(d, dp, &dj, &added);
        }
    }

    /// Redoes the assemblies of `dp`'s parts (and any its joints now reach).
    fn regroup(&mut self, d: &Document, dp: HashSet<Ref>, dj: &HashSet<Ref>) {
        let mut todo: Vec<Ref> = Vec::new();
        let mut queued: HashSet<Ref> = HashSet::new();
        let mut was: HashMap<Ref, (usize, usize)> = HashMap::new();
        let mut olds = 0;
        for &p in &dp {
            self.dissolve(p, &mut todo, &mut queued, &mut was, &mut olds);
            if queued.insert(p) {
                todo.push(p);
            }
        }
        let mut keys = MemberKeys::default();
        let mut done: HashSet<Ref> = HashSet::new();
        let mut i = 0;
        while i < todo.len() {
            let start = todo[i];
            i += 1;
            if done.contains(&start) || !self.rigid.contains_key(&start) {
                continue;
            }
            let mut comp = vec![start];
            done.insert(start);
            let mut k = 0;
            while k < comp.len() {
                let p = comp[k];
                k += 1;
                let next: Vec<Ref> = self.rigid.get(&p).cloned().unwrap_or_default();
                for q in next {
                    // (a part whose assembly wasn't marked joins this one now)
                    self.dissolve(q, &mut todo, &mut queued, &mut was, &mut olds);
                    if done.insert(q) {
                        comp.push(q);
                    }
                }
            }
            rustudio_core::bench::add("count: jg_regrouped", comp.len() as f64, 1);
            let sorting = rustudio_core::bench::scope("jg_sort");
            let comp = self.order_split(d, comp, &dp, dj, &was, &mut keys);
            drop(sorting);
            let gi = match self.free.pop() {
                Some(gi) => gi,
                None => {
                    self.groups.push(Vec::new());
                    self.roots.push((Ref::none(), false));
                    self.groups.len() - 1
                }
            };
            for p in &comp {
                self.group.insert(*p, gi);
            }
            self.groups[gi] = comp;
            self.refresh_group_roots(d, gi);
        }
        // (a part no assembly took back has no rigid joint left: no first one)
        for p in queued {
            if !self.group.contains_key(&p) {
                self.best.remove(&p);
            }
        }
    }

    /// Orders a regrouped assembly's parts. A piece of one old assembly
    /// (a welded map coming apart: a weld removed, a part destroyed) keeps
    /// its parts' old order, since removing joints shifts the remaining
    /// ones' places alike, and only the parts whose first joint changed
    /// (all in `dp`) or that are new to it are keyed and slotted in, so a
    /// map losing welds every frame isn't keyed and sorted whole for each.
    /// Anything else (pieces of several assemblies, mostly new parts) is
    /// sorted in full.
    fn order_split(
        &mut self,
        d: &Document,
        mut comp: Vec<Ref>,
        dp: &HashSet<Ref>,
        dj: &HashSet<Ref>,
        was: &HashMap<Ref, (usize, usize)>,
        keys: &mut MemberKeys,
    ) -> Vec<Ref> {
        let mut src: Option<usize> = None;
        let mut kept: Vec<(usize, Ref)> = Vec::with_capacity(comp.len());
        let mut fresh: Vec<Ref> = Vec::new();
        for &p in &comp {
            let old = was.get(&p).copied().filter(|_| {
                self.best.contains_key(&p) && !(dp.contains(&p) && keys.updated(self, d, p, dj).1)
            });
            match old {
                Some((gi, at)) if src.is_none_or(|s| s == gi) => {
                    src = Some(gi);
                    kept.push((at, p));
                }
                Some(_) => {
                    self.sort_members(d, &mut comp);
                    return comp;
                }
                None => fresh.push(p),
            }
        }
        if fresh.len() * 8 > comp.len() {
            self.sort_members(d, &mut comp);
            return comp;
        }
        kept.sort_unstable_by_key(|(at, _)| *at);
        let mut base: Vec<Ref> = kept.into_iter().map(|(_, p)| p).collect();
        let mut keyed: Vec<(Option<(MemberKey, Ref)>, Ref)> =
            fresh.into_iter().map(|p| (keys.cached(self, d, p, dj), p)).collect();
        keyed.sort_by(|a, b| a.0.as_ref().map(|k| &k.0).cmp(&b.0.as_ref().map(|k| &k.0)));
        for (k, p) in keyed {
            let key = k.as_ref().map(|k| &k.0);
            let at = base.partition_point(|m| keys.cached(self, d, *m, dj).as_ref().map(|k| &k.0) <= key);
            base.insert(at, p);
            match k {
                Some((_, j)) => self.best.insert(p, j),
                None => self.best.remove(&p),
            };
        }
        base
    }

    /// Takes `p`'s assembly apart, queueing its parts to be grouped again;
    /// `was` notes each part's old assembly (numbered in `olds`) and place.
    fn dissolve(
        &mut self,
        p: Ref,
        todo: &mut Vec<Ref>,
        queued: &mut HashSet<Ref>,
        was: &mut HashMap<Ref, (usize, usize)>,
        olds: &mut usize,
    ) {
        let Some(gi) = self.group.remove(&p) else { return };
        let members = std::mem::take(&mut self.groups[gi]);
        self.roots[gi] = (Ref::none(), false);
        self.free.push(gi);
        let id = *olds;
        for (at, m) in members.into_iter().enumerate() {
            self.group.remove(&m);
            self.claimed_roots.remove(&m);
            was.insert(m, (id, at));
            if queued.insert(m) {
                todo.push(m);
            }
        }
    }

    /// Orders an assembly's parts as a full build lists them (the root pick
    /// keeps the first of equals): by the first rigid joint naming each, in
    /// `descendants_of` order, Part0 before Part1.
    fn sort_members(&mut self, d: &Document, comp: &mut [Ref]) {
        let mut keys = MemberKeys::default();
        let mut keyed: Vec<(Option<(MemberKey, Ref)>, Ref)> = comp.iter().map(|p| (keys.of(self, d, *p), *p)).collect();
        keyed.sort_by(|a, b| a.0.as_ref().map(|k| &k.0).cmp(&b.0.as_ref().map(|k| &k.0)));
        for (slot, (k, p)) in comp.iter_mut().zip(keyed) {
            *slot = p;
            if let Some((_, j)) = k {
                self.best.insert(p, j);
            }
        }
    }

    /// Regroups after joints were only added (no rigid edge went away), the
    /// case of a model streaming in or being built: assemblies can only
    /// merge. The biggest one touched keeps its ordered members and the
    /// rest (new parts, smaller assemblies, `dp`'s parts, whose order may
    /// have changed) are keyed and slotted in, instead of re-sorting the
    /// whole assembly for each piece (a part welded into a map of
    /// thousands re-sorted all of them). The members' relative order
    /// survives other edits: inserting or removing an instance shifts its
    /// later siblings alike, and anything that moves a joint marks it, so
    /// its parts are in `dp`.
    fn merge_in(&mut self, d: &Document, dp: HashSet<Ref>, dj: &HashSet<Ref>, added: &[(Ref, Ref)]) {
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum Unit {
            Group(usize),
            Part(Ref),
        }
        let unit = |g: &Graph, p: Ref| g.group.get(&p).map_or(Unit::Part(p), |gi| Unit::Group(*gi));
        fn find(up: &mut HashMap<Unit, Unit>, u: Unit) -> Unit {
            let mut r = *up.entry(u).or_insert(u);
            while let Some(&n) = up.get(&r).filter(|n| **n != r) {
                r = n;
            }
            up.insert(u, r);
            r
        }
        let mut up: HashMap<Unit, Unit> = HashMap::new();
        for &(a, b) in added {
            let (ra, rb) = (find(&mut up, unit(self, a)), find(&mut up, unit(self, b)));
            if ra != rb {
                up.insert(ra, rb);
            }
        }
        for &p in &dp {
            if self.rigid.contains_key(&p) {
                find(&mut up, unit(self, p));
            }
        }
        let mut comps: HashMap<Unit, Vec<Unit>> = HashMap::new();
        for u in up.keys().copied().collect::<Vec<_>>() {
            let root = find(&mut up, u);
            comps.entry(root).or_default().push(u);
        }
        let mut keys = MemberKeys::default();
        for units in comps.into_values() {
            let big = units
                .iter()
                .filter_map(|u| match u {
                    Unit::Group(gi) => Some(*gi),
                    Unit::Part(_) => None,
                })
                .max_by_key(|gi| self.groups[*gi].len());
            let mut base = big.map(|gi| std::mem::take(&mut self.groups[gi])).unwrap_or_default();
            let mut inserts: Vec<Ref> = Vec::new();
            for u in &units {
                match *u {
                    Unit::Group(gi) if Some(gi) != big => {
                        inserts.append(&mut self.groups[gi]);
                        self.roots[gi] = (Ref::none(), false);
                        self.free.push(gi);
                    }
                    Unit::Group(_) => {}
                    Unit::Part(p) => inserts.push(p),
                }
            }
            // `dp`'s parts in it: out, when their place may have changed.
            let mut keyed: Vec<(Option<(MemberKey, Ref)>, Ref)> = Vec::new();
            if big.is_some() {
                let mut out: HashSet<Ref> = HashSet::new();
                for &p in &dp {
                    if big.is_some_and(|gi| self.group.get(&p) == Some(&gi)) {
                        let (k, moved) = keys.updated(self, d, p, dj);
                        if moved {
                            out.insert(p);
                            keyed.push((k, p));
                        }
                    }
                }
                if !out.is_empty() {
                    base.retain(|p| !out.contains(p));
                }
            }
            for p in inserts {
                keyed.push((keys.cached(self, d, p, dj), p));
            }
            rustudio_core::bench::add("count: jg_regrouped", keyed.len() as f64, 1);
            let members = if keyed.len() * 8 > base.len() {
                // (much of it new: one sort)
                base.extend(keyed.into_iter().map(|(_, p)| p));
                self.sort_members(d, &mut base);
                base
            } else {
                keyed.sort_by(|a, b| a.0.as_ref().map(|k| &k.0).cmp(&b.0.as_ref().map(|k| &k.0)));
                for (k, p) in keyed {
                    let key = k.as_ref().map(|k| &k.0);
                    let at = base.partition_point(|m| keys.cached(self, d, *m, dj).as_ref().map(|k| &k.0) <= key);
                    base.insert(at, p);
                    if let Some((_, j)) = k {
                        self.best.insert(p, j);
                    }
                }
                base
            };
            let gi = big.unwrap_or_else(|| match self.free.pop() {
                Some(gi) => gi,
                None => {
                    self.groups.push(Vec::new());
                    self.roots.push((Ref::none(), false));
                    self.groups.len() - 1
                }
            });
            for p in &members {
                self.group.insert(*p, gi);
            }
            self.groups[gi] = members;
            self.refresh_group_roots(d, gi);
        }
        // (parts keyed on the way, the base's hub included: next time one key)
        for (p, k) in keys.parts {
            if let Some((_, j)) = k {
                self.best.insert(p, j);
            }
        }
    }

    /// RUSTUDIO_GRAPH_CHECK: differences from a full build (empty = same).
    fn diff(&self, other: &Graph) -> Vec<String> {
        let mut out = Vec::new();
        let norm = |g: &Graph| {
            let mut v: Vec<(Vec<Ref>, bool)> = g
                .groups
                .iter()
                .zip(&g.roots)
                .filter(|(m, _)| !m.is_empty())
                .map(|(m, r)| {
                    let mut ms = m.clone();
                    ms.sort_by_key(|p| p.to_string());
                    (ms, r.1)
                })
                .collect();
            v.sort_by_key(|(m, _)| m[0].to_string());
            v
        };
        if norm(self) != norm(other) {
            out.push("assemblies differ".into());
        }
        let sorted = |m: &HashMap<Ref, Vec<Ref>>| {
            let mut v: Vec<(Ref, Vec<Ref>)> = m.iter().map(|(k, v)| {
                let mut v = v.clone();
                v.sort_by_key(|r| r.to_string());
                (*k, v)
            }).collect();
            v.sort_by_key(|x| x.0.to_string());
            v
        };
        for (gi, members) in self.groups.iter().enumerate() {
            if members.is_empty() != self.free.contains(&gi)
                || members.iter().any(|p| self.group.get(p) != Some(&gi))
            {
                out.push(format!("inconsistent assembly slot {gi}"));
            }
        }
        if self.group.len() != self.groups.iter().map(Vec::len).sum::<usize>() {
            out.push("assembly member index differs".into());
        }
        // Under Roblox's >20-child swap-remove, DFS child order can reorder
        // ties between equal-priority rigid joints; check key set & validity.
        if self.best.len() != other.best.len()
            || self.best.iter().any(|(p, j)| {
                !other.best.contains_key(p)
                    || !other.joints.get(p).is_some_and(|js| js.contains(j))
            })
        {
            out.push("first rigid joint differs".into());
        }
        if sorted(&self.joints) != sorted(&other.joints) {
            out.push("joints differ".into());
        }
        if sorted(&self.rigid) != sorted(&other.rigid) {
            out.push("rigid differs".into());
        }
        if sorted(&self.att) != sorted(&other.att) {
            out.push("attachments differ".into());
        }
        out
    }
}

fn joint_class(class: &str) -> bool {
    (doc::is_a(class, "JointInstance") && class != "VelocityMotor")
        || class == "WeldConstraint"
        || (doc::is_a(class, "Constraint") && class != "NoCollisionConstraint")
}

/// Runs `f` on the joint graph of `d`, kept current from the document's
/// change journal (built in full only the first time, or when the journal
/// can't say what changed).
pub fn with_graph<R>(d: &Document, f: impl FnOnce(&Graph) -> R) -> R {
    GRAPHS.with(|gs| {
        let mut gs = gs.borrow_mut();
        let marks = d.graph_marks();
        let i = match gs.iter().position(|(id, _)| *id == d.id) {
            Some(i) => {
                match &marks {
                    doc::Marks::All => gs[i].1 = build(d),
                    doc::Marks::Some(m) if m.is_empty() => {}
                    doc::Marks::Some(m) => {
                        gs[i].1.update(d, m);
                        if graph_check() {
                            let full = build(d);
                            let diff = gs[i].1.diff(&full);
                            if !diff.is_empty() {
                                eprintln!("GRAPH_CHECK mismatch after {} marks: {}", m.len(), diff.join("\n"));
                            }
                        }
                    }
                }
                i
            }
            None => {
                if gs.len() >= 16 {
                    gs.remove(0);
                }
                gs.push((d.id, build(d)));
                gs.len() - 1
            }
        };
        f(&gs[i].1)
    })
}

/// RUSTUDIO_GRAPH_CHECK=1: compare every incremental update with a full build.
fn graph_check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_GRAPH_CHECK").is_some())
}

impl Graph {
    /// The parts rigidly joined with `r` (itself included).
    pub fn assembly(&self, r: Ref) -> Vec<Ref> {
        match self.group.get(&r) {
            Some(gi) => self.groups[*gi].clone(),
            None => vec![r],
        }
    }
    pub(crate) fn ungrounded_assemblies(&self) -> impl Iterator<Item = &[Ref]> {
        self.groups
            .iter()
            .zip(&self.roots)
            .filter(|(members, (_, grounded))| !grounded && members.len() > 1)
            .map(|(members, _)| members.as_slice())
    }

    pub fn root(&self, d: &Document, r: Ref) -> Ref {
        if anchored(d, r) {
            return r;
        }
        if let Some(&claimed) = self.claimed_roots.get(&r) {
            return claimed;
        }
        self.group.get(&r).map(|gi| self.roots[*gi].0).unwrap_or(r)
    }

    /// Active linking joints touching `part` as `(joint, other, rank, stamp)`.
    fn linking_entries(&self, part: Ref) -> Vec<(Ref, Ref, u8, u64)> {
        let mut out = Vec::new();
        for &j in self.joints.get(&part).into_iter().flatten() {
            let Some(rec) = self.recs.get(&j) else { continue };
            let Some((a, b)) = rec.link else { continue };
            let other = if a == part { b } else if b == part { a } else { continue };
            let stamp = self.joint_stamp.get(&j).copied().unwrap_or(0);
            out.push((j, other, rec.rank, stamp));
        }
        out
    }

    /// Spanning tree over `lists` rooted at `root` (adapted from
    /// roblox-engine-emulator src/world/parts.rs::assembly_tree).
    fn assembly_tree(
        &self,
        d: &Document,
        lists: &HashMap<Ref, Vec<(Ref, Ref, u8, u64)>>,
        root: Ref,
    ) -> (HashMap<Ref, Vec<(u64, Ref)>>, HashSet<Ref>) {
        let parts: Vec<Ref> = lists.keys().copied().collect();
        let place: HashMap<Ref, usize> = parts.iter().enumerate().map(|(i, &p)| (p, i)).collect();
        let ranks: Vec<(bool, bool, i32, f32, u64)> = parts
            .iter()
            .map(|&p| {
                let k = part_root_key(d, p, &self.part_stamp);
                (anchored(d, p), k.0, k.1, k.2, k.3)
            })
            .collect();
        let better = |a: &(bool, bool, i32, f32, u64), b: &(bool, bool, i32, f32, u64)| {
            (a.0, a.1, a.2)
                .cmp(&(b.0, b.1, b.2))
                .then_with(|| a.3.total_cmp(&b.3))
                .then_with(|| a.4.cmp(&b.4))
        };
        let mut edges: Vec<(Ref, u8, u64, usize, usize, usize)> = Vec::new();
        let mut taken: HashSet<Ref> = HashSet::new();
        for (&p, entries) in lists {
            let here = place[&p];
            for &(j, other, rank, stamp) in entries {
                let Some(&there) = place.get(&other) else { continue };
                if taken.insert(j) {
                    let best = if better(&ranks[here], &ranks[there]).is_ge() { here } else { there };
                    edges.push((j, rank, stamp, here, there, best));
                }
            }
        }
        edges.sort_by(|a, b| {
            a.1.cmp(&b.1)
                .then_with(|| better(&ranks[b.5], &ranks[a.5]))
                .then_with(|| b.2.cmp(&a.2))
        });
        let mut parent: Vec<usize> = (0..parts.len()).collect();
        fn find(parent: &mut [usize], mut at: usize) -> usize {
            while parent[at] != at {
                parent[at] = parent[parent[at]];
                at = parent[at];
            }
            at
        }
        let mut adj: HashMap<Ref, Vec<(u64, Ref)>> = HashMap::new();
        let mut tree_edges: HashSet<Ref> = HashSet::new();
        for (j, _, stamp, a, b, _) in edges {
            let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
            if ra == rb {
                continue;
            }
            parent[ra] = rb;
            tree_edges.insert(j);
            adj.entry(parts[a]).or_default().push((stamp, parts[b]));
            adj.entry(parts[b]).or_default().push((stamp, parts[a]));
        }
        let mut children: HashMap<Ref, Vec<(u64, Ref)>> = HashMap::new();
        let mut seen: HashSet<Ref> = HashSet::new();
        seen.insert(root);
        let mut queue = vec![root];
        while let Some(at) = queue.pop() {
            for &(stamp, next) in adj.get(&at).map(Vec::as_slice).unwrap_or_default() {
                if seen.insert(next) {
                    children.entry(at).or_default().push((stamp, next));
                    queue.push(next);
                }
            }
        }
        for list in children.values_mut() {
            list.sort_by(|a, b| b.0.cmp(&a.0));
        }
        (children, tree_edges)
    }

    /// `BasePart:GetConnectedParts(recursive)` matching Roblox's stack/tree walk
    /// (adapted from roblox-engine-emulator src/world/parts.rs).
    pub fn connected_parts(&self, d: &Document, part: Ref, recursive: bool) -> Vec<Ref> {
        if world_root_of(d, part).is_none() {
            return if recursive { Vec::new() } else { vec![part] };
        }
        if !recursive {
            let mut found = vec![part];
            for (_, other, _, _) in self.linking_entries(part) {
                if !found.contains(&other) {
                    found.push(other);
                }
            }
            return found;
        }
        let mut lists: HashMap<Ref, Vec<(Ref, Ref, u8, u64)>> = HashMap::new();
        let mut order = vec![part];
        let mut idx = 0;
        while idx < order.len() {
            let at = order[idx];
            let entries = self.linking_entries(at);
            for &(_, other, _, _) in &entries {
                if !lists.contains_key(&other) && !order.contains(&other) {
                    order.push(other);
                }
            }
            lists.insert(at, entries);
            idx += 1;
        }
        if order.iter().any(|&p| anchored(d, p)) {
            let mut found = vec![part];
            let mut seen: HashSet<Ref> = HashSet::new();
            seen.insert(part);
            let mut stack = vec![part];
            while let Some(at) = stack.pop() {
                for &(_, other, _, _) in lists.get(&at).map(Vec::as_slice).unwrap_or_default() {
                    if seen.insert(other) {
                        found.push(other);
                        stack.push(other);
                    }
                }
            }
            return found;
        }
        let root = self.root(d, part);
        let (children, _) = self.assembly_tree(d, &lists, root);
        let mut found = Vec::new();
        let mut stack = vec![root];
        while let Some(at) = stack.pop() {
            found.push(at);
            for &(_, child) in children.get(&at).map(Vec::as_slice).unwrap_or_default().iter().rev() {
                stack.push(child);
            }
        }
        found
    }

    /// Whether a rigid joint/constraint is an active spanning-tree edge
    /// (adapted from roblox-engine-emulator src/world/parts.rs::active).
    pub fn is_rigid_active(&self, d: &Document, joint: Ref) -> bool {
        let Some(rec) = self.recs.get(&joint) else { return false };
        let Some((a, b)) = rec.edge else { return false };
        if anchored(d, a) && anchored(d, b) {
            return false;
        }
        let root = self.root(d, a);
        if self.root(d, b) != root {
            return false;
        }
        let members = self.assembly(a);
        let inside: HashSet<Ref> = members.iter().copied().filter(|&p| self.root(d, p) == root || p == root).collect();
        let mut lists: HashMap<Ref, Vec<(Ref, Ref, u8, u64)>> = HashMap::new();
        for &p in &inside {
            let entries = self
                .linking_entries(p)
                .into_iter()
                .filter(|&(_, other, _, _)| inside.contains(&other))
                .collect();
            lists.insert(p, entries);
        }
        let (_, tree_edges) = self.assembly_tree(d, &lists, root);
        tree_edges.contains(&joint)
    }
    pub fn grounded(&self, d: &Document, r: Ref) -> bool {
        anchored(d, r) || self.group.get(&r).is_some_and(|gi| self.roots[*gi].1)
    }
    pub fn joints_of(&self, r: Ref) -> Vec<Ref> {
        self.joints.get(&r).cloned().unwrap_or_default()
    }
    pub fn has_joints(&self, r: Ref) -> bool {
        self.joints.contains_key(&r)
    }

    /// The other parts a script's CFrame write on `r` carries along: `r`'s
    /// assembly as Studio 0.748 keeps it during Play (measured with
    /// execute_luau on a client, tools/parity_probe/assembly_move):
    /// enabled rigid joints under Workspace join parts, a joint between
    /// two Anchored parts does not (each Anchored part roots its own
    /// assembly), and moving a non-root part moves the Anchored root too.
    /// An unanchored part joined to two Anchored parts stays with the other
    /// one, so a group holding a second Anchored part carries nothing.
    pub fn carried_by_move(&self, d: &Document, r: Ref) -> Vec<Ref> {
        if !self.rigid.contains_key(&r) {
            return Vec::new();
        }
        let mut seen: rustc_hash::FxHashSet<Ref> = Default::default();
        seen.insert(r);
        let mut queue = vec![r];
        let mut out = Vec::new();
        let mut anchors = usize::from(anchored(d, r));
        while let Some(p) = queue.pop() {
            let pa = anchored(d, p);
            for &q in self.rigid.get(&p).map(Vec::as_slice).unwrap_or(&[]) {
                if seen.contains(&q) {
                    continue;
                }
                let qa = anchored(d, q);
                if pa && qa {
                    continue;
                }
                seen.insert(q);
                if qa {
                    anchors += 1;
                    if anchors > 1 {
                        return Vec::new();
                    }
                }
                out.push(q);
                queue.push(q);
            }
        }
        out
    }
}

/// Offset-bearing rigid joints whose pose changes synchronously on property edits.
pub(crate) fn poses_immediately(class: &str) -> bool {
    rigid_joint(class) && (doc::is_a(class, "JointInstance") || class == "RigidConstraint")
}

#[derive(Clone, Copy)]
enum JointPoseEdit {
    Activate,
    C0(Xform),
    C1(Xform),
}

/// Pose the affected side of an assembly, keeping the root fixed. A newly
/// active joint supplies its stored rest offset. An offset edit replaces just
/// that factor in the current pose, preserving the motor's last stepped pose.
///
/// `arrived`: the parts of a replicated subtree entering the Workspace
/// (`EnterPose::Replicated`). The sender posed them already; what may still
/// move is the new parts against the client's own (its character a hand
/// holds an accessory to). The walk then starts at the assembly's parts
/// that were there before (`arrival_seeds`) and goes through the arrived
/// ones only: a welded map streaming in walked the whole map for every
/// piece (test `chained_welded_map_poses_only_the_arriving_pieces`).
fn joint_pose_moves(
    d: &Document,
    g: &Graph,
    edits: &HashMap<Ref, JointPoseEdit>,
    arrived: Option<&HashSet<Ref>>,
) -> Vec<(Ref, Xform)> {
    let mut posed = HashSet::new();
    let mut writes = Vec::new();
    for joint in edits.keys() {
        let Some((a, b)) = g.recs.get(joint).and_then(|rec| rec.edge) else { continue };
        if posed.contains(&a) || posed.contains(&b) || anchored(d, a) && anchored(d, b) {
            continue;
        }
        if let Some(t) = arrived {
            if let Some(seeds) = arrival_seeds(d, g, edits, t, a) {
                pose_walk(d, g, edits, seeds, arrived, &mut posed, &mut writes);
            } else if !g.grounded(d, a) {
                // Replication already delivers server-posed CFrames for every
                // part; grounded (anchored) assemblies don't move locally on
                // the client, so avoid walking and re-sorting huge welded maps
                // when an arriving part is anchored or has multiple boundaries.
                let roots = vec![g.root(d, a)];
                pose_walk(d, g, edits, roots, None, &mut posed, &mut writes);
            }
            continue;
        }
        // The sender already posed what it replicated: when the arriving
        // side's CFrame is where its joint puts it, no part has to move.
        // Several boundaries used to force a root walk over the whole
        // assembly for every streamed piece (a welded map loaded
        // quadratically), though the common case is exactly this no-op.
        if let Some(t) = arrived {
            if arrival_pose_matches(d, g, *joint, &edits[joint], t) {
                continue;
            }
        }
        let members = g.assembly(a);
        let mut roots: Vec<_> = members.iter().copied().filter(|p| anchored(d, *p)).collect();
        if roots.is_empty() {
            roots.push(g.root(d, a));
        } else if roots.len() > 1 {
            let mut at = ChildPositions::default();
            roots.sort_by_cached_key(|p| std::cmp::Reverse(bfs_key(d, *p, &mut at)));
        }
        pose_walk(d, g, edits, roots, None, &mut posed, &mut writes);
    }
    writes
}

/// A single existing boundary part can carry the new parts using its
/// client pose. Several boundaries mean a piece welded into the map on
/// more than one side; the sender posed it, so no seed (and no walk). A
/// new root still needs the ordinary root walk.
fn arrival_seeds(
    d: &Document,
    g: &Graph,
    edits: &HashMap<Ref, JointPoseEdit>,
    arrived: &HashSet<Ref>,
    a: Ref,
) -> Option<Vec<Ref>> {
    let gi = *g.group.get(&a)?;
    let (root, _) = g.roots[gi];
    if arrived.contains(&root) {
        return None;
    }
    // The incoming subtree can include a weld between two old parts.
    // Those edits require the normal pose walk through the assembly.
    if edits.keys().any(|joint| {
        g.recs.get(joint).and_then(|rec| rec.edge).is_some_and(|(p0, p1)| {
            g.group.get(&p0) == Some(&gi) && !arrived.contains(&p0) && !arrived.contains(&p1)
        })
    }) {
        return None;
    }
    let mut boundary = None;
    for &part in arrived.iter().filter(|p| g.group.get(*p) == Some(&gi)) {
        if anchored(d, part) {
            return None;
        }
        for &neighbor in g.rigid.get(&part).into_iter().flatten() {
            if !arrived.contains(&neighbor) {
                if boundary.is_some_and(|previous| previous != neighbor) {
                    // Welded into the map on several sides: a streamed
                    // piece. Every side was posed by the sender, so the
                    // replicated CFrames are the answer; walking the whole
                    // assembly per piece was quadratic (a 4,500-part
                    // welded place walked 8M parts in one Play frame).
                    // The character case (a hand's accessory) has one
                    // boundary.
                    return Some(Vec::new());
                }
                boundary = Some(neighbor);
            }
        }
    }
    boundary.map(|part| vec![part])
}

/// Whether a replicated joint's arriving side already sits where the joint
/// puts it (the sender posed it): activating the joint would then move
/// nothing, so the assembly walk can be skipped. Both sides old keep the
/// ordinary root walk's precedence; both arrived need no old part.
fn arrival_pose_matches(
    d: &Document,
    g: &Graph,
    joint: Ref,
    edit: &JointPoseEdit,
    arrived: &HashSet<Ref>,
) -> bool {
    use rustudio_core::body::joint_frames;
    let Some((p0, p1)) = g.recs.get(&joint).and_then(|rec| rec.edge) else { return false };
    let (arrived0, arrived1) = (arrived.contains(&p0), arrived.contains(&p1));
    if arrived0 == arrived1 {
        return arrived0;
    }
    if !matches!(edit, JointPoseEdit::Activate) {
        return false;
    }
    let (parent, child, forward) = if arrived0 { (p1, p0, false) } else { (p0, p1, true) };
    let (Some(parent_frame), Some(child_frame), Some((_, _, c0, c1))) = (
        xf(d, parent, "CFrame"),
        xf(d, child, "CFrame"),
        joint_frames(d, joint),
    ) else {
        return false;
    };
    let offset = cf_mul(&c0, &cf_inv(&c1));
    let expected = if forward {
        cf_mul(&parent_frame, &offset)
    } else {
        cf_mul(&parent_frame, &cf_inv(&offset))
    };
    pose_close(expected, child_frame)
}

/// A millimetre and a milliradian: server and client hold the same f32
/// CFrames, so a posed joint reconstructs the child within rounding.
fn pose_close(a: Xform, b: Xform) -> bool {
    const EPS2: f32 = 1e-6;
    if (a.pos - b.pos).length_squared() > EPS2 {
        return false;
    }
    (0..3).all(|i| (a.rot.col(i) - b.rot.col(i)).length_squared() <= EPS2)
}

/// Breadth-first from `starts` (held where they are) along the rigid
/// joints, posing each part from the one it was reached by; with `only`,
/// into those parts alone (the rest keep their poses).
fn pose_walk(
    d: &Document,
    g: &Graph,
    edits: &HashMap<Ref, JointPoseEdit>,
    starts: Vec<Ref>,
    only: Option<&HashSet<Ref>>,
    posed: &mut HashSet<Ref>,
    writes: &mut Vec<(Ref, Xform)>,
) {
    use rustudio_core::body::joint_frames;
    let mut queue = VecDeque::new();
    for root in starts {
        posed.insert(root);
        if let Some(frame) = xf(d, root, "CFrame") {
            queue.push_back((root, frame, frame));
        }
    }
    let mut walked = 0u64;
    while let Some((part, before, after)) = queue.pop_front() {
        let Some(joints) = g.joints.get(&part) else { continue };
        for j in joints {
            let Some((p0, p1)) = g.recs.get(j).and_then(|rec| rec.edge) else { continue };
            let forward = part == p0;
            let child = if forward { p1 } else { p0 };
            if only.is_some_and(|t| !t.contains(&child)) {
                continue;
            }
            // A leaf (no other rigid joint) carried unchanged by an
            // unedited joint is neither written nor walked on from: a
            // weld into a map of thousands welded to one base walked
            // every one of them per piece.
            if before == after
                && !edits.contains_key(j)
                && g.rigid.get(&child).is_some_and(|n| n.len() == 1)
            {
                continue;
            }
            if !posed.insert(child) {
                continue;
            }
            let Some(child_before) = xf(d, child, "CFrame") else { continue };
            let mut child_after = child_before;
            if let Some((edit, (_, _, c0, c1))) = edits.get(j).zip(joint_frames(d, *j)) {
                let (a, b) = if forward { (before, child_before) } else { (child_before, before) };
                let relative = |a: Xform, b: Xform| Xform {
                    pos: a.rot.transpose() * (b.pos - a.pos),
                    rot: a.rot.transpose() * b.rot,
                };
                // Only Motor / Motor6D carry a stepped Transform / CurrentAngle between
                // C0 and C1; rigid Weld / Snap / Glue joints always satisfy Part1 = Part0 * C0 * C1^-1.
                let is_motor = d.class_of(*j).is_some_and(|c| matches!(c.as_str(), "Motor" | "Motor6D"));
                let offset = match edit {
                    JointPoseEdit::Activate => cf_mul(&c0, &cf_inv(&c1)),
                    JointPoseEdit::C0(old) if is_motor => cf_mul(&cf_mul(&c0, &cf_inv(old)), &relative(a, b)),
                    JointPoseEdit::C1(old) if is_motor => cf_mul(&relative(a, b), &cf_mul(old, &cf_inv(&c1))),
                    JointPoseEdit::C0(_) | JointPoseEdit::C1(_) => cf_mul(&c0, &cf_inv(&c1)),
                };
                child_after = cf_mul(&after, &if forward { offset } else { cf_inv(&offset) });
            } else if before != after {
                child_after = Xform {
                    pos: after.apply(before.rot.transpose() * (child_before.pos - before.pos)),
                    rot: after.rot * before.rot.transpose() * child_before.rot,
                };
            }
            if child_before != child_after {
                child_after = child_after.orthonormalized();
                writes.push((child, child_after));
            }
            queue.push_back((child, child_before, child_after));
            walked += 1;
        }
    }
    rustudio_core::bench::add("count: jp_walked", walked as f64, 1);
}

pub(crate) fn joint_property_moves(
    d: &Document,
    r: Ref,
    name: &str,
    old: Option<&Variant>,
) -> Vec<(Ref, Xform)> {
    joint_property_moves_opts(d, r, name, old, None)
}

pub(crate) fn joint_property_moves_opts(
    d: &Document,
    r: Ref,
    name: &str,
    old: Option<&Variant>,
    arrived_part: Option<Ref>,
) -> Vec<(Ref, Xform)> {
    if !in_workspace(d, r) || name == "Anchored" && anchored(d, r) {
        return Vec::new();
    }
    // Fast-path before updating the joint graph: when a single joint property
    // changes (e.g. pending replication refs resolving Part0/Part1 on static
    // welded map geometry), skip `with_graph` whenever the joint cannot pose
    // anything (disabled, incomplete, outside Workspace, or both parts Anchored).
    if name != "Anchored" {
        if !rustudio_core::body::joint_enabled(d, r) {
            return Vec::new();
        }
        let Some((a, b)) = rustudio_core::body::joint_parts(d, r) else {
            return Vec::new();
        };
        if a == b
            || !is_part(d, a)
            || !is_part(d, b)
            || (anchored(d, a) && anchored(d, b))
            || !in_workspace(d, a)
            || !in_workspace(d, b)
        {
            return Vec::new();
        }
    }
    with_graph(d, |g| {
        let edits = if name == "Anchored" {
            if !g.grounded(d, r) {
                return Vec::new();
            }
            let Some(joints) = g.joints.get(&r) else { return Vec::new() };
            joints.iter().filter(|j| d.class_of(**j).is_some_and(|c| poses_immediately(c.as_str())))
                .map(|j| (*j, JointPoseEdit::Activate)).collect()
        } else {
            let edit = match (name, old) {
                ("C0", Some(Variant::CFrame(old))) => JointPoseEdit::C0(Xform::from_cframe(old)),
                ("C1", Some(Variant::CFrame(old))) => JointPoseEdit::C1(Xform::from_cframe(old)),
                _ => JointPoseEdit::Activate,
            };
            HashMap::from([(r, edit)])
        };
        let arrived: Option<HashSet<Ref>> = arrived_part.map(|p| HashSet::from([p]));
        joint_pose_moves(d, g, &edits, arrived.as_ref())
    })
}

/// Poses assemblies connected by any active `RigidConstraint` referencing `att`
/// after `att.CFrame` changes.
pub(crate) fn attachment_rigid_moves(d: &Document, att: Ref) -> Vec<(Ref, Xform)> {
    if !in_workspace(d, att) {
        return Vec::new();
    }
    with_graph(d, |g| {
        let Some(constraints) = g.att.get(&att) else {
            return Vec::new();
        };
        let edits: HashMap<Ref, JointPoseEdit> = constraints
            .iter()
            .copied()
            .filter(|j| {
                d.class_of(*j).is_some_and(|c| c == "RigidConstraint")
                    && rustudio_core::body::joint_enabled(d, *j)
            })
            .map(|j| (j, JointPoseEdit::Activate))
            .collect();
        if edits.is_empty() {
            return Vec::new();
        }
        joint_pose_moves(d, g, &edits, None)
    })
}

/// How a subtree entering the Workspace is posed by its joints.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EnterPose {
    /// A script's or the engine's parenting: the assembly is posed from its roots.
    Full,
    /// Replication brought it (already posed by the sender): only the new
    /// parts are posed, against the parts that were there (`joint_pose_moves`).
    Replicated,
}

/// Whether a joint in Workspace needs an immediate pose walk on replication:
/// false when either endpoint isn't in Workspace, both are anchored, or the
/// endpoints already satisfy `Part0.CFrame * C0 * C1⁻¹ == Part1.CFrame`
/// (`pose_close`). A map's welds streaming in after its parts, both of which
/// were already there and posed by the sender, would otherwise walk the
/// whole assembly (and force `Graph::sync`) on every arriving weld.
fn replicated_joint_needs_pose(d: &Document, j: Ref) -> bool {
    let Some((p0, p1, c0, c1)) = rustudio_core::body::joint_frames(d, j) else {
        return false;
    };
    if p0 == p1 || !in_workspace(d, p0) || !in_workspace(d, p1) {
        return false;
    }
    if anchored(d, p0) && anchored(d, p1) {
        return false;
    }
    let (Some(xf0), Some(xf1)) = (xf(d, p0, "CFrame"), xf(d, p1, "CFrame")) else {
        return false;
    };
    !pose_close(cf_mul(&cf_mul(&xf0, &c0), &cf_inv(&c1)), xf1)
}

pub(crate) fn entering_joint_moves(d: &Document, tree: &[Ref], how: EnterPose) -> Vec<(Ref, Xform)> {
    let mut has_part = false;
    let mut has_joint = false;
    let mut has_unsatisfied_joint = false;
    for &r in tree {
        let Some(class) = d.class_of(r) else { continue };
        if doc::is_a(&class, "BasePart") {
            has_part = true;
        } else if poses_immediately(class.as_str()) {
            has_joint = true;
            if how == EnterPose::Replicated && !has_unsatisfied_joint && replicated_joint_needs_pose(d, r) {
                has_unsatisfied_joint = true;
            }
        }
    }
    if !has_part && !has_joint {
        return Vec::new();
    }
    // Replicated joint-only arrivals (e.g. a map's Welds/Snaps streaming in
    // after its Parts) whose endpoints are already at their welded CFrames
    // cannot move anything; skip `with_graph` so the graph sync coalesces.
    if how == EnterPose::Replicated && !has_part && !has_unsatisfied_joint {
        return Vec::new();
    }
    with_graph(d, |g| {
        let mut joints = HashSet::new();
        for &r in tree {
            if g.recs.contains_key(&r) {
                joints.insert(r);
            }
            if let Some(incident) = g.joints.get(&r) {
                joints.extend(incident.iter().copied());
            }
        }
        let edits: HashMap<Ref, JointPoseEdit> = joints
            .into_iter()
            .filter(|j| d.class_of(*j).is_some_and(|c| poses_immediately(c.as_str())))
            .filter(|j| how != EnterPose::Replicated || replicated_joint_needs_pose(d, *j))
            .map(|j| (j, JointPoseEdit::Activate))
            .collect();
        if edits.is_empty() {
            return Vec::new();
        }
        let arrived: Option<HashSet<Ref>> = (how == EnterPose::Replicated).then(|| tree.iter().copied().collect());
        joint_pose_moves(d, g, &edits, arrived.as_ref())
    })
}

/// A part's effective mass (0 for a Massless part that isn't the root).
fn eff_mass(d: &Document, g: &Graph, r: Ref) -> f32 {
    if boolp(d, r, "Massless", false) && g.root(d, r) != r && !anchored(d, r) {
        return 0.0;
    }
    rustudio_physics::physics::part_mass(d, r).mass
}

/// Assembly mass, centre of mass (world) and world inertia about it.
pub fn assembly_mass(d: &Document, r: Ref) -> (f32, Vec3, Mat3) {
    with_graph(d, |g| {
        let parts = g.assembly(r);
        let root_ref = g.root(d, r);
        let root_pos = xf(d, root_ref, "CFrame").map(|x| x.pos).unwrap_or(Vec3::ZERO);
        let mut m = 0.0f32;
        let mut rel = Vec3::ZERO;
        let mut info = Vec::new();
        let mut masses = g.masses.borrow_mut();
        if masses.len() > 200_000 {
            masses.clear();
        }
        for p in &parts {
            let pm = match masses.get(p) {
                Some(pm) => *pm,
                None => {
                    let pm = rustudio_physics::physics::part_mass(d, *p);
                    // Worked out every time: a character's mesh Head (it
                    // weighs its mesh, which may still be loading) and an
                    // accessory's Handle (weightless while a Humanoid is
                    // beside the accessory).
                    let keep = d.dom.get_by_ref(*p).is_some_and(|i| {
                        i.name != "Head" && !d.class_of(i.parent()).is_some_and(|c| doc::is_a(c.as_str(), "Accoutrement"))
                    });
                    if keep {
                        masses.insert(*p, pm);
                    }
                    pm
                }
            };
            // (eff_mass with the part's own mass known)
            let em = if boolp(d, *p, "Massless", false) && g.root(d, *p) != *p && !anchored(d, *p) {
                0.0
            } else {
                pm.mass
            };
            let x = xf(d, *p, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
            let wc = x.apply(pm.com);
            m += em;
            rel += (wc - root_pos) * em;
            info.push((em, pm, x, wc));
        }
        let com = if m > 0.0 {
            root_pos + rel * (1.0 / m)
        } else {
            xf(d, r, "CFrame").map(|x| x.pos).unwrap_or(Vec3::ZERO)
        };
        let mut i = Mat3::ZERO;
        for (em, pm, x, wc) in info {
            if em <= 0.0 || pm.mass <= 0.0 {
                continue;
            }
            let k = em / pm.mass;
            let local = x.rot * Mat3::from_diagonal(pm.inertia * k) * x.rot.transpose();
            let o = wc - com;
            let shift = (Mat3::IDENTITY * o.length_squared()) - outer(o, o);
            i += local + shift * em;
        }
        (m, com, i)
    })
}

/// Assembly centre-of-mass offset from its root part's position, computed
/// directly in root-relative coordinates to avoid large-coordinate cancellation.
pub fn assembly_com_offset(d: &Document, r: Ref) -> Vec3 {
    with_graph(d, |g| {
        let parts = g.assembly(r);
        let root_ref = g.root(d, r);
        let root_pos = xf(d, root_ref, "CFrame").map(|x| x.pos).unwrap_or(Vec3::ZERO);
        let mut m = 0.0f32;
        let mut rel = Vec3::ZERO;
        let mut masses = g.masses.borrow_mut();
        for p in &parts {
            let pm = match masses.get(p) {
                Some(pm) => *pm,
                None => {
                    let pm = rustudio_physics::physics::part_mass(d, *p);
                    let keep = d.dom.get_by_ref(*p).is_some_and(|i| {
                        i.name != "Head" && !d.class_of(i.parent()).is_some_and(|c| doc::is_a(c.as_str(), "Accoutrement"))
                    });
                    if keep {
                        masses.insert(*p, pm);
                    }
                    pm
                }
            };
            let em = if boolp(d, *p, "Massless", false) && g.root(d, *p) != *p && !anchored(d, *p) {
                0.0
            } else {
                pm.mass
            };
            let x = xf(d, *p, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
            let wc = x.apply(pm.com);
            m += em;
            rel += (wc - root_pos) * em;
        }
        if m > 0.0 {
            rel * (1.0 / m)
        } else {
            Vec3::ZERO
        }
    })
}
fn outer(a: Vec3, b: Vec3) -> Mat3 {
    Mat3::from_cols(a * b.x, a * b.y, a * b.z)
}

// ------------------------------------------------------ network ownership

#[derive(Clone, Copy)]
struct Owner {
    player: Ref,
    auto: bool,
}

thread_local! {
    /// (document id, assembly root) → what SetNetworkOwner* last said.
    static OWNERS: RefCell<HashMap<(u64, Ref), Owner>> = RefCell::new(HashMap::new());
    /// (document id, model) → SetIdentityOrientation's rotation.
    static IDENTITY: RefCell<HashMap<(u64, Ref), Mat3>> = RefCell::new(HashMap::new());
}

/// The assembly roots a script gave to a player with SetNetworkOwner (the
/// client simulates them: physics_humanoid.rs `set_owned_movers`).
pub fn player_owned_roots(doc_id: u64) -> Vec<Ref> {
    OWNERS.with(|o| o.borrow().iter().filter(|((d, _), w)| *d == doc_id && !w.auto && w.player.is_some()).map(|((_, r), _)| *r).collect())
}

/// The assembly roots a script gave `player` (SetNetworkOwner(player)).
pub fn player_owned_roots_of(doc_id: u64, player: Ref) -> Vec<Ref> {
    OWNERS.with(|o| o.borrow().iter().filter(|((d, _), w)| *d == doc_id && !w.auto && w.player == player).map(|((_, r), _)| *r).collect())
}

/// The assembly roots a script kept on the server with SetNetworkOwner(nil).
pub fn server_owned_roots(doc_id: u64) -> Vec<Ref> {
    OWNERS.with(|o| o.borrow().iter().filter(|((d, _), w)| *d == doc_id && !w.auto && w.player.is_none()).map(|((_, r), _)| *r).collect())
}

/// Clears any explicit `SetNetworkOwner(player)` assignments and join timing
/// for a departing player so their assemblies fall back to Auto/Server.
pub fn clear_player_owners(doc_id: u64, player: Ref) {
    if player.is_none() {
        return;
    }
    OWNERS.with(|o| {
        o.borrow_mut()
            .retain(|(d, _), w| !(*d == doc_id && w.player == player));
    });
    JOINED.with(|j| {
        j.borrow_mut().remove(&(doc_id, player));
    });
}

const NO_WS: &str = "Can only call Network Ownership API on a part that is descendent of Workspace";
const NO_ANCHORED: &str =
    "Network Ownership API cannot be called on Anchored parts or parts welded to Anchored parts.";
const NO_SA_SET_OWNER: &str =
    "Can not call BasePart:SetNetworkOwner() when workspace.AuthorityMode = Enums.AuthorityMode.Server.";
const NO_SA_OWNERSHIP_API: &str =
    "Can not call Network Ownership API when workspace.AuthorityMode = Enums.AuthorityMode.Server.";

/// Studio's checks before any ownership call: Err(message).
fn ownership_check(d: &Document, r: Ref) -> Result<Ref, &'static str> {
    if !in_workspace(d, r) {
        return Err(NO_WS);
    }
    with_graph(d, |g| if g.grounded(d, r) { Err(NO_ANCHORED) } else { Ok(g.root(d, r)) })
}

thread_local! {
    /// (document id, player) → the run time it was first seen with a character.
    static JOINED: RefCell<HashMap<(u64, Ref), f64>> = RefCell::new(HashMap::new());
}

/// Automatic ownership (Studio, Play): each player simulates loose
/// assemblies within its SimulationRadius of its character, the closest
/// player winning; the radius grows from 0 after joining to
/// MaximumSimulationRadius (1000). Studio's growth adapts to the client's
/// connection (50 studs reached 16.7 s and 27.5 s after joining in two
/// runs, 100 at 30.8 s, 1000 by 152 s): rustudio grows it 4 studs/s.
fn auto_owner(w: &World, d: &Document, root: Ref) -> Option<Ref> {
    let at = xf(d, root, "CFrame")?.pos;
    let players = d.find_child(d.dom.root_ref(), "Players")?;
    let now = w.time;
    let mut best: Option<(f32, Ref)> = None;
    for p in d.dom.get_by_ref(players)?.children() {
        let Some(c) = refp(d, *p, "Character") else { continue };
        let Some(hrp) = d.dom.get_by_ref(c).and_then(|i| i.children().iter().copied().find(|k| d.dom.get_by_ref(*k).is_some_and(|x| x.name == "HumanoidRootPart"))) else { continue };
        let Some(hx) = xf(d, hrp, "CFrame") else { continue };
        let since = JOINED.with(|j| *j.borrow_mut().entry((d.id, *p)).or_insert(now));
        let radius = ((now - since) * 4.0).min(1000.0) as f32;
        let dist = (hx.pos - at).length();
        if dist <= radius && best.is_none_or(|b| dist < b.0) {
            best = Some((dist, *p));
        }
    }
    best.map(|b| b.1)
}

/// The player whose character holds `r`, if any.
fn character_owner(d: &Document, r: Ref) -> Option<Ref> {
    let players = d.find_child(d.dom.root_ref(), "Players")?;
    for p in d.dom.get_by_ref(players)?.children() {
        if let Some(c) = refp(d, *p, "Character") {
            if d.is_ancestor(c, r) {
                return Some(*p);
            }
        }
    }
    None
}

/// Whether `r` is in a character whose Humanoid is dead. Studio Play (probe
/// T14srv_parts, lane DEATH): GetNetworkOwner on the server is nil for every part
/// of the dead character from the frame its Humanoid dies there (the loose parts
/// are the server's; the client only shows the server's copy from then on).
fn in_dead_character(d: &Document, r: Ref) -> bool {
    let mut m = d.dom.get_by_ref(r).map(|i| i.parent()).unwrap_or_else(Ref::none);
    while let Some(i) = d.dom.get_by_ref(m) {
        if i.class == "Model" {
            let dead = i.children().iter().any(|h| {
                d.dom.get_by_ref(*h).is_some_and(|x| x.class == "Humanoid")
                    && matches!(d.prop(*h, "Health"), Some(Variant::Float32(x)) if x <= 0.0)
            });
            if dead {
                return true;
            }
        }
        m = i.parent();
    }
    false
}

// ------------------------------------------------------------------ hooks

pub fn call(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let part = doc::is_a(class, "BasePart");
    Some(match name {
        "GetMass" if part => {
            let m = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| eff_mass(d, g, this))
            };
            one(Value::Number(m as f64))
        }
        "AngularAccelerationToTorque" | "TorqueToAngularAcceleration" if part => {
            (|| {
                let cast_v3 = |idx: usize| -> mlua::Result<Vec3> {
                    let a = arg(args, idx);
                    if matches!(a, Value::Nil) {
                        return Err(missing(idx));
                    }
                    ud::<LVector3>(&a).map(|v| v.0).ok_or_else(|| {
                        rt_err(format!(
                            "Unable to cast {} to Vector3",
                            crate::runtime::ext::cast_type_name(&a)
                        ))
                    })
                };
                let v = cast_v3(1)?;
                let wv = match arg(args, 2) {
                    Value::Nil => Vec3::ZERO,
                    x => ud::<LVector3>(&x).map(|v| v.0).ok_or_else(|| {
                        rt_err(format!(
                            "Unable to cast {} to Vector3",
                            crate::runtime::ext::cast_type_name(&x)
                        ))
                    })?,
                };
                let (grounded, inertia) = {
                    let w = world(lua)?;
                    let d = w.d();
                    (with_graph(d, |g| g.grounded(d, this)), assembly_mass(d, this).2)
                };
                let gyro = wv.cross(inertia * wv);
                let out = if name == "AngularAccelerationToTorque" {
                    if grounded { Vec3::splat(f32::INFINITY) } else { inertia * v + gyro }
                } else if grounded {
                    Vec3::ZERO
                } else {
                    inertia.inverse() * (v - gyro)
                };
                one(vec3(lua, out)?)
            })()
        }
        "IsGrounded" if part => {
            let g = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| g.grounded(d, this))
            };
            one(Value::Boolean(g))
        }
        "GetRootPart" if part => {
            let r = {
                let w = world(lua).ok()?;
                let d = w.d();
                if world_root_of(d, this).is_none() {
                    Ref::none()
                } else {
                    with_graph(d, |g| g.root(d, this))
                }
            };
            inst_value(lua, r).and_then(one)
        }
        "GetConnectedParts" if part => {
            let recursive = match arg(args, 1) {
                Value::Nil => false,
                Value::Boolean(b) => b,
                Value::Number(n) => n != 0.0,
                Value::Integer(n) => n != 0,
                other => {
                    return Some(Err(rt_err(format!(
                        "Unable to cast {} to bool",
                        crate::runtime::ext::cast_type_name(&other)
                    ))));
                }
            };
            let list_refs = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| g.connected_parts(d, this, recursive))
            };
            list(lua, list_refs).map(Value::Table).and_then(one)
        }
        "GetJoints" if part => {
            let js = {
                let w = world(lua).ok()?;
                let d = w.d();
                with_graph(d, |g| g.joints_of(this))
            };
            list(lua, js).map(Value::Table).and_then(one)
        }
        "ApplyImpulse" | "ApplyAngularImpulse" | "ApplyImpulseAtPosition" if part => {
            (|| {
                let j = vec3_arg(args, 1)?;
                let at = if name == "ApplyImpulseAtPosition" { Some(vec3_arg(args, 2)?) } else { None };
                let mut w = world(lua)?;
                let (m, com, inertia, grounded, root, doc_id) = {
                    let d = w.d();
                    let (m, com, i) = assembly_mass(d, this);
                    let (gr, root) = with_graph(d, |g| (g.grounded(d, this), g.root(d, this)));
                    (m, com, i, gr, root, d.id)
                };
                if grounded || m <= 0.0 {
                    return none();
                }
                let (lin, ang) = match (name, at) {
                    ("ApplyAngularImpulse", _) => (Vec3::ZERO, j),
                    (_, Some(p)) => (j, (p - com).cross(j)),
                    _ => (j, Vec3::ZERO),
                };
                if lin != Vec3::ZERO {
                    // Pending requests this frame stack, as impulses do.
                    let v = w
                        .velocity_requests
                        .iter()
                        .rev()
                        .find(|(r, _)| *r == root || *r == this)
                        .map(|(_, v)| *v)
                        .or_else(|| w.velocities.get(&this).copied())
                        .unwrap_or(Vec3::ZERO);
                    w.velocity_requests.push((this, v + lin / m));
                }
                if ang != Vec3::ZERO && inertia.determinant().abs() > 1e-12 {
                    rustudio_physics::physics::live::queue_spin(doc_id, this, inertia.inverse() * ang);
                }
                none()
            })()
        }
        "GetVelocityAtPosition" if part => {
            (|| {
                let a = arg(args, 1);
                if matches!(a, Value::Nil) {
                    return Err(missing(1));
                }
                let p = ud::<LVector3>(&a).map(|v| v.0).ok_or_else(|| {
                    rt_err(format!(
                        "Unable to cast {} to Vector3",
                        crate::runtime::ext::cast_type_name(&a)
                    ))
                })?;
                let w = world(lua)?;
                let d = w.d();
                let in_world = world_root_of(d, this).is_some();
                let root = if in_world { with_graph(d, |g| g.root(d, this)) } else { this };
                let v = w
                    .velocities
                    .get(&root)
                    .or_else(|| w.velocities.get(&this))
                    .copied()
                    .or_else(|| v3p(d, root, "AssemblyLinearVelocity"))
                    .or_else(|| v3p(d, root, "Velocity"))
                    .unwrap_or(Vec3::ZERO);
                let live_spin = rustudio_physics::physics::live::with_stats(d.id, |s| {
                    s.spin.get(&root).or_else(|| s.spin.get(&this)).copied()
                })
                .flatten()
                .filter(|&(w, _)| w != Vec3::ZERO);
                let out = if let Some((spin, com)) = live_spin {
                    v + spin.cross(p - com)
                } else {
                    let spin = v3p(d, root, "AssemblyAngularVelocity")
                        .or_else(|| v3p(d, root, "RotVelocity"))
                        .unwrap_or(Vec3::ZERO);
                    if spin != Vec3::ZERO {
                        let com = assembly_mass(d, this).1;
                        v + spin.cross(p - com)
                    } else {
                        v
                    }
                };
                one(vec3(lua, out)?)
            })()
        }
        "SetNetworkOwner" if part => {
            (|| {
                let who = match arg(args, 1) {
                    Value::Nil => Ref::none(),
                    v => opt_inst(&v).ok_or_else(|| rt_err("Unable to cast value to Object"))?,
                };
                let w = world(lua)?;
                let d = w.d();
                if !in_workspace(d, this) {
                    return Err(rt_err(NO_WS));
                }
                if w.side == Side::Client {
                    return Err(rt_err("Network Ownership API can only be called from the Server."));
                }
                if w.authority.server {
                    return Err(rt_err(NO_SA_SET_OWNER));
                }
                let root = ownership_check(d, this).map_err(rt_err)?;
                let player = if d.class_of(who).is_some_and(|c| c == "Player") { who } else { Ref::none() };
                OWNERS.with(|o| o.borrow_mut().insert((d.id, root), Owner { player, auto: false }));
                none()
            })()
        }
        "SetNetworkOwnershipAuto" if part => {
            (|| {
                let w = world(lua)?;
                let d = w.d();
                if !in_workspace(d, this) {
                    return Err(rt_err(NO_WS));
                }
                if w.side == Side::Client {
                    return Err(rt_err("Network Ownership API can only be called from the Server."));
                }
                if w.authority.server {
                    return Err(rt_err(NO_SA_OWNERSHIP_API));
                }
                let root = ownership_check(d, this).map_err(rt_err)?;
                OWNERS.with(|o| o.borrow_mut().insert((d.id, root), Owner { player: Ref::none(), auto: true }));
                none()
            })()
        }
        "GetNetworkOwner" | "GetNetworkOwnershipAuto" if part => {
            (|| {
                let (owner, doc_id, root, server_authority) = {
                    let w = world(lua)?;
                    let d = w.d();
                    if !in_workspace(d, this) {
                        return Err(rt_err(NO_WS));
                    }
                    if w.side == Side::Client {
                        return Err(rt_err("Network Ownership API can only be called from the Server."));
                    }
                    let root = ownership_check(d, this).map_err(rt_err)?;
                    let set = OWNERS.with(|o| o.borrow().get(&(d.id, root)).copied());
                    // Server Authority: the server owns everything (Studio 0.749,
                    // measured: nil and auto for the character and a car).
                    let set = if w.authority.server { None } else { set };
                    let owner = match set {
                        _ if w.authority.server => Ref::none(),
                        Some(o) if !o.auto => o.player,
                        _ if in_dead_character(d, this) => Ref::none(),
                        _ => character_owner(d, this)
                            .or_else(|| auto_owner(&w, d, root))
                            .unwrap_or_else(Ref::none),
                    };
                    (owner, d.id, root, w.authority.server)
                };
                if name == "GetNetworkOwner" {
                    inst_value(lua, owner).and_then(one)
                } else {
                    let auto = server_authority
                        || OWNERS.with(|o| o.borrow().get(&(doc_id, root)).is_none_or(|o| o.auto));
                    one(Value::Boolean(auto))
                }
            })()
        }
        "CanSetNetworkOwnership" if part => {
            let w = world(lua).ok()?;
            if !in_workspace(w.d(), this) {
                return Some(
                    lua.create_string(NO_WS)
                        .map(|s| MultiValue::from_iter([Value::Boolean(false), Value::String(s)])),
                );
            }
            if w.side == Side::Client {
                return Some(
                    lua.create_string("Network Ownership API can only be called from the Server.")
                        .map(|s| MultiValue::from_iter([Value::Boolean(false), Value::String(s)])),
                );
            }
            if w.authority.server {
                return Some(
                    lua.create_string(NO_SA_OWNERSHIP_API)
                        .map(|s| MultiValue::from_iter([Value::Boolean(false), Value::String(s)])),
                );
            }
            let r = match ownership_check(w.d(), this) {
                Ok(_) => Ok(MultiValue::from_iter([Value::Boolean(true), Value::Nil])),
                Err(m) => lua
                    .create_string(m)
                    .map(|s| MultiValue::from_iter([Value::Boolean(false), Value::String(s)])),
            };
            r
        }
        // A connection that Studio never calls back in a Run session
        // (collision summaries come from replicated client contacts).
        "BindToCollisionSummaries" if part => (|| {
            let f = match arg(args, 1) {
                Value::Function(f) => f,
                Value::Nil => return Err(missing(1)),
                _ => return Err(rt_err("Unable to cast value to function")),
            };
            let sig: mlua::Function = lua.globals().get("__rs_new_signal")?;
            let s: mlua::AnyUserData = sig.call((inst_value(lua, this)?, "__CollisionSummaries"))?;
            let connect: mlua::Function = lua.load("return function(s, f) return s:Connect(f) end").eval()?;
            let conn: Value = connect.call((s, f))?;
            one(conn)
        })(),

        // ------------------------------------------------------- Model
        "ScaleTo" if doc::is_a(class, "Model") => scale_to(lua, this, args),
        "GetScale" if doc::is_a(class, "Model") => {
            let s = world(lua).ok()?.d().prop(this, "Scale");
            one(Value::Number(rustudio_render::scene::f32_of(s).unwrap_or(1.0) as f64))
        }
        "SetIdentityOrientation" if doc::is_a(class, "Model") => (|| {
            let w = world(lua)?;
            let d = w.d();
            let rot = model_pivot(&w, this).rot;
            IDENTITY.with(|m| m.borrow_mut().insert((d.id, this), rot));
            none()
        })(),
        "ResetOrientationToIdentity" if doc::is_a(class, "Model") => (|| {
            let (id, p) = {
                let w = world(lua)?;
                let id = IDENTITY.with(|m| m.borrow().get(&(w.d().id, this)).copied());
                (id, model_pivot(&w, this))
            };
            if let Some(rot) = id {
                pivot_to(lua, this, Xform { pos: p.pos, rot })?;
            }
            none()
        })(),
        "AddPersistentPlayer" | "RemovePersistentPlayer" if doc::is_a(class, "Model") => (|| {
            let mut w = world(lua)?;
            let player = opt_inst(&arg(args, 1)).filter(|&p| w.d().class_of(p).is_some_and(|c| c == "Player"))
                .ok_or_else(|| rt_err("PersistentPerPlayer player not specified."))?;
            if w.side == Side::Client || !w.has_peer || !crate::replicate_streaming::enabled(w.d()) {
                return none();
            }
            let add = name == "AddPersistentPlayer";
            let players = w.persistent_players.entry(this).or_default();
            let changed = if add { players.insert(player) } else { players.remove(&player) };
            if changed {
                w.record(RepOp::Persistence(this, player, add));
            }
            none()
        })(),
        "GetPersistentPlayers" if doc::is_a(class, "Model") => (|| {
            let w = world(lua)?;
            let players = w.persistent_players.get(&this).into_iter().flatten()
                .filter(|&&p| w.d().class_of(p).is_some_and(|c| c == "Player"))
                .copied().collect::<Vec<_>>();
            drop(w);
            list(lua, players).map(Value::Table).and_then(one)
        })(),

        // --------------------------------------------- WorldRoot / Workspace
        "GetStreamingEnabled" if class == "Workspace" => {
            world(lua).and_then(|w| one(Value::Boolean(crate::replicate_streaming::enabled(w.d()))))
        }
        "ArePartsTouchingOthers" if doc::is_a(class, "WorldRoot") => touching_others(lua, this, args),
        "StepPhysics" if doc::is_a(class, "WorldRoot") => step_physics(lua, this, args),
        "IsRegion3Empty" | "IsRegion3EmptyWithIgnoreList" if doc::is_a(class, "WorldRoot") => (|| {
            let reg = match arg(args, 1) {
                Value::Nil => return Err(missing(1)),
                v => ud::<LRegion3>(&v).ok_or_else(|| rt_err("Unable to cast value to Region3"))?,
            };
            let ignore: HashSet<Ref> = match arg(args, 2) {
                Value::Table(t) => t.sequence_values::<Value>().flatten().filter_map(|v| opt_inst(&v)).collect(),
                v => opt_inst(&v).into_iter().collect(),
            };
            let empty = {
                let w = world(lua)?;
                let d = w.d();
                !parts_overlapping_box(d, this, reg.min, reg.max, &ignore)
            };
            one(Value::Boolean(empty))
        })(),
        "GetNumAwakeParts" if class == "Workspace" => {
            let n = world(lua)
                .ok()
                .and_then(|w| rustudio_physics::physics::live::with_stats(w.d().id, |s| s.awake_parts))
                .unwrap_or(0);
            one(Value::Number(n as f64))
        }
        // The environmental throttle's stepped share (rustudio-physics throttle.rs).
        "GetPhysicsThrottling" if class == "Workspace" => {
            let pct = world(lua)
                .ok()
                .and_then(|w| rustudio_physics::physics::live::with_stats(w.d().id, |s| s.throttle_pct))
                .flatten()
                .unwrap_or(100.0);
            one(Value::Number(pct))
        }
        "PGSIsEnabled" if class == "Workspace" => one(Value::Boolean(true)),
        "JoinToOutsiders" if class == "Workspace" => join_outsiders(lua, args),
        "UnjoinFromOutsiders" if class == "Workspace" => unjoin_outsiders(lua, args),
        _ => return None,
    })
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if doc::is_a(class, "BasePart") {
        return Ok(Some(match key {
            "Mass" => {
                let w = world(lua)?;
                let d = w.d();
                Value::Number(with_graph(d, |g| eff_mass(d, g, r)) as f64)
            }
            "AssemblyMass" => {
                let w = world(lua)?;
                let d = w.d();
                let m = if world_root_of(d, r).is_some() && with_graph(d, |g| g.grounded(d, r)) {
                    f64::INFINITY
                } else {
                    assembly_mass(d, r).0 as f64
                };
                Value::Number(m)
            }
            "AssemblyCenterOfMass" => {
                let c = assembly_mass(world(lua)?.d(), r).1;
                vec3(lua, c)?
            }
            "CenterOfMass" => {
                let w = world(lua)?;
                let d = w.d();
                let p = rustudio_physics::physics::part_mass(d, r);
                let x = xf(d, r, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                vec3(lua, x.apply(p.com))?
            }
            "AssemblyRootPart" => {
                let root = {
                    let w = world(lua)?;
                    let d = w.d();
                    if world_root_of(d, r).is_none() {
                        Ref::none()
                    } else {
                        with_graph(d, |g| g.root(d, r))
                    }
                };
                inst_value(lua, root)?
            }
            "AssemblyLinearVelocity" => {
                let w = world(lua)?;
                let d = w.d();
                let in_world = world_root_of(d, r).is_some();
                let root = if in_world { with_graph(d, |g| g.root(d, r)) } else { r };
                // If physics updated `w.velocities` past the DOM snapshot, read that live velocity.
                let dom_com = v3p(d, root, "AssemblyLinearVelocity");
                let live_v = w.velocities.get(&root).copied();
                let phys_moved = matches!((live_v, dom_com), (Some(lv), Some(dc)) if lv != dc)
                    || (live_v.is_some() && dom_com.is_none());
                // Otherwise compute from root-position velocity & spin (adapted from roblox-engine-emulator world/gravity.rs).
                let v = if phys_moved {
                    live_v.unwrap_or(Vec3::ZERO)
                } else if let Some(at_root) = v3p(d, root, "Velocity") {
                    if in_world {
                        let spin = v3p(d, root, "RotVelocity")
                            .or_else(|| v3p(d, root, "AssemblyAngularVelocity"))
                            .unwrap_or(Vec3::ZERO);
                        if spin != Vec3::ZERO {
                            let offset = assembly_com_offset(d, r);
                            at_root + spin.cross(offset)
                        } else {
                            at_root
                        }
                    } else {
                        at_root
                    }
                } else {
                    live_v
                        .or_else(|| w.velocities.get(&r).copied())
                        .or(dom_com)
                        .unwrap_or(Vec3::ZERO)
                };
                vec3(lua, v)?
            }
            "Velocity" => {
                let w = world(lua)?;
                let d = w.d();
                let in_world = world_root_of(d, r).is_some();
                let root = if in_world { with_graph(d, |g| g.root(d, r)) } else { r };
                let live_spin = rustudio_physics::physics::live::with_stats(d.id, |s| {
                    s.spin.get(&root).or_else(|| s.spin.get(&r)).copied()
                })
                .flatten()
                .filter(|&(w, _)| w != Vec3::ZERO);
                let live_v = w.velocities.get(&root).or_else(|| w.velocities.get(&r)).copied();
                let dom_com = v3p(d, root, "AssemblyLinearVelocity");
                let v = if let Some((omega, com)) = live_spin {
                    let v_com = live_v.or(dom_com).unwrap_or(Vec3::ZERO);
                    let pos = xf(d, r, "CFrame").map_or(com, |x| x.pos);
                    v_com + omega.cross(pos - com)
                } else if let Some(v) = live_v.filter(|v| Some(*v) != dom_com) {
                    // Physics advanced beyond the property snapshot. With no
                    // live spin the point and center-of-mass velocities agree.
                    v
                } else if let Some(at_root) = v3p(d, root, "Velocity") {
                    if in_world && root != r {
                        let spin = v3p(d, root, "RotVelocity")
                            .or_else(|| v3p(d, root, "AssemblyAngularVelocity"))
                            .unwrap_or(Vec3::ZERO);
                        if spin != Vec3::ZERO {
                            let root_pos = xf(d, root, "CFrame").map_or(Vec3::ZERO, |x| x.pos);
                            let pos = xf(d, r, "CFrame").map_or(root_pos, |x| x.pos);
                            at_root + spin.cross(pos - root_pos)
                        } else {
                            at_root
                        }
                    } else {
                        at_root
                    }
                } else {
                    w.velocities
                        .get(&root)
                        .or_else(|| w.velocities.get(&r))
                        .copied()
                        .or_else(|| v3p(d, root, "AssemblyLinearVelocity"))
                        .unwrap_or(Vec3::ZERO)
                };
                vec3(lua, v)?
            }
            "AssemblyAngularVelocity" | "RotVelocity" => {
                let w = world(lua)?;
                let d = w.d();
                let root = if world_root_of(d, r).is_some() {
                    with_graph(d, |g| g.root(d, r))
                } else {
                    r
                };
                let s = rustudio_physics::physics::live::with_stats(d.id, |st| {
                    st.spin.get(&root).or_else(|| st.spin.get(&r)).map(|x| x.0)
                })
                .flatten()
                .filter(|&w| w != Vec3::ZERO)
                .or_else(|| v3p(d, root, "AssemblyAngularVelocity"))
                .or_else(|| v3p(d, root, "RotVelocity"))
                .unwrap_or(Vec3::ZERO);
                vec3(lua, s)?
            }
            "CurrentPhysicalProperties" => {
                let p = rustudio_physics::physics::phys_props(world(lua)?.d(), r);
                Value::UserData(lua.create_userdata(LPhysicalProperties(p))?)
            }
            "Elasticity" => Value::Number(rustudio_physics::physics::phys_props(world(lua)?.d(), r).elasticity as f64),
            "Friction" => Value::Number(rustudio_physics::physics::phys_props(world(lua)?.d(), r).friction as f64),
            "SpecificGravity" => Value::Number(rustudio_physics::physics::phys_props(world(lua)?.d(), r).density as f64),
            // The server simulates everything in Studio: no replicated age.
            "ReceiveAge" => Value::Number(0.0),
            "ResizeIncrement" => Value::Number(if class == "TrussPart" { 2.0 } else { 1.0 }),
            "ResizeableFaces" => Value::UserData(lua.create_userdata(LFaces(0b11_1111))?),
            _ => return Ok(None),
        }));
    }
    if class == "Workspace" {
        return Ok(Some(match key {
            // Always on (the property is deprecated; plugins alone may write it).
            "FilteringEnabled" => Value::Boolean(true),
            "InsertPoint" => vec3(lua, v3p(world(lua)?.d(), r, "InsertPoint").unwrap_or(Vec3::ZERO))?,
            "InterpolationThrottling" => enum_item(lua, "InterpolationThrottlingMode", "Default")?,
            "ReplicationFrequency" | "ReplicationThroughput" => {
                let v = rustudio_render::scene::enum_u32(world(lua)?.d().prop(r, key)).unwrap_or(0);
                match LEnumItem::from_value("ReplicationMode", v) {
                    Some(e) => enum_value(lua, e)?,
                    None => enum_item(lua, "ReplicationMode", "Automatic")?,
                }
            }
            "SignalBehavior" => return child_or_not_member(lua, r, class, key),
            _ => return Ok(None),
        }));
    }
    // NotScriptable in Studio: a child of that name answers (e.g. Moon
    // Animator's `RotationalAxises.Origin`), else reading fails as not a member.
    if doc::is_a(class, "PVInstance") && matches!(key, "Origin" | "Pivot Offset") {
        return child_or_not_member(lua, r, class, key);
    }
    Ok(None)
}

fn child_or_not_member(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    let child = {
        let w = world(lua)?;
        let d = w.d();
        d.dom.get_by_ref(r).and_then(|i| {
            i.children()
                .iter()
                .copied()
                .find(|c| d.dom.get_by_ref(*c).is_some_and(|ci| ci.name == key))
        })
    };
    match child {
        Some(c) => Ok(Some(inst_value(lua, c)?)),
        None => Err(not_member(lua, r, class, key)?),
    }
}

fn not_member(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<mlua::Error> {
    let full = world(lua)?.full_name(r);
    Ok(rt_err(format!("{key} is not a valid member of {class} \"{full}\"")))
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    match (class, key) {
        ("Workspace", "InsertPoint") => {
            let v = ud::<LVector3>(value).ok_or_else(|| rt_err(format!(
                "Unable to assign property InsertPoint. Vector3 expected, got {}",
                value.type_name()
            )))?;
            store_prop(lua, r, "InsertPoint", Variant::Vector3(rbx_dom_weak::types::Vector3::new(v.0.x, v.0.y, v.0.z)))?;
            Ok(true)
        }
        ("Workspace", "ReplicationFrequency" | "ReplicationThroughput") => {
            let v = enum_of(value, "ReplicationMode").ok_or_else(|| {
                rt_err(format!("Unable to assign property {key}. EnumItem expected, got {}", value.type_name()))
            })?;
            store_prop(lua, r, key, Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v)))?;
            Ok(true)
        }
        _ if doc::is_a(class, "PVInstance") && matches!(key, "Origin" | "Pivot Offset") => {
            Err(not_member(lua, r, class, key)?)
        }
        ("TrussPart", "Size") => {
            // Adapted from roblox-engine-emulator (lua/instance.rs truss_size):
            // a TrussPart keeps 2 studs on two axes and up to 512 on one axis.
            if let Some(v) = ud::<LVector3>(value) {
                let raw = [v.0.x, v.0.y, v.0.z];
                if raw.iter().all(|c| c.is_finite()) {
                    let mut kept = [2.0f32; 3];
                    let other = (0..3).filter(|&a| raw[a] != 2.0).count();
                    if other == 1 {
                        let a = (0..3).find(|&a| raw[a] != 2.0).unwrap_or(0);
                        kept[a] = raw[a].clamp(0.001, 512.0);
                    } else if other > 1 {
                        let a = (0..3).fold(0, |best, i| if raw[i] > raw[best] { i } else { best });
                        kept[a] = raw[a].clamp(2.0, 512.0);
                    }
                    let v3 = Variant::Vector3(rbx_dom_weak::types::Vector3::new(kept[0], kept[1], kept[2]));
                    store_prop(lua, r, "Size", v3)?;
                    return Ok(true);
                }
            }
            Ok(false)
        }
        // The simulation takes the new spin; the property is stored as
        // well (falls through: an anchored part's spin moves what touches it).
        _ if doc::is_a(class, "BasePart") && class != "Terrain" && matches!(key, "AssemblyLinearVelocity" | "Velocity") => {
            let Some(v) = ud::<LVector3>(value) else {
                return Ok(false);
            };
            // Adapted from `roblox-engine-emulator` (`src/world/gravity.rs::assign` / `write_motion`):
            // AssemblyLinearVelocity sets CoM velocity keeping spin; Velocity sets root velocity keeping spin.
            let (root, parts, at_root, spin, v_com, root_pos) = {
                let mut w = world(lua)?;
                let (root, parts, at_root, spin, v_com, root_pos) = {
                    let d = w.d();
                    let in_world = world_root_of(d, r).is_some();
                    let (root, parts) = if in_world {
                        with_graph(d, |g| (g.root(d, r), g.assembly(r)))
                    } else {
                        (r, vec![r])
                    };
                    let spin = v3p(d, r, "AssemblyAngularVelocity")
                        .or_else(|| v3p(d, root, "AssemblyAngularVelocity"))
                        .or_else(|| v3p(d, root, "RotVelocity"))
                        .unwrap_or(Vec3::ZERO);
                    let offset = if in_world && spin != Vec3::ZERO {
                        assembly_com_offset(d, r)
                    } else {
                        Vec3::ZERO
                    };
                    let at_root = if key == "Velocity" { v.0 } else { v.0 - spin.cross(offset) };
                    let v_com = at_root + spin.cross(offset);
                    let root_pos = xf(d, root, "CFrame").map_or(Vec3::ZERO, |x| x.pos);
                    (root, parts, at_root, spin, v_com, root_pos)
                };
                w.velocities.insert(root, v_com);
                if root != r {
                    w.velocities.insert(r, v_com);
                }
                w.velocity_requests.push((root, v_com));
                (root, parts, at_root, spin, v_com, root_pos)
            };
            let dv_com = Variant::Vector3(rbx_dom_weak::types::Vector3::new(v_com.x, v_com.y, v_com.z));
            let dv_spin = Variant::Vector3(rbx_dom_weak::types::Vector3::new(spin.x, spin.y, spin.z));
            for &p in &parts {
                let own = if p == root || spin == Vec3::ZERO {
                    at_root
                } else {
                    let pos = world(lua)?.d().prop(p, "CFrame").and_then(|v| match v {
                        Variant::CFrame(c) => Some(Vec3::new(c.position.x, c.position.y, c.position.z)),
                        _ => None,
                    }).unwrap_or(root_pos);
                    at_root + spin.cross(pos - root_pos)
                };
                let dv_own = Variant::Vector3(rbx_dom_weak::types::Vector3::new(own.x, own.y, own.z));
                if p == root || p == r {
                    store_prop(lua, p, "Velocity", dv_own)?;
                    store_prop(lua, p, "AssemblyLinearVelocity", dv_com.clone())?;
                } else {
                    let mut w = world(lua)?;
                    if let Some(i) = w.dm().dom.get_by_ref_mut(p) {
                        i.properties.insert(rbx_dom_weak::ustr("Velocity"), dv_own);
                        i.properties.insert(rbx_dom_weak::ustr("AssemblyLinearVelocity"), dv_com.clone());
                        i.properties.insert(rbx_dom_weak::ustr("AssemblyAngularVelocity"), dv_spin.clone());
                        i.properties.insert(rbx_dom_weak::ustr("RotVelocity"), dv_spin.clone());
                    }
                }
            }
            Ok(true)
        }
        _ if doc::is_a(class, "BasePart") && class != "Terrain" && matches!(key, "AssemblyAngularVelocity" | "RotVelocity") => {
            let Some(v) = ud::<LVector3>(value) else {
                return Ok(false);
            };
            let (id, root, parts, at_root, v_com, root_pos) = {
                let mut w = world(lua)?;
                let (id, root, parts, at_root, v_com, root_pos) = {
                    let d = w.d();
                    let in_world = world_root_of(d, r).is_some();
                    let (root, parts) = if in_world {
                        with_graph(d, |g| (g.root(d, r), g.assembly(r)))
                    } else {
                        (r, vec![r])
                    };
                    let prev_root_v = v3p(d, root, "Velocity")
                        .or_else(|| w.velocities.get(&root).copied())
                        .unwrap_or(Vec3::ZERO);
                    let prev_spin = v3p(d, r, "RotVelocity")
                        .or_else(|| v3p(d, root, "RotVelocity"))
                        .or_else(|| v3p(d, root, "AssemblyAngularVelocity"))
                        .unwrap_or(Vec3::ZERO);
                    let offset = if in_world && (prev_spin != Vec3::ZERO || v.0 != Vec3::ZERO) {
                        assembly_com_offset(d, r)
                    } else {
                        Vec3::ZERO
                    };
                    let at_root = if key == "RotVelocity" {
                        prev_root_v
                    } else {
                        prev_root_v + (prev_spin - v.0).cross(offset)
                    };
                    let v_com = at_root + v.0.cross(offset);
                    let root_pos = xf(d, root, "CFrame").map_or(Vec3::ZERO, |x| x.pos);
                    (d.id, root, parts, at_root, v_com, root_pos)
                };
                w.velocities.insert(root, v_com);
                w.velocity_requests.push((root, v_com));
                (id, root, parts, at_root, v_com, root_pos)
            };
            rustudio_physics::physics::live::queue_spin_set(id, root, v.0);
            let dv_spin = Variant::Vector3(rbx_dom_weak::types::Vector3::new(v.0.x, v.0.y, v.0.z));
            let dv_com = Variant::Vector3(rbx_dom_weak::types::Vector3::new(v_com.x, v_com.y, v_com.z));
            for &p in &parts {
                let own = if p == root || v.0 == Vec3::ZERO {
                    at_root
                } else {
                    let pos = world(lua)?.d().prop(p, "CFrame").and_then(|val| match val {
                        Variant::CFrame(c) => Some(Vec3::new(c.position.x, c.position.y, c.position.z)),
                        _ => None,
                    }).unwrap_or(root_pos);
                    at_root + v.0.cross(pos - root_pos)
                };
                let dv_own = Variant::Vector3(rbx_dom_weak::types::Vector3::new(own.x, own.y, own.z));
                if p == root || p == r {
                    store_prop(lua, p, "Velocity", dv_own)?;
                    store_prop(lua, p, "AssemblyLinearVelocity", dv_com.clone())?;
                    store_prop(lua, p, "RotVelocity", dv_spin.clone())?;
                    store_prop(lua, p, "AssemblyAngularVelocity", dv_spin.clone())?;
                } else {
                    let mut w = world(lua)?;
                    if let Some(i) = w.dm().dom.get_by_ref_mut(p) {
                        i.properties.insert(rbx_dom_weak::ustr("Velocity"), dv_own);
                        i.properties.insert(rbx_dom_weak::ustr("AssemblyLinearVelocity"), dv_com.clone());
                        i.properties.insert(rbx_dom_weak::ustr("RotVelocity"), dv_spin.clone());
                        i.properties.insert(rbx_dom_weak::ustr("AssemblyAngularVelocity"), dv_spin.clone());
                    }
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

// ------------------------------------------------------------------ Model

/// Model:ScaleTo(s): parts' sizes and offsets from the pivot, attachments,
/// joint offsets and the rest scaled by s / GetScale() (Studio: s must be
/// positive; NaN warns and is ignored).
fn scale_to(lua: &Lua, model: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let s = num_arg(args, 1).ok_or_else(|| missing(1))? as f32;
    if s.is_nan() {
        world(lua)?.output.push((
            rustudio_core::log::Level::Warn,
            "Ignoring ScaleTo(NaN) call, check your code for divide by zero errors".into(),
        ));
        return none();
    }
    if s <= 0.0 {
        return Err(rt_err("Only positive non-zero scale values are allowed."));
    }
    let (writes, old) = {
        let w = world(lua)?;
        let d = w.d();
        let old = rustudio_render::scene::f32_of(d.prop(model, "Scale")).unwrap_or(1.0);
        let k = s / old;
        let pivot = model_pivot(&w, model);
        let mut writes: Vec<(Ref, &'static str, Variant)> = Vec::new();
        let scale_xf = |x: Xform| Xform { pos: x.pos * k, rot: x.rot };
        let v3 = |v: Vec3| Variant::Vector3(rbx_dom_weak::types::Vector3::new(v.x, v.y, v.z));
        for inst in d.dom.descendants_of(model) {
            let r = inst.referent();
            let c = inst.class.as_str();
            if doc::is_a(c, "BasePart") {
                if let (Some(x), Some(size)) = (xf(d, r, "CFrame"), v3p(d, r, "Size")) {
                    let pos = pivot.pos + (x.pos - pivot.pos) * k;
                    writes.push((r, "Size", v3((size * k).clamp(Vec3::splat(0.001), Vec3::splat(2048.0)))));
                    writes.push((r, "CFrame", Variant::CFrame(Xform { pos, rot: x.rot }.to_cframe())));
                }
            } else if c == "Attachment" || c == "Bone" {
                if let Some(x) = xf(d, r, "CFrame") {
                    writes.push((r, "CFrame", Variant::CFrame(scale_xf(x).to_cframe())));
                }
            } else if doc::is_a(c, "JointInstance") {
                for key in ["C0", "C1"] {
                    if let Some(x) = xf(d, r, key) {
                        writes.push((r, key, Variant::CFrame(scale_xf(x).to_cframe())));
                    }
                }
            } else if c == "SpecialMesh" {
                if let Some(v) = v3p(d, r, "Scale") {
                    writes.push((r, "Scale", v3(v * k)));
                }
                if let Some(v) = v3p(d, r, "Offset") {
                    writes.push((r, "Offset", v3(v * k)));
                }
            } else {
                let lengths: &[&'static str] = match c {
                    "RopeConstraint" => &["Length", "Thickness"],
                    "RodConstraint" => &["Length", "Thickness"],
                    "SpringConstraint" => &["FreeLength", "MinLength", "MaxLength", "Radius", "Thickness"],
                    "PrismaticConstraint" | "CylindricalConstraint" => &["LowerLimit", "UpperLimit", "Size"],
                    "Humanoid" => &["HipHeight"],
                    "Beam" => &["Width0", "Width1", "CurveSize0", "CurveSize1"],
                    "PointLight" | "SpotLight" | "SurfaceLight" => &["Range"],
                    _ => &[],
                };
                for key in lengths {
                    if let Some(f) = rustudio_render::scene::f32_of(d.prop(r, key)) {
                        writes.push((r, key, Variant::Float32(f * k)));
                    }
                }
            }
        }
        (writes, old)
    };
    for (r, key, v) in writes {
        store_prop(lua, r, key, v)?;
    }
    store_prop(lua, model, "Scale", Variant::Float32(s))?;
    let _ = old;
    none()
}

// -------------------------------------------------------------- WorldRoot

fn part_obb(d: &Document, r: Ref) -> Option<(Xform, Vec3)> {
    Some((xf(d, r, "CFrame")?, v3p(d, r, "Size")?))
}

/// Separating-axis test between two boxes, `pad` shrinking both (positive)
/// or growing them (negative).
fn obb_overlap(a: &(Xform, Vec3), b: &(Xform, Vec3), pad: f32) -> bool {
    let sa = (a.1 - Vec3::splat(pad * 2.0)).max(Vec3::ZERO);
    let sb = (b.1 - Vec3::splat(pad * 2.0)).max(Vec3::ZERO);
    rustudio_physics::query_shapes::obb_obb(&a.0, sa, &b.0, sb)
}

fn parts_overlapping_box(d: &Document, root: Ref, lo: Vec3, hi: Vec3, ignore: &HashSet<Ref>) -> bool {
    let probe = (Xform { pos: (lo + hi) * 0.5, rot: Mat3::IDENTITY }, (hi - lo).max(Vec3::ZERO));
    let mut stack: Vec<Ref> = d.dom.get_by_ref(root).map(|i| i.children().to_vec()).unwrap_or_default();
    while let Some(r) = stack.pop() {
        let Some(i) = d.dom.get_by_ref(r) else { continue };
        if i.class == "WorldModel" {
            continue;
        }
        if doc::is_a(&i.class, "BasePart")
            && i.class != "Terrain"
            && !ignore.iter().any(|g| *g == r || d.is_ancestor(*g, r))
            && part_obb(d, r).is_some_and(|b| obb_overlap(&probe, &b, 0.0))
        {
            return true;
        }
        stack.extend_from_slice(i.children());
    }
    false
}

/// WorldRoot:ArePartsTouchingOthers(parts, overlapIgnored = 0.000001):
/// whether any of `parts` overlaps a part that isn't in the list.
fn touching_others(lua: &Lua, root: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let t = match arg(args, 1) {
        Value::Table(t) => t,
        Value::Nil => return Err(missing(1)),
        _ => return Err(rt_err("Unable to cast value to Objects")),
    };
    let pad = num_arg(args, 2).unwrap_or(0.000001) as f32;
    let w = world(lua)?;
    let d = w.d();
    let mut set: Vec<Ref> = Vec::new();
    for v in t.sequence_values::<Value>() {
        let v = v?;
        let r = opt_inst(&v);
        match r.filter(|r| is_part(d, *r)) {
            Some(r) => set.push(r),
            None => {
                let what = r.and_then(|r| d.class_of(r)).map(|c| c.to_string()).unwrap_or_else(|| v.type_name().to_string());
                return Err(rt_err(format!(
                    "All objects passed to ArePartsTouchingOthers must be BaseParts, got a {what}."
                )));
            }
        }
    }
    let mut others: Vec<(Xform, Vec3)> = Vec::new();
    let mut stack: Vec<Ref> = d.dom.get_by_ref(root).map(|i| i.children().to_vec()).unwrap_or_default();
    while let Some(r) = stack.pop() {
        let Some(i) = d.dom.get_by_ref(r) else { continue };
        if i.class == "WorldModel" {
            continue;
        }
        if doc::is_a(&i.class, "BasePart") && i.class != "Terrain" && !set.contains(&r) {
            if let Some(obb) = part_obb(d, r) {
                others.push(obb);
            }
        }
        stack.extend_from_slice(i.children());
    }
    let hit = set.iter().filter_map(|r| part_obb(d, *r)).any(|a| others.iter().any(|b| obb_overlap(&a, b, pad)));
    one(Value::Boolean(hit))
}

/// WorldRoot:StepPhysics(dt, parts = {}): manually advances the physics
/// simulation on this WorldRoot (Workspace or WorldModel) by `dt` seconds.
/// When `parts` is non-empty, only assemblies containing a listed BasePart are
/// simulated and every other part in the WorldRoot is treated as anchored.
fn step_physics(lua: &Lua, root: Ref, args: &MultiValue) -> mlua::Result<MultiValue> {
    let dt = match arg(args, 1) {
        Value::Nil => return Err(missing(1)),
        _ => match num_arg(args, 1) {
            Some(n) => n as f32,
            None => return Err(rt_err("Unable to cast value to float")),
        },
    };
    if !dt.is_finite() || dt < 0.0 {
        return Err(rt_err("dt must be a positive number"));
    }
    let filter: Option<rustc_hash::FxHashSet<Ref>> = match arg(args, 2) {
        Value::Nil => None,
        Value::Table(t) => {
            let w = world(lua)?;
            let d = w.d();
            let mut any = false;
            let mut set: rustc_hash::FxHashSet<Ref> = Default::default();
            for v in t.sequence_values::<Value>() {
                let v = v?;
                let Some(r) = opt_inst(&v) else {
                    return Err(rt_err("Unable to cast value to Objects"));
                };
                any = true;
                if is_part(d, r) {
                    set.insert(r);
                }
            }
            any.then_some(set)
        }
        _ => return Err(rt_err("Unable to cast value to Objects")),
    };
    if dt == 0.0 {
        return none();
    }
    let mut w = world(lua)?;
    if w.d().dom.get_by_ref(root).is_none() {
        return none();
    }
    let groups = w.groups.clone();
    let mut phys = match w.step_physics.remove(&root) {
        Some(mut p) => {
            p.set_step_filter(w.d(), filter.clone());
            p
        }
        None => Box::new(rustudio_physics::physics::Physics::new_step_physics(
            w.dm(),
            root,
            groups,
            filter.clone(),
        )),
    };
    let res = (|| {
        phys.sync(w.dm());
        let reqs = std::mem::take(&mut w.velocity_requests);
        let (mine, other): (Vec<_>, Vec<_>) = {
            let d = w.d();
            reqs.into_iter().partition(|(r, _)| d.is_ancestor(root, *r))
        };
        w.velocity_requests = other;
        for (r, v) in mine {
            phys.set_velocity(r, v);
        }
        if let Some(ref parts) = filter {
            phys.wake_parts(parts.iter().copied());
        }
        let _ = phys.step_manual(w.dm(), dt);
        for (r, v) in phys.velocities() {
            w.velocities.insert(r, v);
        }
        none()
    })();
    w.step_physics.insert(root, phys);
    res
}

// --------------------------------------------------------------- Workspace

const JOINABLE: &[u32] = &[1, 2, 3, 4, 5, 6]; // Glue, Weld, Studs, Inlet, Universal, Hinge…

/// Surfaces of `a` and `b` that touch face to face: (face of a, face of b).
fn touching_faces(a: &(Xform, Vec3), b: &(Xform, Vec3)) -> Option<(usize, usize)> {
    let faces = |x: &(Xform, Vec3)| {
        let h = x.1 * 0.5;
        [
            (x.0.rot.x_axis, h.x),
            (x.0.rot.y_axis, h.y),
            (x.0.rot.z_axis, h.z),
            (-x.0.rot.x_axis, h.x),
            (-x.0.rot.y_axis, h.y),
            (-x.0.rot.z_axis, h.z),
        ]
    };
    let fa = faces(a);
    let fb = faces(b);
    for (i, (na, da)) in fa.iter().enumerate() {
        for (j, (nb, db)) in fb.iter().enumerate() {
            if na.dot(*nb) > -0.999 {
                continue;
            }
            let pa = a.0.pos + *na * *da;
            let pb = b.0.pos + *nb * *db;
            if (pb - pa).dot(*na).abs() > 0.01 {
                continue;
            }
            if obb_overlap(a, b, -0.01) {
                return Some((i, j));
            }
        }
    }
    None
}

/// Face index (0 +X, 1 +Y, 2 +Z, 3 −X, 4 −Y, 5 −Z) → its surface property.
fn surface_prop(i: usize) -> &'static str {
    ["RightSurface", "TopSurface", "BackSurface", "LeftSurface", "BottomSurface", "FrontSurface"][i]
}

/// The parts at or under `objs`.
fn parts_of(d: &Document, objs: &[Ref]) -> Vec<Ref> {
    let mut set: Vec<Ref> = Vec::new();
    for o in objs {
        if is_part(d, *o) && !set.contains(o) {
            set.push(*o);
        }
        for i in d.dom.descendants_of(*o) {
            if doc::is_a(&i.class, "BasePart") && !set.contains(&i.referent()) {
                set.push(i.referent());
            }
        }
    }
    set
}

/// Local `(u, v, n)` right-handed face basis for face index
/// `0=+X, 1=+Y, 2=+Z, 3=-X, 4=-Y, 5=-Z` (matches Studio Section 2 `C0`/`C1` frames).
fn face_local_basis(face: usize) -> (Vec3, Vec3, Vec3) {
    match face {
        0 => (Vec3::NEG_Z, Vec3::Y, Vec3::X),      // +X Right
        1 => (Vec3::NEG_X, Vec3::Z, Vec3::Y),      // +Y Top
        2 => (Vec3::X, Vec3::Y, Vec3::Z),          // +Z Back
        3 => (Vec3::Z, Vec3::Y, Vec3::NEG_X),      // -X Left
        4 => (Vec3::X, Vec3::Z, Vec3::NEG_Y),      // -Y Bottom
        _ => (Vec3::NEG_X, Vec3::Y, Vec3::NEG_Z),  // -Z Front
    }
}

/// Half-extents `(hu, hv, hn)` of box `size` along `(u, v, n)` of `face`.
fn face_half_extents(size: Vec3, face: usize) -> (f32, f32, f32) {
    let h = size * 0.5;
    match face {
        0 | 3 => (h.z, h.y, h.x),
        1 | 4 => (h.x, h.z, h.y),
        _ => (h.x, h.y, h.z),
    }
}

/// Computes Studio's exact contact joint `(C0, C1, half_u, half_v)` for `Part0`
/// (face `f0`) touching `Part1` (face `f1`).
fn contact_joint_frames(
    p0: &(Xform, Vec3),
    f0: usize,
    p1: &(Xform, Vec3),
    f1: usize,
) -> (Xform, Xform, f32, f32) {
    let (u0_l, v0_l, n0_l) = face_local_basis(f0);
    let (hu0, hv0, hn0) = face_half_extents(p0.1, f0);
    let (u1_l, v1_l, n1_l) = face_local_basis(f1);
    let (hu1, hv1, hn1) = face_half_extents(p1.1, f1);

    let rot_w = p0.0.rot * Mat3::from_cols(u0_l, v0_l, n0_l);
    let u_w = rot_w.x_axis;
    let v_w = rot_w.y_axis;
    let face0_center = p0.0.pos + (p0.0.rot * n0_l) * hn0;
    let face1_center = p1.0.pos + (p1.0.rot * n1_l) * hn1;

    let project_bounds = |center: Vec3, tu: Vec3, tv: Vec3, hu: f32, hv: f32| -> (f32, f32, f32, f32) {
        let mut u_min = f32::INFINITY;
        let mut u_max = f32::NEG_INFINITY;
        let mut v_min = f32::INFINITY;
        let mut v_max = f32::NEG_INFINITY;
        for su in [-1.0f32, 1.0] {
            for sv in [-1.0f32, 1.0] {
                let pt = center + tu * (su * hu) + tv * (sv * hv) - face0_center;
                let u = pt.dot(u_w);
                let v = pt.dot(v_w);
                u_min = u_min.min(u);
                u_max = u_max.max(u);
                v_min = v_min.min(v);
                v_max = v_max.max(v);
            }
        }
        (u_min, u_max, v_min, v_max)
    };

    let (u0_min, u0_max, v0_min, v0_max) =
        project_bounds(face0_center, p0.0.rot * u0_l, p0.0.rot * v0_l, hu0, hv0);
    let (u1_min, u1_max, v1_min, v1_max) =
        project_bounds(face1_center, p1.0.rot * u1_l, p1.0.rot * v1_l, hu1, hv1);

    let u_lo = u0_min.max(u1_min);
    let u_hi = u0_max.min(u1_max);
    let v_lo = v0_min.max(v1_min);
    let v_hi = v0_max.min(v1_max);
    let (center_u, half_u) = if u_hi >= u_lo {
        ((u_lo + u_hi) * 0.5, (u_hi - u_lo) * 0.5)
    } else {
        (0.0, 0.0)
    };
    let (center_v, half_v) = if v_hi >= v_lo {
        ((v_lo + v_hi) * 0.5, (v_hi - v_lo) * 0.5)
    } else {
        (0.0, 0.0)
    };

    let joint_w = Xform {
        pos: face0_center + u_w * center_u + v_w * center_v,
        rot: rot_w,
    };
    let c0 = mul(&p0.0.inverse(), &joint_w).orthonormalized();
    let c1 = mul(&p1.0.inverse(), &joint_w).orthonormalized();
    (c0, c1, half_u, half_v)
}

/// Studio's exact 10×10 `SurfaceType` matrix for `MakeJoints` (82 created, 18 empty).
/// Given target part `B` (`sb`) touching neighbor `A` (`sa`), returns
/// `(joint_class, p0_is_a)`.
fn surface_joint_spec(sb: u32, sa: u32) -> Option<(&'static str, bool)> {
    let rotating = |s: u32| match s {
        6 => Some("Rotate"),
        7 => Some("RotateV"),
        8 => Some("RotateP"),
        _ => None,
    };
    if let Some(cls) = rotating(sb) {
        return Some((cls, false));
    }
    if let Some(cls) = rotating(sa) {
        return Some((cls, true));
    }
    if sb == 2 || sa == 2 {
        return Some(("Weld", false));
    }
    if sb == 1 || sa == 1 {
        return Some(("Glue", false));
    }
    if matches!((sb, sa), (3, 4) | (4, 3) | (3, 5) | (5, 3) | (4, 5) | (5, 4) | (5, 5)) {
        return Some(("Snap", false));
    }
    None
}

/// Auto-creates explicit legacy surface joints (`Rotate` for `Hinge=6`, `RotateV`
/// for `Motor=7`, `RotateP` for `SteppingMotor=8`, `Weld` for `Weld=2`, `Glue`
/// for `Glue=1`) between touching unjoined `BasePart`s under `Workspace` when a
/// play session starts (matching Studio's legacy surface joint instantiation).
/// Intentionally skips default `Studs`/`Inlet`/`Universal` -> `Snap` welding so
/// stacked loose parts don't unexpectedly fuse to the Baseplate.
pub fn make_explicit_surface_joints_in_doc(d: &mut Document) {
    let Some(ws) = d.workspace() else { return };
    let is_explicit = |s: u32| matches!(s, 1 | 2 | 6 | 7 | 8);
    let mut all_parts: Vec<(Ref, (Xform, Vec3), Vec3, Vec3, [u32; 6], bool)> = Vec::new();
    let mut existing: HashSet<(Ref, Ref)> = HashSet::new();
    for inst in d.dom.descendants_of(ws) {
        let r = inst.referent();
        if doc::is_a(&inst.class, "BasePart") && inst.class != "Terrain" {
            let Some(obb) = part_obb(d, r) else { continue };
            let mut surfs = [0u32; 6];
            let mut has_explicit = false;
            for f in 0..6 {
                let s = rustudio_render::scene::enum_u32(d.prop(r, surface_prop(f))).unwrap_or(0);
                surfs[f] = s;
                if is_explicit(s) {
                    has_explicit = true;
                }
            }
            // Fast conservative world AABB for pair culling.
            let h = obb.1 * 0.5;
            let r_abs = obb.0.rot.abs();
            let ext = r_abs * h + Vec3::splat(0.1);
            all_parts.push((r, obb, obb.0.pos - ext, obb.0.pos + ext, surfs, has_explicit));
        } else if doc::is_a(&inst.class, "JointInstance") || inst.class == "WeldConstraint" {
            let p0 = match d.prop(r, "Part0") { Some(Variant::Ref(x)) if x.is_some() => Some(x), _ => None };
            let p1 = match d.prop(r, "Part1") { Some(Variant::Ref(x)) if x.is_some() => Some(x), _ => None };
            if let (Some(a), Some(b)) = (p0, p1) {
                existing.insert((a, b));
                existing.insert((b, a));
            }
        } else if doc::is_a(&inst.class, "Constraint") {
            let att_part = |name: &str| {
                let Variant::Ref(a) = d.prop(r, name)? else { return None };
                let p = d.dom.get_by_ref(a)?.parent();
                doc::is_a(&d.dom.get_by_ref(p)?.class, "BasePart").then_some(p)
            };
            if let (Some(a), Some(b)) = (att_part("Attachment0"), att_part("Attachment1")) {
                existing.insert((a, b));
                existing.insert((b, a));
            }
        }
    }
    let explicit_indices: Vec<usize> = all_parts
        .iter()
        .enumerate()
        .filter_map(|(idx, p)| p.5.then_some(idx))
        .collect();
    if explicit_indices.is_empty() {
        return;
    }
    let mut specs: Vec<(&'static str, Ref, Ref, Xform, Xform, f32, f32)> = Vec::new();
    let n = all_parts.len();
    for &i in &explicit_indices {
        let (b, ob, b_min, b_max, sb_arr, _) = &all_parts[i];
        for j in 0..n {
            if j == i {
                continue;
            }
            let (a, oa, a_min, a_max, sa_arr, a_exp) = &all_parts[j];
            if *a_exp && j < i {
                continue;
            }
            if b_max.x < a_min.x || a_max.x < b_min.x
                || b_max.y < a_min.y || a_max.y < b_min.y
                || b_max.z < a_min.z || a_max.z < b_min.z
            {
                continue;
            }
            if existing.contains(&(*b, *a)) {
                continue;
            }
            let Some((fb, fa)) = touching_faces(ob, oa) else { continue };
            let sb = sb_arr[fb];
            let sa = sa_arr[fa];
            if !is_explicit(sb) && !is_explicit(sa) {
                continue;
            }
            let Some((cls, p0_is_a)) = surface_joint_spec(sb, sa) else { continue };
            if cls == "Snap" {
                continue;
            }
            existing.insert((*b, *a));
            existing.insert((*a, *b));
            let (p0, p1, c0, c1, hu, hv) = if p0_is_a {
                let (c0, c1, hu, hv) = contact_joint_frames(oa, fa, ob, fb);
                (*a, *b, c0, c1, hu, hv)
            } else {
                let (c0, c1, hu, hv) = contact_joint_frames(ob, fb, oa, fa);
                (*b, *a, c0, c1, hu, hv)
            };
            specs.push((cls, p0, p1, c0, c1, hu, hv));
        }
    }
    for (cls, p0, p1, c0, c1, hu, hv) in specs {
        let mut ib = rbx_dom_weak::InstanceBuilder::new(cls)
            .with_name(cls)
            .with_property("Part0", Variant::Ref(p0))
            .with_property("Part1", Variant::Ref(p1))
            .with_property("C0", Variant::CFrame(c0.to_cframe()))
            .with_property("C1", Variant::CFrame(c1.to_cframe()));
        if cls == "Glue" {
            let v3 = |x: f32, y: f32| Variant::Vector3(rbx_dom_weak::types::Vector3::new(x, y, 0.0));
            ib = ib
                .with_property("F0", v3(-hu, -hv))
                .with_property("F1", v3(-hu, hv))
                .with_property("F2", v3(hu, hv))
                .with_property("F3", v3(hu, -hv));
        }
        d.dom.insert(p0, ib);
    }
}

/// `BasePart:MakeJoints()` / `Model:MakeJoints()`: creates surface joints for
/// touching coplanar faces using Studio's exact 10×10 `SurfaceType` matrix.
pub fn make_surface_joints(lua: &Lua, target: Ref) -> mlua::Result<()> {
    let specs: Vec<(&'static str, Ref, Ref, Xform, Xform, f32, f32)> = {
        let w = world(lua)?;
        let d = w.d();
        let Some(ws) = d.workspace() else { return Ok(()) };
        let targets: Vec<Ref> = parts_of(d, &[target])
            .into_iter()
            .filter(|r| d.is_ancestor(ws, *r) && d.class_of(*r).is_some_and(|c| c != "Terrain"))
            .collect();
        if targets.is_empty() {
            return Ok(());
        }
        let all_parts: Vec<Ref> = parts_of(d, &[ws])
            .into_iter()
            .filter(|r| d.class_of(*r).is_some_and(|c| c != "Terrain"))
            .collect();
        let mut seen: HashSet<(Ref, Ref)> = HashSet::new();
        let mut out = Vec::new();
        for &b in &targets {
            let Some(ob) = part_obb(d, b) else { continue };
            for &a in &all_parts {
                if a == b || seen.contains(&(b, a)) || seen.contains(&(a, b)) {
                    continue;
                }
                let Some(oa) = part_obb(d, a) else { continue };
                let Some((fb, fa)) = touching_faces(&ob, &oa) else { continue };
                let sb = rustudio_render::scene::enum_u32(d.prop(b, surface_prop(fb))).unwrap_or(0);
                let sa = rustudio_render::scene::enum_u32(d.prop(a, surface_prop(fa))).unwrap_or(0);
                let Some((cls, p0_is_a)) = surface_joint_spec(sb, sa) else { continue };
                seen.insert((b, a));
                let (p0, p1, c0, c1, hu, hv) = if p0_is_a {
                    let (c0, c1, hu, hv) = contact_joint_frames(&oa, fa, &ob, fb);
                    (a, b, c0, c1, hu, hv)
                } else {
                    let (c0, c1, hu, hv) = contact_joint_frames(&ob, fb, &oa, fa);
                    (b, a, c0, c1, hu, hv)
                };
                out.push((cls, p0, p1, c0, c1, hu, hv));
            }
        }
        out
    };
    for (cls, p0, p1, c0, c1, hu, hv) in specs {
        let j = crate::runtime::ext::create_any(lua, cls)?;
        store_prop(lua, j, "Part0", Variant::Ref(p0))?;
        store_prop(lua, j, "Part1", Variant::Ref(p1))?;
        store_prop(lua, j, "C0", Variant::CFrame(c0.to_cframe()))?;
        store_prop(lua, j, "C1", Variant::CFrame(c1.to_cframe()))?;
        if cls == "Glue" {
            let v3 = |x: f32, y: f32| Variant::Vector3(rbx_dom_weak::types::Vector3::new(x, y, 0.0));
            store_prop(lua, j, "F0", v3(-hu, -hv))?;
            store_prop(lua, j, "F1", v3(-hu, hv))?;
            store_prop(lua, j, "F2", v3(hu, hv))?;
            store_prop(lua, j, "F3", v3(hu, -hv))?;
        }
        set_parent(lua, j, p0)?;
    }
    Ok(())
}

/// Welds parts of `set` to the `others` whose faces they sit on (mode 0
/// All: any touching faces; 1 Surface: a joinable surface on either side).
/// Exact `Weld` C0/C1 frames for `Workspace:JoinToOutsiders` (adapted from
/// `roblox-engine-emulator` `src/world/faces.rs` `weld_c0` / `weld_c1`).
fn join_weld_frames(
    p0: &(Xform, Vec3),
    f0: usize,
    p1: &(Xform, Vec3),
) -> (rbx_dom_weak::types::CFrame, rbx_dom_weak::types::CFrame) {
    use rbx_dom_weak::types::{CFrame as DomCF, Matrix3 as DomM3, Vector3 as DomV3};
    let h = p0.1 * 0.5;
    let (c0_pos, c0_rows): ([f32; 3], [[f32; 3]; 3]) = match f0 {
        0 => ([h.x, 0.0, 0.0], [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [-1.0, -0.0, -0.0]]),
        3 => ([-h.x, 0.0, 0.0], [[-0.0, -0.0, -1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]]),
        1 => ([0.0, h.y, 0.0], [[-1.0, -0.0, -0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]]),
        4 => ([0.0, -h.y, 0.0], [[1.0, 0.0, 0.0], [-0.0, -0.0, -1.0], [0.0, 1.0, 0.0]]),
        2 => ([0.0, 0.0, h.z], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]),
        _ => ([0.0, 0.0, -h.z], [[-1.0, -0.0, -0.0], [0.0, 1.0, 0.0], [-0.0, -0.0, -1.0]]),
    };
    let to_rows = |m: Mat3| -> [[f32; 3]; 3] {
        [
            [m.x_axis.x, m.y_axis.x, m.z_axis.x],
            [m.x_axis.y, m.y_axis.y, m.z_axis.y],
            [m.x_axis.z, m.y_axis.z, m.z_axis.z],
        ]
    };
    let mat_vec = |r: &[[f32; 3]; 3], v: [f32; 3]| -> [f32; 3] {
        [
            r[0][0] * v[0] + r[0][1] * v[1] + r[0][2] * v[2],
            r[1][0] * v[0] + r[1][1] * v[1] + r[1][2] * v[2],
            r[2][0] * v[0] + r[2][1] * v[1] + r[2][2] * v[2],
        ]
    };
    let mat_mul = |a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]| -> [[f32; 3]; 3] {
        std::array::from_fn(|i| {
            std::array::from_fn(|j| a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j])
        })
    };
    let transpose = |a: &[[f32; 3]; 3]| -> [[f32; 3]; 3] {
        [[a[0][0], a[1][0], a[2][0]], [a[0][1], a[1][1], a[2][1]], [a[0][2], a[1][2], a[2][2]]]
    };
    let mul_cf = |a: ([f32; 3], [[f32; 3]; 3]), b: ([f32; 3], [[f32; 3]; 3])| {
        let rot = mat_vec(&a.1, b.0);
        ([rot[0] + a.0[0], rot[1] + a.0[1], rot[2] + a.0[2]], mat_mul(&a.1, &b.1))
    };
    let inv_cf = |a: ([f32; 3], [[f32; 3]; 3])| {
        let t = transpose(&a.1);
        let p = a.0;
        (
            std::array::from_fn(|i| 0.0 - ((t[i][0] * p[0] + t[i][1] * p[1]) + t[i][2] * p[2])),
            t,
        )
    };
    let p0_cf = ([p0.0.pos.x, p0.0.pos.y, p0.0.pos.z], to_rows(p0.0.rot));
    let p1_cf = ([p1.0.pos.x, p1.0.pos.y, p1.0.pos.z], to_rows(p1.0.rot));
    let c1 = mul_cf(inv_cf(p1_cf), mul_cf(p0_cf, (c0_pos, c0_rows)));
    let mk = |(pos, rows): ([f32; 3], [[f32; 3]; 3])| {
        DomCF::new(
            DomV3::new(pos[0], pos[1], pos[2]),
            DomM3::new(
                DomV3::new(rows[0][0], rows[0][1], rows[0][2]),
                DomV3::new(rows[1][0], rows[1][1], rows[1][2]),
                DomV3::new(rows[2][0], rows[2][1], rows[2][2]),
            ),
        )
    };
    (mk((c0_pos, c0_rows)), mk(c1))
}

/// Exact face-touching test for `Workspace:JoinToOutsiders` (adapted from
/// `roblox-engine-emulator` `src/world/faces.rs`).
mod join_faces {
    use rustudio_core::doc::Document;
    use rustudio_core::math::Xform;
    use rbx_dom_weak::types::Ref;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Shape {
        Block,
        Ball,
        Cylinder,
        Wedge,
        CornerWedge,
        Faceless,
    }

    #[derive(Clone, Copy)]
    pub struct Body {
        pub rot: [[f32; 3]; 3],
        pub pos: [f32; 3],
        pub half: [f32; 3],
        pub shape: Shape,
    }

    const SQUARE: &[[f32; 2]] = &[[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    const WEDGE_SIDE: &[[f32; 2]] = &[[-1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    const CORNER_X: &[[f32; 2]] = &[[-1.0, -1.0], [-1.0, 1.0], [1.0, -1.0]];
    const CORNER_Z: &[[f32; 2]] = &[[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0]];

    const ALIGNED: f32 = 0.01;
    const CLOSE: f32 = 0.01;
    const OVERLAP: f32 = 0.1 - 1e-7;

    pub fn shape_of(d: &Document, r: Ref) -> Shape {
        let Some(cls) = d.class_of(r) else { return Shape::Faceless };
        match cls.as_str() {
            "Terrain" => Shape::Faceless,
            "WedgePart" => Shape::Wedge,
            "CornerWedgePart" => Shape::CornerWedge,
            "Part" => match rustudio_render::scene::enum_u32(d.prop(r, "Shape")).unwrap_or(1) {
                0 => Shape::Ball,
                2 => Shape::Cylinder,
                3 => Shape::Wedge,
                4 => Shape::CornerWedge,
                _ => Shape::Block,
            },
            _ => Shape::Block,
        }
    }

    pub fn body_of(d: &Document, r: Ref, obb: &(Xform, glam::Vec3)) -> Body {
        let m = obb.0.rot;
        let rot = [
            [m.x_axis.x, m.y_axis.x, m.z_axis.x],
            [m.x_axis.y, m.y_axis.y, m.z_axis.y],
            [m.x_axis.z, m.y_axis.z, m.z_axis.z],
        ];
        Body {
            rot,
            pos: [obb.0.pos.x, obb.0.pos.y, obb.0.pos.z],
            half: [obb.1.x * 0.5, obb.1.y * 0.5, obb.1.z * 0.5],
            shape: shape_of(d, r),
        }
    }

    fn outline(shape: Shape, axis: usize, side: i8) -> Option<&'static [[f32; 2]]> {
        match (shape, axis, side) {
            (Shape::Block, _, _) => Some(SQUARE),
            (Shape::Cylinder, 0, _) => Some(SQUARE),
            (Shape::Wedge, 1, -1) | (Shape::Wedge, 2, 1) => Some(SQUARE),
            (Shape::Wedge, 0, _) => Some(WEDGE_SIDE),
            (Shape::CornerWedge, 1, -1) => Some(SQUARE),
            (Shape::CornerWedge, 0, 1) => Some(CORNER_X),
            (Shape::CornerWedge, 2, -1) => Some(CORNER_Z),
            _ => None,
        }
    }

    #[inline]
    fn col(r: &[[f32; 3]; 3], a: usize) -> [f32; 3] {
        [r[0][a], r[1][a], r[2][a]]
    }

    #[inline]
    fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
        (a[0] * b[0] + a[1] * b[1]) + a[2] * b[2]
    }

    fn to_world(b: &Body, l: [f32; 3]) -> [f32; 3] {
        [
            (b.rot[0][0] * l[0] + b.rot[0][1] * l[1]) + b.rot[0][2] * l[2] + b.pos[0],
            (b.rot[1][0] * l[0] + b.rot[1][1] * l[1]) + b.rot[1][2] * l[2] + b.pos[1],
            (b.rot[2][0] * l[0] + b.rot[2][1] * l[1]) + b.rot[2][2] * l[2] + b.pos[2],
        ]
    }

    fn face_centre(b: &Body, axis: usize, side: i8) -> [f32; 3] {
        let mut c = [0.0f32; 3];
        c[axis] = if side > 0 { b.half[axis] } else { -b.half[axis] };
        c
    }

    fn overlaps(first: &[[f32; 2]], second: &[[f32; 2]]) -> bool {
        for poly in [first, second] {
            for (idx, &[x0, y0]) in poly.iter().enumerate() {
                let [x1, y1] = poly[(idx + 1) % poly.len()];
                let (dx, dy) = (x1 - x0, y1 - y0);
                let axis = if dx == 0.0 {
                    [1.0, 0.0]
                } else if dy == 0.0 {
                    [0.0, 1.0]
                } else {
                    let len = (dx * dx + dy * dy).sqrt();
                    [dy / len, -dx / len]
                };
                let span = |pts: &[[f32; 2]]| {
                    pts.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &[x, y]| {
                        let v = if axis[1] == 0.0 {
                            x
                        } else if axis[0] == 0.0 {
                            y
                        } else {
                            x * axis[0] + y * axis[1]
                        };
                        (lo.min(v), hi.max(v))
                    })
                };
                let ((lo0, hi0), (lo1, hi1)) = (span(first), span(second));
                let depth = (hi0 - lo1).min(hi1 - lo0);
                if !(depth > OVERLAP) {
                    return false;
                }
            }
        }
        true
    }

    fn clip(subject: &[([f32; 2], f32)], window: &[[f32; 2]]) -> Vec<([f32; 2], f32)> {
        let n = window.len() as f32;
        let mid = window.iter().fold([0.0f32; 2], |s, p| [s[0] + p[0] / n, s[1] + p[1] / n]);
        let mut pts = subject.to_vec();
        for (idx, &start) in window.iter().enumerate() {
            let end = window[(idx + 1) % window.len()];
            let side = |p: [f32; 2]| (end[0] - start[0]) * (p[1] - start[1]) - (end[1] - start[1]) * (p[0] - start[0]);
            let inward = side(mid).signum();
            let inside = |p: [f32; 2]| side(p) * inward >= 0.0;
            let input = std::mem::take(&mut pts);
            for (at, &(p, h)) in input.iter().enumerate() {
                let (prev, ph) = input[(at + input.len() - 1) % input.len()];
                let cross = |(a, ha): ([f32; 2], f32), (b, hb): ([f32; 2], f32)| {
                    let (sa, sb) = (side(a), side(b));
                    let t = sa / (sa - sb);
                    ([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t], ha + (hb - ha) * t)
                };
                match (inside(p), inside(prev)) {
                    (true, true) => pts.push((p, h)),
                    (true, false) => {
                        pts.push(cross((prev, ph), (p, h)));
                        pts.push((p, h));
                    }
                    (false, true) => pts.push(cross((prev, ph), (p, h))),
                    (false, false) => {}
                }
            }
            if pts.is_empty() {
                break;
            }
        }
        pts
    }

    /// Returns `(face_idx_a, face_idx_b)` using `0=+X, 1=+Y, 2=+Z, 3=-X, 4=-Y, 5=-Z`.
    pub fn touching(listed: &Body, other: &Body) -> Option<(usize, usize)> {
        if matches!(listed.shape, Shape::Ball | Shape::Faceless)
            || matches!(other.shape, Shape::Ball | Shape::Faceless)
        {
            return None;
        }
        let mut matched = [(0usize, 1.0f32); 3];
        for (axis, slot) in matched.iter_mut().enumerate() {
            let mine = col(&listed.rot, axis);
            let dots = [0, 1, 2].map(|t| dot3(mine, col(&other.rot, t)));
            let theirs = (0..3).max_by(|&a, &b| dots[a].abs().total_cmp(&dots[b].abs()))?;
            let (b, c) = (dots[(theirs + 1) % 3], dots[(theirs + 2) % 3]);
            if !((b * b + c * c).sqrt() <= ALIGNED) {
                return None;
            }
            *slot = (theirs, dots[theirs].signum());
        }
        const FACES: [(usize, i8, usize); 6] = [
            (0, 1, 0), (1, 1, 1), (2, 1, 2),
            (0, -1, 3), (1, -1, 4), (2, -1, 5),
        ];
        for (axis, side, fidx) in FACES {
            let Some(mine) = outline(listed.shape, axis, side) else { continue };
            let (t_axis, sign) = matched[axis];
            let t_side: i8 = if (side as f32) * sign > 0.0 { -1 } else { 1 };
            let Some(their_outline) = outline(other.shape, t_axis, t_side) else { continue };
            let centre = to_world(other, face_centre(other, t_axis, t_side));
            let (a, b) = ((t_axis + 1) % 3, (t_axis + 2) % 3);
            let (u, v) = (col(&other.rot, a), col(&other.rot, b));
            let normal = col(&other.rot, t_axis).map(|x| if t_side > 0 { x } else { -x });
            let flat: Vec<[f32; 2]> = their_outline.iter().map(|&[x, y]| [x * other.half[a], y * other.half[b]]).collect();
            let (ma, mb) = ((axis + 1) % 3, (axis + 2) % 3);
            let laid: Vec<([f32; 2], f32)> = mine
                .iter()
                .map(|&[x, y]| {
                    let mut local = face_centre(listed, axis, side);
                    local[ma] = x * listed.half[ma];
                    local[mb] = y * listed.half[mb];
                    let at = to_world(listed, local);
                    let off = [at[0] - centre[0], at[1] - centre[1], at[2] - centre[2]];
                    ([dot3(off, u), dot3(off, v)], dot3(off, normal))
                })
                .collect();
            let points: Vec<[f32; 2]> = laid.iter().map(|&(p, _)| p).collect();
            if !overlaps(&flat, &points) {
                continue;
            }
            let clipped = clip(&laid, &flat);
            if !clipped.is_empty() && clipped.iter().all(|&(_, h)| h.abs() <= CLOSE) {
                let t_idx = t_axis + if t_side > 0 { 0 } else { 3 };
                return Some((fidx, t_idx));
            }
        }
        None
    }
}

fn weld_touching(lua: &Lua, set: &[Ref], others: &[Ref], mode: u32) -> mlua::Result<()> {
    let pairs: Vec<(Ref, Ref, rbx_dom_weak::types::CFrame, rbx_dom_weak::types::CFrame)> = {
        let w = world(lua)?;
        let d = w.d();
        let ws = d.workspace();
        let mut v = Vec::new();
        for a in set {
            if mode == 0 && ws.is_some_and(|w| world_root_of(d, *a) != Some(w)) {
                continue;
            }
            let Some(oa) = part_obb(d, *a) else { continue };
            let ba = join_faces::body_of(d, *a, &oa);
            for b in others {
                if set.contains(b) {
                    continue;
                }
                if mode == 0 && ws.is_some_and(|w| world_root_of(d, *b) != Some(w)) {
                    continue;
                }
                if mode == 0 {
                    // Skip pairs that already have an active rigid joint between them.
                    let already = with_graph(d, |g| {
                        g.joints.get(a).into_iter().flatten().any(|j| {
                            g.recs.get(j).is_some_and(|rec| {
                                matches!(rec.link, Some((x, y)) if (x == *a && y == *b) || (x == *b && y == *a))
                            })
                        })
                    });
                    if already {
                        continue;
                    }
                }
                let Some(ob) = part_obb(d, *b) else { continue };
                let bb = join_faces::body_of(d, *b, &ob);
                let hit = if mode == 0 {
                    join_faces::touching(&ba, &bb)
                } else {
                    touching_faces(&oa, &ob)
                };
                if let Some((fa, fb)) = hit {
                    let st = |r: Ref, f: usize| rustudio_render::scene::enum_u32(d.prop(r, surface_prop(f))).unwrap_or(0);
                    if mode == 0 || JOINABLE.contains(&st(*a, fa)) || JOINABLE.contains(&st(*b, fb)) {
                        let (c0, c1) = if mode == 0 {
                            join_weld_frames(&oa, fa, &ob)
                        } else {
                            let (x0, x1, _, _) = contact_joint_frames(&oa, fa, &ob, fb);
                            (x0.to_cframe(), x1.to_cframe())
                        };
                        v.push((*a, *b, c0, c1));
                    }
                }
            }
        }
        v
    };
    for (a, b, c0, c1) in pairs {
        let j = crate::runtime::ext::create_any(lua, "Weld")?;
        store_prop(lua, j, "Part0", Variant::Ref(a))?;
        store_prop(lua, j, "Part1", Variant::Ref(b))?;
        store_prop(lua, j, "C0", Variant::CFrame(c0))?;
        store_prop(lua, j, "C1", Variant::CFrame(c1))?;
        set_parent(lua, j, a)?;
    }
    Ok(())
}

/// JointsService's join-after-move: `inst`'s parts welded (surface rules)
/// to `target`'s, or to anything under Workspace when there's no target.
pub fn join_between(lua: &Lua, inst: Ref, target: Option<Ref>) -> mlua::Result<()> {
    let (set, others) = {
        let w = world(lua)?;
        let d = w.d();
        let set = parts_of(d, &[inst]);
        let others = match target {
            Some(t) => parts_of(d, &[t]),
            None => d.workspace().map(|ws| parts_of(d, &[ws])).unwrap_or_default(),
        };
        (set, others)
    };
    weld_touching(lua, &set, &others, 1)
}

/// Workspace:JoinToOutsiders(objects, jointType): welds the given parts to
/// parts outside them whose surfaces they sit on.
/// Verified Studio Section 2 oracle: `None (2)` is a no-op; both `All (0)`
/// and `Surface (1)` create `Weld` for all touching pairs.
fn joints_list_arg(args: &MultiValue) -> mlua::Result<Vec<Ref>> {
    // Adapted from roblox-engine-emulator (world/mod.rs joints_list).
    let t = match arg(args, 1) {
        Value::Table(t) => t,
        other => {
            let kind = match other {
                Value::Nil => "nil",
                Value::Boolean(_) => "boolean",
                Value::Number(_) | Value::Integer(_) => "number",
                Value::String(_) => "string",
                Value::Function(_) => "function",
                Value::Thread(_) => "thread",
                Value::Vector(_) => "vector",
                Value::Buffer(_) => "buffer",
                _ => "userdata",
            };
            return Err(rt_err(format!("Expected table argument, got {kind}")));
        }
    };
    let len = t.raw_len();
    let mut out = Vec::with_capacity(len);
    for i in 1..=len {
        let v: Value = t.raw_get(i)?;
        if matches!(v, Value::Nil) {
            continue;
        }
        let Some(r) = opt_inst(&v) else {
            return Err(rt_err("Unable to cast value to Object"));
        };
        out.push(r);
    }
    Ok(out)
}

fn join_outsiders(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    // Adapted from roblox-engine-emulator (world/mod.rs JoinToOutsiders):
    // JointCreationMode (arg 2) is cast first, then objects list (arg 1).
    let v = arg(args, 2);
    if matches!(v, Value::Nil) {
        return Err(missing(2));
    }
    let mode = match &v {
        Value::UserData(_) => opt_ud::<LEnumItem>(&v)
            .filter(|e| e.enum_type == "JointCreationMode")
            .map(|e| e.value),
        Value::String(s) => s
            .to_str()
            .ok()
            .and_then(|t| LEnumItem::from_name("JointCreationMode", &t))
            .map(|e| e.value),
        Value::Integer(n) => u32::try_from(*n)
            .ok()
            .filter(|&u| u <= 2),
        Value::Number(n) => n
            .is_finite()
            .then(|| {
                let t = n.trunc();
                (0.0..=2.0).contains(&t).then_some(t as u32)
            })
            .flatten(),
        _ => None,
    }
    .ok_or_else(|| {
        rt_err(format!(
            "Unable to cast {} to JointCreationMode",
            crate::runtime::ext::cast_type_name(&v)
        ))
    })?;
    let objs = joints_list_arg(args)?;
    if mode == 2 {
        return none(); // JointCreationMode.None
    }
    let (set, others) = {
        let w = world(lua)?;
        let d = w.d();
        let set = parts_of(d, &objs);
        let others: Vec<Ref> = d
            .workspace()
            .map(|ws| parts_of(d, &[ws]))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| !set.contains(r) && d.class_of(*r).is_some_and(|c| c != "Terrain"))
            .collect();
        (set, others)
    };
    weld_touching(lua, &set, &others, 0)?;
    none()
}

/// Workspace:UnjoinFromOutsiders(objects): removes joints between the
/// given parts and parts outside them.
fn unjoin_outsiders(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    let objs = joints_list_arg(args)?;
    let doomed: Vec<Ref> = {
        let w = world(lua)?;
        let d = w.d();
        let mut set: HashSet<Ref> = HashSet::new();
        for o in &objs {
            if is_part(d, *o) {
                set.insert(*o);
            }
            set.extend(d.dom.descendants_of(*o).filter(|i| doc::is_a(&i.class, "BasePart")).map(|i| i.referent()));
        }
        let mut v = Vec::new();
        with_graph(d, |g| {
            for p in &set {
                for j in g.joints_of(*p) {
                    let c = d.class_of(j).map(|c| c.to_string()).unwrap_or_default();
                    // Workspace:UnjoinFromOutsiders removes rigid JointInstances only
                    // (not WeldConstraint, RigidConstraint, or Rotate* hinges).
                    if !doc::is_a(&c, "JointInstance")
                        || matches!(c.as_str(), "Rotate" | "RotateP" | "RotateV" | "VelocityMotor")
                    {
                        continue;
                    }
                    let (a, b) = (refp(d, j, "Part0"), refp(d, j, "Part1"));
                    let inside = |x: Option<Ref>| x.is_some_and(|x| set.contains(&x));
                    if inside(a) != inside(b) && !v.contains(&j) {
                        v.push(j);
                    }
                }
            }
        });
        v
    };
    for j in doomed {
        let _ = set_parent(lua, j, Ref::none());
    }
    none()
}

fn destroy(lua: &Lua, r: Ref) -> mlua::Result<()> {
    destroy_inst(lua, r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RunMode, Runtime, World};

    #[test]
    fn moving_a_joint_changes_member_order_and_the_anchored_root() {
        use rbx_dom_weak::InstanceBuilder;
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let model = d.dom.insert(ws, InstanceBuilder::new("Model"));
        let a = d.dom.insert(model, InstanceBuilder::new("Part").with_property("Anchored", true));
        let b = d.dom.insert(model, InstanceBuilder::new("Part"));
        let c = d.dom.insert(model, InstanceBuilder::new("Part").with_property("Anchored", true));
        let weld = |part: Ref| InstanceBuilder::new("WeldConstraint").with_property("Part0", part).with_property("Part1", b);
        let ab = d.dom.insert(model, weld(a));
        d.dom.insert(model, weld(c));
        let mut graph = build(&d);
        assert_eq!(graph.assembly(b), vec![a, b, c]);
        // Latest-connected weld (c->b) claims b under Roblox's multi-anchor rule.
        assert_eq!(graph.root(&d, b), c);
        let edits = HashMap::from([(ab, JointPoseEdit::Activate)]);
        // Welded to two boundaries: a streamed piece joining the map, whose
        // sender pose is used as is (no seed, no assembly walk).
        let seeds = arrival_seeds(&d, &graph, &edits, &HashSet::from([b]), b);
        assert!(seeds.is_some_and(|s| s.is_empty()));
        d.dom.transfer_within(ab, a);
        graph.update(&d, &[doc::Mark::Tree(ab)]);
        assert_eq!(graph.assembly(b), vec![c, b, a]);
        assert_eq!(graph.root(&d, b), c);
        assert_eq!(graph.root(&d, a), a);
        assert!(graph.diff(&build(&d)).is_empty());
        d.dom.transfer_within(ab, Ref::none());
        graph.update(&d, &[doc::Mark::Tree(ab)]);
        assert_eq!(graph.assembly(b), vec![c, b]);
        assert!(graph.diff(&build(&d)).is_empty());
    }

    /// The journal-driven graph (merges in place when joints are only
    /// added, regroups otherwise) equals a full build after every edit of
    /// a seeded mix: parts welded on as they arrive, models built outside
    /// and parented in, welds made, disabled and re-enabled, parts moved
    /// out and back, destroyed, anchored and unanchored.
    #[test]
    fn incremental_graph_matches_full_build() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local s = 12345
            local function rnd(n) s = (s * 1103515245 + 12345) % 2147483648 return s % n + 1 end
            local parts, welds = {}, {}
            local holders = {workspace}
            for i = 1, 3 do local m = Instance.new('Model') m.Name = 'M' .. i m.Parent = workspace table.insert(holders, m) end
            local function pick(t) return t[rnd(#t)] end
            local function weld(a, b)
                local w = Instance.new(if rnd(2) == 1 then 'Weld' else 'WeldConstraint')
                if rnd(2) == 1 then w.Part0 = a w.Part1 = b else w.Part0 = b w.Part1 = a end
                w.Parent = if rnd(2) == 1 then a else b
                table.insert(welds, w)
            end
            local function part()
                local p = Instance.new('Part')
                p.Anchored = rnd(8) == 1
                p.Size = Vector3.new(rnd(4), 1, 1)
                table.insert(parts, p)
                return p
            end
            _G.step = function()
                local k = rnd(10)
                _G.last = k
                if k <= 4 or #parts < 4 then
                    local p = part()
                    if #parts > 1 and rnd(4) ~= 1 then weld(pick(parts), p) end
                    p.Parent = pick(holders)
                elseif k == 5 then
                    local a, b = pick(parts), pick(parts)
                    if a ~= b then weld(a, b) end
                elseif k == 6 then
                    local w = pick(welds) w.Enabled = not w.Enabled
                elseif k == 7 then
                    local p = pick(parts)
                    p.Parent = if p.Parent == game.ReplicatedStorage then pick(holders) else game.ReplicatedStorage
                elseif k == 8 then
                    pick(parts):Destroy()
                elseif k == 9 then
                    local m = Instance.new('Model')
                    local first = part() first.Parent = m
                    for _ = 1, rnd(6) do local p = part() weld(if rnd(2) == 1 then first else pick(parts), p) p.Parent = m end
                    m.Parent = pick(holders)
                else
                    local p = pick(parts) p.Anchored = not p.Anchored
                end
            end
        "#).exec().unwrap();
        let step: mlua::Function = rt.lua.globals().get("step").unwrap();
        for i in 0..600 {
            let _ = step.call::<()>(());
            let w = rt.world_mut().unwrap();
            let d = w.d();
            let diff = with_graph(d, |g| g.diff(&build(d)));
            let last: i64 = rt.lua.globals().get("last").unwrap_or(0);
            assert!(diff.is_empty(), "step {i} (kind {last}): {}", diff.join("\n"));
        }
    }

    /// AssemblyMass keeps each part's own mass between reads; every change
    /// that weighs (size, shape, material, custom density, Massless, welds,
    /// parts leaving, a character's accessory Handle and its Humanoid) is
    /// seen by the next read, which matches the masses worked out afresh.
    #[test]
    fn cached_assembly_mass_follows_every_change() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local m = Instance.new('Model') m.Parent = workspace
            local function part(parent)
                local p = Instance.new('Part') p.Size = Vector3.new(2, 2, 2) p.Parent = parent
                return p
            end
            local function weld(a, b)
                local w = Instance.new('WeldConstraint') w.Part0 = a w.Part1 = b w.Parent = a
                return w
            end
            local a, b, c = part(m), part(m), part(m)
            weld(a, b)
            local bc = weld(b, c)
            local hum
            local acc = Instance.new('Accessory')
            local handle = part(acc)
            weld(handle, a)
            _G.root = a
            _G.edits = {
                function() a.Size = Vector3.new(4, 2, 2) end,
                function() b.Material = Enum.Material.Metal end,
                function() c.Shape = Enum.PartType.Ball end,
                function() c.CustomPhysicalProperties = PhysicalProperties.new(3, 0.3, 0.5) end,
                function() b.Massless = true end,
                function() b.Massless = false end,
                function() bc.Enabled = false end,
                function() bc.Enabled = true end,
                function() part(m).Parent = nil end,
                function() acc.Parent = m end,
                function() hum = Instance.new('Humanoid') hum.Parent = m end,
                function() hum:Destroy() end,
                function() handle.Size = Vector3.new(1, 1, 1) end,
                function() c.Parent = game.ReplicatedStorage end,
                function() a.CFrame = CFrame.new(5, 0, 0) end,
            }
        "#).exec().unwrap();
        let edits: mlua::Table = rt.lua.globals().get("edits").unwrap();
        let root: mlua::Value = rt.lua.globals().get("root").unwrap();
        let root = crate::runtime::opt_inst(&root).unwrap();
        let fresh = |d: &Document| {
            with_graph(d, |g| g.assembly(root).iter().map(|p| eff_mass(d, g, *p)).sum::<f32>())
        };
        for (i, edit) in edits.sequence_values::<mlua::Function>().enumerate() {
            {
                let w = rt.world_mut().unwrap();
                let d = w.d();
                assert!((assembly_mass(d, root).0 - fresh(d)).abs() < 1e-4, "before edit {i}");
            }
            edit.unwrap().call::<()>(()).unwrap();
            let w = rt.world_mut().unwrap();
            let d = w.d();
            let (cached, want) = (assembly_mass(d, root).0, fresh(d));
            assert!((cached - want).abs() < 1e-4, "edit {i}: cached {cached}, afresh {want}");
        }
    }

    #[test]
    fn step_physics_simulates_subset_and_enforces_plugin_security() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Edit));
        rt.bind_globals().unwrap();
        let run_as = |ident: u8, src: &str| -> mlua::Result<()> {
            let f = rt.lua.load(src).into_function()?;
            let th = rt.lua.create_thread(f)?;
            crate::runtime::security::set(&th, ident);
            th.resume(())
        };

        // Game scripts (identity 2) lack Plugin capability.
        let err = run_as(
            crate::runtime::security::GAME,
            "workspace:StepPhysics(1/60)",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("lacking capability Plugin"),
            "expected Plugin capability error, got: {err}"
        );

        // Plugin (identity 5) can step a targeted subset while keeping other
        // unanchored parts frozen as obstacles, and welded neighbors move together.
        run_as(
            crate::runtime::security::PLUGIN_IDENT,
            r#"
            local floor = Instance.new("Part")
            floor.Anchored = true
            floor.Size = Vector3.new(40, 2, 40)
            floor.Position = Vector3.new(0, 0, 0)
            floor.Parent = workspace

            local a = Instance.new("Part")
            a.Anchored = false
            a.Size = Vector3.new(2, 2, 2)
            a.Position = Vector3.new(0, 20, 0)
            a.AssemblyLinearVelocity = Vector3.new(10, 0, 0)
            a.Parent = workspace

            local welded = Instance.new("Part")
            welded.Anchored = false
            welded.Size = Vector3.new(2, 2, 2)
            welded.Position = Vector3.new(0, 22, 0)
            welded.Parent = workspace
            local w = Instance.new("WeldConstraint")
            w.Part0 = a
            w.Part1 = welded
            w.Parent = a

            local b = Instance.new("Part")
            b.Anchored = false
            b.Size = Vector3.new(2, 2, 2)
            b.Position = Vector3.new(10, 20, 0)
            b.Parent = workspace

            -- Step only `a`: `a` and its welded partner move; `b` stays frozen.
            for _ = 1, 15 do
                workspace:StepPhysics(1/60, {a})
            end
            assert(a.Position.Y < 16, "a should fall: " .. tostring(a.Position.Y))
            assert(a.Position.X > 1.5, "a should keep horizontal velocity: " .. tostring(a.Position.X))
            assert(a.AssemblyLinearVelocity.Y < -10, "a velocity should update: " .. tostring(a.AssemblyLinearVelocity.Y))
            assert(welded.Position.Y < 18, "welded part should move with a: " .. tostring(welded.Position.Y))
            assert(math.abs(b.Position.Y - 20) < 1e-4, "unlisted part b must stay anchored: " .. tostring(b.Position.Y))

            -- Empty table `{}` steps all unanchored parts (default), including `b`.
            workspace:StepPhysics(0.25, {})
            assert(b.Position.Y < 16, "b should fall when parts={} (full 0.25s step): " .. tostring(b.Position.Y))

            -- WorldModel:StepPhysics steps only parts inside that WorldModel.
            local wm = Instance.new("WorldModel")
            wm.Parent = game:GetService("ReplicatedStorage")
            local p = Instance.new("Part")
            p.Anchored = false
            p.Size = Vector3.new(2, 2, 2)
            p.Position = Vector3.new(0, 30, 0)
            p.Parent = wm
            local by_before = b.Position.Y
            wm:StepPhysics(0.25)
            assert(p.Position.Y < 26, "WorldModel part should fall: " .. tostring(p.Position.Y))
            assert(math.abs(b.Position.Y - by_before) < 1e-4, "WorldModel step must not move Workspace parts")

            -- Argument validation.
            assert(not pcall(function() workspace:StepPhysics(-0.1) end))
            assert(not pcall(function() workspace:StepPhysics(0/0) end))
            assert(not pcall(function() workspace:StepPhysics(1/60, {123}) end))
            workspace:StepPhysics(0, {a})
            "#,
        )
        .unwrap();
    }

    /// A welded map coming apart piece by piece keeps each split assembly's
    /// order instead of re-sorting it: after every removal the graph still
    /// equals a full build, root and member order included.
    #[test]
    fn a_welded_map_coming_apart_matches_full_build() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local s = 777
            local function rnd(n) s = (s * 1103515245 + 12345) % 2147483648 return s % n + 1 end
            local map = Instance.new('Model') map.Name = 'Map'
            local floors = {}
            for f = 1, 3 do local m = Instance.new('Model') m.Name = 'Floor' .. f m.Parent = map table.insert(floors, m) end
            local base = Instance.new('Part') base.Anchored = true base.Parent = map
            local parts, welds = {}, {}
            local function weld(a, b)
                local w = Instance.new(if rnd(3) == 1 then 'Weld' else 'WeldConstraint')
                w.Part0, w.Part1 = a, b
                w.Parent = if rnd(2) == 1 then a else floors[rnd(#floors)]
                table.insert(welds, w)
            end
            for i = 1, 160 do
                local p = Instance.new('Part')
                p.Size = Vector3.new(rnd(4), 1, 1)
                p.Parent = floors[rnd(#floors)]
                if i > 1 then weld(parts[i - 1], p) end
                if i > 8 and rnd(3) == 1 then weld(parts[rnd(i - 1)], p) end
                if rnd(10) == 1 then weld(base, p) end
                table.insert(parts, p)
            end
            map.Parent = workspace
            _G.step = function()
                local k = rnd(10)
                _G.last = k
                if k <= 5 and #welds > 0 then
                    table.remove(welds, rnd(#welds)):Destroy()
                elseif k == 6 and #welds > 0 then
                    local w = welds[rnd(#welds)] w.Enabled = not w.Enabled
                elseif k == 7 and #parts > 0 then
                    table.remove(parts, rnd(#parts)):Destroy()
                elseif k == 8 and #welds > 0 then
                    welds[rnd(#welds)].Parent = floors[rnd(#floors)]
                elseif k == 9 and #parts > 1 then
                    weld(parts[rnd(#parts)], parts[rnd(#parts)])
                else
                    local p = parts[rnd(#parts)] if p then p.Anchored = not p.Anchored end
                end
            end
        "#).exec().unwrap();
        let step: mlua::Function = rt.lua.globals().get("step").unwrap();
        for i in 0..400 {
            let _ = step.call::<()>(());
            let w = rt.world_mut().unwrap();
            let d = w.d();
            let diff = with_graph(d, |g| g.diff(&build(d)));
            let last: i64 = rt.lua.globals().get("last").unwrap_or(0);
            assert!(diff.is_empty(), "step {i} (kind {last}): {}", diff.join("\n"));
        }
    }

    #[test]
    fn weld_c0_edit_uses_exact_c0_c1_offset() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local a = Instance.new("Part")
            a.Anchored = true
            a.CFrame = CFrame.new(0, 10, 0)
            a.Parent = workspace

            local b = Instance.new("Part")
            b.CFrame = CFrame.new(0, 8, 0)
            b.Parent = workspace

            local w = Instance.new("Weld")
            w.Part0 = a
            w.Part1 = b
            w.C0 = CFrame.new(0, -1, 0)
            w.Parent = a

            -- Simulate stale/desynced Part1 CFrame before a C0 update.
            b.CFrame = CFrame.new(0, 7, 0) * CFrame.Angles(0, math.rad(30), 0)
            -- Updating Weld.C0 must snap Part1 cleanly to Part0 * C0 * C1^-1 with zero residual drift.
            w.C0 = CFrame.new(0, -0.5, 0) * CFrame.Angles(0, math.rad(15), 0)
            local rel = a.CFrame:ToObjectSpace(b.CFrame)
            local _, yaw, _ = rel:ToEulerAnglesYXZ()
            assert((rel.Position - Vector3.new(0, -0.5, 0)).Magnitude < 1e-4, "pos=" .. tostring(rel.Position))
            assert(math.abs(math.deg(yaw) - 15) < 1e-3, "yaw=" .. tostring(math.deg(yaw)))
        "#).exec().unwrap();
    }

    #[test]
    fn edit_mode_motor6d_c1_and_rigid_constraint_attachment_pose_parts() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Edit));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            -- Motor6D.C1 edit in Edit mode (Moon Animator rig posing)
            local root = Instance.new("Part")
            root.Anchored = true
            root.CFrame = CFrame.new(0, 5, 0)
            root.Parent = workspace

            local arm = Instance.new("Part")
            arm.CFrame = CFrame.new(1.5, 5, 0)
            arm.Parent = workspace

            local m = Instance.new("Motor6D")
            m.Part0 = root
            m.Part1 = arm
            m.C0 = CFrame.new(1, 0.5, 0)
            m.C1 = CFrame.new(-0.5, 0.5, 0)
            m.Parent = root

            assert((arm.Position - Vector3.new(1.5, 5, 0)).Magnitude < 1e-3, "initial=" .. tostring(arm.Position))
            m.C1 = CFrame.new(-0.5, 0.5, 0) * CFrame.Angles(0, 0, math.rad(90))
            assert((arm.Position - Vector3.new(1.5, 5, 0)).Magnitude > 0.2, "arm did not move: " .. tostring(arm.Position))

            -- RigidConstraint + Attachment.CFrame in Edit mode under CurrentCamera (KojoGizmos)
            local cam = Instance.new("Camera")
            cam.Parent = workspace
            local origin = Instance.new("Part")
            origin.Anchored = true
            origin.CFrame = CFrame.new(10, 2, 0)
            origin.Parent = cam
            local a0 = Instance.new("Attachment")
            a0.CFrame = CFrame.new(0, 0, 2)
            a0.Parent = origin

            local knob = Instance.new("Part")
            knob.Anchored = false
            knob.CFrame = CFrame.new(0, 0, 0)
            knob.Parent = cam
            local a1 = Instance.new("Attachment")
            a1.Parent = knob

            local rc = Instance.new("RigidConstraint")
            rc.Attachment0 = a0
            rc.Attachment1 = a1
            rc.Parent = knob

            assert((knob.Position - Vector3.new(10, 2, 2)).Magnitude < 1e-3, "rc initial=" .. tostring(knob.Position))
            a0.CFrame = CFrame.new(0, 0, 5)
            assert((knob.Position - Vector3.new(10, 2, 5)).Magnitude < 1e-3, "rc after att move=" .. tostring(knob.Position))
        "#).exec().unwrap();
    }

    #[test]
    fn pvinstance_origin_resolves_named_child() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua.load(r#"
            local m = Instance.new("Model")
            m.Name = "RotationalAxises"
            local ok, err = pcall(function() return m.Origin end)
            assert(not ok, "Model.Origin without child should fail")
            assert(tostring(err):find("Origin is not a valid member of Model", 1, true), tostring(err))

            local child = Instance.new("Part")
            child.Name = "Origin"
            child.Parent = m
            assert(m.Origin == child, "Model.Origin should resolve child named Origin")
        "#).exec().unwrap();
    }
}
