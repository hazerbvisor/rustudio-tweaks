//! Turns the editor's change journal into Team Create edits in an order the
//! server accepts.
//!
//! A plugin (or the person) can make hundreds of changes in one frame, in any
//! order: Instance.new + set Parent bottom-up, move an old script's children
//! into its replacement, Destroy the old one, parent a cloned folder tree. The
//! journal only says "this subtree changed", so each frame's marks are planned
//! as a whole against the document's final state:
//!
//! 1. Services the editor made locally (a plugin's GetService) bind to the
//!    server's listed ones (`LiveModel::unbound_service`).
//! 2. Creates: each new subtree from its topmost new instance, parents before
//!    children. An instance the server already has, found inside a new tree,
//!    is moved there instead of being created again.
//! 3. Moves of instances the server has, now that their parents exist.
//! 4. Property changes of instances the server already had.
//! 5. Deletes, deepest first: an instance removed from the place (Destroy
//!    leaves it parentless in the document; Explorer deletes put it in the
//!    undo limbo) is deleted on the server. Its subtree's referents are
//!    forgotten, so putting it back creates it anew.
//!
//! Anything that cannot be sent is reported by path, never silently dropped.

use rbx_types::{Ref, Variant};
use rustudio_core::doc::{Document, Mark};
use rustudio_net::model::LiveModel;
use rustudio_net::replicator::PropValue;
use std::collections::{HashMap, HashSet};

/// One edit for the server, in send order.
#[derive(Debug)]
pub enum LiveOp {
    Create {
        reference: Ref,
        id: u64,
        class: String,
        parent: u64,
        props: Vec<(String, PropValue)>,
    },
    Reparent { reference: Ref, id: u64, parent: u64 },
    Property { reference: Ref, id: u64, class: String, name: String, value: PropValue },
    /// A script Source edit: it goes through the draft store, not a property.
    Source { id: u64, text: String },
    /// A Terrain.SmoothGrid edit: replicates over 0x8d ClusterItem, not 0x03.
    Terrain { reference: Ref, id: u64 },
    Delete { reference: Ref, id: u64 },
}

#[derive(Default, Debug)]
pub struct Plan {
    pub ops: Vec<LiveOp>,
    /// Edits that cannot be sent (saving stays blocked): `(instance, message)`.
    pub unsynced: Vec<(Ref, String)>,
    /// Properties left out of a create (the rest of the instance is sent): `(instance, message)`.
    pub skipped: Vec<(Ref, String)>,
}

/// Plans one frame's journal marks. `allocate` hands out new instance
/// referents in this session's namespace.
pub fn plan(
    doc: &Document,
    model: &mut LiveModel,
    marks: &[Mark],
    allocate: &mut dyn FnMut() -> Result<u64, String>,
) -> Plan {
    let mut out = Plan::default();
    bind_services(doc, model);
    let root = doc.dom.root_ref();
    let mut trees = Vec::new();
    let mut seen = HashSet::new();
    for mark in marks {
        if let Mark::Tree(r) = *mark {
            if seen.insert(r) && !is_local_live_instance(doc, model, r) {
                trees.push(r);
            }
        }
    }
    let mut create_roots = Vec::new();
    let mut moves = Vec::new();
    let mut deletes = Vec::new();
    for &r in &trees {
        if !in_place(doc, r) {
            if model.server_id(r).is_some() {
                deletes.push(r);
            } else if model.lost_referent(r) {
                out.unsynced.push((
                    r,
                    format!(
                        "{}: removed here, but it is still on the Team Create server: another instance has its server referent, so it can't be deleted by it",
                        path(doc, r)
                    ),
                ));
            }
        } else if model.server_id(r).is_some() {
            moves.push(r);
        } else {
            // The topmost new ancestor: the whole new tree goes from there.
            // Never above a DataModel child: services aren't NewObjects, so
            // one the server doesn't list leaves its new tree reported below.
            let mut top = r;
            loop {
                let parent = doc.dom.get_by_ref(top).map_or(Ref::none(), |i| i.parent());
                let grandparent = doc.dom.get_by_ref(parent).map_or(Ref::none(), |i| i.parent());
                if parent == root || grandparent == root || parent.is_none() || model.server_id(parent).is_some() {
                    break;
                }
                top = parent;
            }
            if doc.dom.get_by_ref(top).is_some_and(|i| i.parent() == root) {
                out.unsynced.push((top, format!("{}: a service the Team Create server does not have", path(doc, top))));
                continue;
            }
            if !create_roots.contains(&top) {
                create_roots.push(top);
            }
        }
    }
    let mut created = HashSet::new();
    // Reference properties of new instances, sent once every create is out.
    let mut deferred: Vec<(Ref, String)> = Vec::new();
    for top in create_roots {
        let Some(parent) = doc.dom.get_by_ref(top).and_then(|i| model.server_id(i.parent())) else {
            out.unsynced.push((
                top,
                format!(
                    "{}: its parent is not on the Team Create server (a service it does not have?)",
                    path(doc, top)
                ),
            ));
            continue;
        };
        let mut queue = std::collections::VecDeque::from([(top, parent)]);
        while let Some((r, parent)) = queue.pop_front() {
            let Some(inst) = doc.dom.get_by_ref(r) else { continue };
            if is_local_live_instance(doc, model, r) {
                continue;
            }
            if r != top && model.server_id(r).is_some() {
                // Moved into the new tree (a replaced script's old children).
                moves.push(r);
                continue;
            }
            // A referent the server already uses would take it from that
            // instance (the session's allocator should never hand one out).
            let id = loop {
                match allocate() {
                    Ok(id) if model.reference(id).is_some() => {
                        log::warn!("Team Create: skipped referent {id:#x}, which an instance already has");
                    }
                    other => break other,
                }
            };
            let id = match id {
                Ok(id) => id,
                Err(error) => {
                    out.unsynced.push((r, format!("{}: {error}", path(doc, r))));
                    continue;
                }
            };
            model.bind_local(id, r);
            created.insert(r);
            let props = create_props(doc, model, r, &mut out.skipped, &mut deferred);
            out.ops.push(LiveOp::Create { reference: r, id, class: inst.class.to_string(), parent, props });
            queue.extend(inst.children().iter().map(|&c| (c, id)));
        }
    }
    let mut moved = HashSet::new();
    for r in moves {
        if !moved.insert(r) {
            continue;
        }
        let (Some(id), Some(inst)) = (model.server_id(r), doc.dom.get_by_ref(r)) else { continue };
        match model.server_id(inst.parent()) {
            Some(parent) => out.ops.push(LiveOp::Reparent { reference: r, id, parent }),
            None => out.unsynced.push((r, format!("{}: moved under an instance that is not on the server", path(doc, r)))),
        }
    }
    // A NewObject carrying any Ref-typed property (Motor6D.Part0,
    // ObjectValue.Value, even a nil one) resets the session (0x104), while
    // the same value sent as a property change after the create is applied
    // (live probes on a test place, 2026-11-21). Sent here, after every
    // create, they can also name instances created later in the same tree
    // (a Model's PrimaryPart).
    for (r, name) in deferred {
        let (Some(id), Some(inst)) = (model.server_id(r), doc.dom.get_by_ref(r)) else { continue };
        match doc.prop(r, &name).as_ref().and_then(|v| live_value(v, model)) {
            Some(value) => out.ops.push(LiveOp::Property { reference: r, id, class: inst.class.to_string(), name, value }),
            None => out.unsynced.push((r, format!("{}.{name}: refers to an instance that is not on the Team Create server", path(doc, r)))),
        }
    }
    let mut props_seen = HashSet::new();
    for mark in marks {
        let Mark::Prop(r, name) = *mark else { continue };
        if created.contains(&r) || !in_place(doc, r) {
            continue;
        }
        let (Some(id), Some(inst)) = (model.server_id(r), doc.dom.get_by_ref(r)) else { continue };
        if is_local_live_instance(doc, model, r) {
            continue;
        }
        // Workspace.CurrentCamera naming this client's own camera.
        if name.as_str() == "CurrentCamera" && local_camera(doc, model).is_some_and(|c| doc.prop(r, "CurrentCamera") == Some(Variant::Ref(c))) {
            continue;
        }
        let class = inst.class.as_str();
        let targets = canonical_live_props(class, name.as_str());
        for target_name in targets {
            let prop_ustr = rbx_dom_weak::ustr(target_name);
            if !props_seen.insert((r, prop_ustr)) {
                continue;
            }
            if class == "Terrain" && target_name == "SmoothGrid" {
                out.ops.push(LiveOp::Terrain { reference: r, id });
                continue;
            }
            if server_owned(class, target_name) {
                continue;
            }
            if target_name == "Source" {
                if let Some(Variant::String(text)) = doc.prop(r, "Source") {
                    out.ops.push(LiveOp::Source { id, text });
                }
                continue;
            }
            let value = if target_name == "Name" {
                Some(Variant::String(inst.name.clone()))
            } else {
                doc.prop(r, target_name)
            };
            match value.as_ref().and_then(|v| live_value(v, model)) {
                Some(value) => out.ops.push(LiveOp::Property {
                    reference: r,
                    id,
                    class: class.to_string(),
                    name: target_name.to_string(),
                    value,
                }),
                None => out.unsynced.push((
                    r,
                    format!("{}.{target_name}: Team Create cannot synchronize this value yet", path(doc, r)),
                )),
            }
        }
    }
    // Deepest first, so a child is never named after its server parent went.
    let depth = |r: Ref| std::iter::successors(doc.dom.get_by_ref(r), |i| doc.dom.get_by_ref(i.parent())).count();
    deletes.sort_by_key(|&r| std::cmp::Reverse(depth(r)));
    for r in deletes {
        let Some(id) = model.server_id(r) else { continue };
        out.ops.push(LiveOp::Delete { reference: r, id });
        for d in doc.subtree(r) {
            model.unbind(d);
        }
    }
    out
}

/// A service the editor made itself (GetService) that the server lists.
fn bind_services(doc: &Document, model: &mut LiveModel) {
    let unbound: Vec<_> = doc.dom.root().children().iter().copied().filter(|&c| model.server_id(c).is_none()).collect();
    for c in unbound {
        let Some(class) = doc.dom.get_by_ref(c).map(|i| i.class.to_string()) else { continue };
        if let Some(id) = model.unbound_service(&class) {
            log::info!("Team Create: bound the local {class} to the server's (referent {id:#x})");
            model.bind_local(id, c);
        }
    }
}

/// Whether `r` is in the DataModel (not parentless, not removed).
fn in_place(doc: &Document, r: Ref) -> bool {
    let root = doc.dom.root_ref();
    let mut current = r;
    while let Some(inst) = doc.dom.get_by_ref(current) {
        if current == root {
            return true;
        }
        current = inst.parent();
    }
    false
}

/// What a NewObject carries, as Studio and the server send it: the Name and
/// every property that differs from the class default. A default omitted is
/// the server's own default, and a default sent can be refused: the server
/// dropped the session ("Error while receiving data") on the LocalScripts a
/// plugin made with RunContext = Legacy and Disabled = false set explicitly,
/// while ModuleScripts (no such properties) went through. A value without a
/// wire form is left out and reported; the rest of the instance is created.
fn create_props(doc: &Document, model: &LiveModel, r: Ref, skipped: &mut Vec<(Ref, String)>, deferred: &mut Vec<(Ref, String)>) -> Vec<(String, PropValue)> {
    let Some(inst) = doc.dom.get_by_ref(r) else { return Vec::new() };
    let class = inst.class.as_str();
    let mut props = vec![("Name".to_string(), PropValue::String(inst.name.clone()))];
    let mut names: Vec<_> = inst.properties.iter().collect();
    names.sort_by_key(|(name, _)| name.as_str());
    let mut emitted: HashSet<rbx_dom_weak::Ustr> = HashSet::new();
    for (name, raw_value) in names {
        for target_name in canonical_live_props(class, name.as_str()) {
            let target_ustr = rbx_dom_weak::ustr(target_name);
            if !emitted.insert(target_ustr) {
                continue;
            }
            if server_owned(class, target_name) || is_binary_only_alias(target_name) {
                continue;
            }
            let owned;
            let value = if target_name == name.as_str() {
                raw_value
            } else {
                let Some(v) = doc.prop(r, target_name) else { continue };
                owned = v;
                &owned
            };
            let always = matches!(target_name, "Source" | "ScriptGuid");
            // The server's default is the constructor's (Studio's measured
            // values where the reflection database is wrong: a Part's Smooth
            // top, the database's default, has to be sent, or it is Studs).
            if !always
                && rustudio_core::doc::class_default(class, target_name)
                    .as_ref()
                    .is_some_and(|def| same_default_value(def, value))
            {
                continue;
            }
            if !always && is_materialized_default_base_prop(target_name, value) {
                continue;
            }
            if matches!(value, Variant::Ref(_)) {
                deferred.push((r, target_name.to_string()));
                continue;
            }
            match live_value(value, model) {
                Some(value) => props.push((target_name.to_string(), value)),
                None => skipped.push((r, format!("{}.{target_name}: its value has no Team Create form yet", path(doc, r)))),
            }
        }
    }
    props
}

/// Compares a property value against its class default, normalizing
/// `Color3uint8` ↔ `Color3` so materialized default part colors (e.g. from
/// `rbx_binary` Copy/Paste or Duplicate) are not needlessly sent in `NewObject`.
fn same_default_value(default: &Variant, value: &Variant) -> bool {
    if default == value {
        return true;
    }
    match (default, value) {
        (Variant::Color3(d), Variant::Color3uint8(v))
        | (Variant::Color3uint8(v), Variant::Color3(d)) => {
            let vc = rbx_types::Color3::from(*v);
            (d.r - vc.r).abs() <= 0.5 / 255.0
                && (d.g - vc.g).abs() <= 0.5 / 255.0
                && (d.b - vc.b).abs() <= 0.5 / 255.0
        }
        _ => false,
    }
}

/// Non-replicated `rbx_binary` serialization-only alias names that should not
/// be sent directly in `NewObject` (canonical properties like `FormFactor` and
/// `Attributes` still map through `writer::wire_name_for` when non-default).
fn is_binary_only_alias(name: &str) -> bool {
    matches!(name, "formFactorRaw" | "formFactor" | "AttributesSerialize")
}

/// Base `Instance` / `BasePart` / `Model` properties that `rbx_binary`
/// materializes at default/empty values during Copy/Paste or Duplicate
/// round-trips and that should not be sent in `NewObject`.
fn is_materialized_default_base_prop(name: &str, value: &Variant) -> bool {
    match (name, value) {
        ("Tags", Variant::Tags(t)) => t.len() == 0,
        ("Tags", Variant::BinaryString(b)) => AsRef::<[u8]>::as_ref(b).is_empty(),
        ("Tags", Variant::SharedString(s)) => s.data().is_empty(),
        ("Tags", Variant::String(s)) => s.is_empty(),
        (
            "ModelMeshData" | "PhysicalConfigData" | "AeroMeshData" | "MeshData" | "MeshData2",
            Variant::SharedString(s),
        ) => s.data().is_empty(),
        ("PrimaryPart", Variant::Ref(r)) => r.is_none(),
        ("NeedsPivotMigration", Variant::Bool(false)) => true,
        ("ModelMeshSize", Variant::Vector3(v)) => v.x == 0.0 && v.y == 0.0 && v.z == 0.0,
        ("ModelMeshCFrame", Variant::CFrame(cf)) => *cf == rbx_types::CFrame::identity(),
        ("Attributes" | "AttributesSerialize" | "AttributesReplicate", Variant::Attributes(a)) => {
            let mut bytes = Vec::new();
            a.to_writer(&mut bytes).is_ok_and(|()| bytes.is_empty())
        }
        ("Attributes" | "AttributesSerialize" | "AttributesReplicate", Variant::BinaryString(b)) => {
            AsRef::<[u8]>::as_ref(b).is_empty()
        }
        ("Attributes" | "AttributesSerialize" | "AttributesReplicate", Variant::String(s)) => {
            s.is_empty()
        }
        ("SourceAssetId", Variant::Int64(-1) | Variant::Int32(-1)) => true,
        ("Capabilities", Variant::SecurityCapabilities(c)) => c.bits() == 0,
        ("DefinesCapabilities" | "Sandboxed", Variant::Bool(false)) => true,
        (_, Variant::PhysicalProperties(rbx_types::PhysicalProperties::Default)) => true,
        (_, Variant::OptionalCFrame(None)) => true,
        _ => false,
    }
}

/// A new script (not yet on the server) whose ScriptGuid another script in
/// the place already has gets a fresh one before it is sent, as Studio gives
/// copies their own (not a server rule: the test-place resets of
/// 2026-11-21 were re-sent shared strings, see writer::SharedSent). Paste,
/// duplicate and insert renew them already; this covers Clone() from
/// plugins, MCP and the command bar.
pub fn renew_shared_script_guids(doc: &mut Document, model: &LiveModel, marks: &[Mark]) {
    let guid_of = |doc: &Document, r: Ref| match doc.dom.get_by_ref(r).and_then(|i| i.properties.get(&"ScriptGuid".into())) {
        Some(Variant::String(g)) if !g.is_empty() => Some(g.clone()),
        _ => None,
    };
    let mut fresh = Vec::new();
    let mut seen = HashSet::new();
    for mark in marks {
        let Mark::Tree(r) = *mark else { continue };
        for d in doc.subtree(r) {
            if seen.insert(d) && model.server_id(d).is_none() && guid_of(doc, d).is_some() {
                fresh.push(d);
            }
        }
    }
    if fresh.is_empty() {
        return;
    }
    let mut owners: HashMap<String, Vec<Ref>> = HashMap::new();
    for d in doc.dom.descendants() {
        if let Some(Variant::String(g)) = d.properties.get(&"ScriptGuid".into()) {
            if !g.is_empty() {
                owners.entry(g.clone()).or_default().push(d.referent());
            }
        }
    }
    for r in fresh {
        let Some(guid) = guid_of(doc, r) else { continue };
        let others = owners.get(&guid).map_or(0, |v| v.iter().filter(|&&o| o != r).count());
        if others == 0 {
            continue;
        }
        let new = rustudio_core::doc::new_script_guid();
        log::info!("Team Create: {} shared ScriptGuid {guid} with another script; sent as {new}", path(doc, r));
        if let Some(list) = owners.get_mut(&guid) {
            list.retain(|&o| o != r);
        }
        if let Some(i) = doc.dom.get_by_ref_mut(r) {
            i.properties.insert("ScriptGuid".into(), Variant::String(new));
        }
    }
}

/// Maps a local/alias property name to the canonical replicated property name(s)
/// the Team Create server schema accepts, so editing either side of a twin pair
/// (even via a path that only marks the alias) always replicates once under the
/// canonical name instead of being dropped or failing schema lookup.
fn canonical_live_props<'a>(class: &str, name: &'a str) -> Vec<&'a str> {
    match (class, name) {
        ("Lighting", "ClockTime") => return vec!["TimeOfDay"],
        ("ScreenGui", "IgnoreGuiInset") => return vec!["ScreenInsets"],
        (c, "Enabled") if rustudio_core::doc::is_a(c, "BaseScript") => return vec!["Disabled"],
        ("WeldConstraint", "Enabled") => return vec!["State"],
        ("WeldConstraint", "Part0") => return vec!["Part0Internal"],
        ("WeldConstraint", "Part1") => return vec!["Part1Internal"],
        ("MaterialService", "Use2022Materials") => return vec!["Use2022MaterialsXml"],
        (c, "BrickColor") if rustudio_core::doc::is_a(c, "BasePart") => return vec!["Color"],
        ("BodyColors", "HeadColor") => return vec!["HeadColor3"],
        ("BodyColors", "LeftArmColor") => return vec!["LeftArmColor3"],
        ("BodyColors", "LeftLegColor") => return vec!["LeftLegColor3"],
        ("BodyColors", "RightArmColor") => return vec!["RightArmColor3"],
        ("BodyColors", "RightLegColor") => return vec!["RightLegColor3"],
        ("BodyColors", "TorsoColor") => return vec!["TorsoColor3"],
        ("Humanoid", "Health") => return vec!["Health_XML"],
        ("Sound", "Pitch") => return vec!["PlaybackSpeed"],
        ("Decal" | "Texture", "ColorMap" | "ColorMapContent") => return vec!["TextureContent"],
        ("TrussPart", "style") => return vec!["Style"],
        ("Model", "WorldPivot") => return vec!["WorldPivotData"],
        ("UICorner", "CornerRadius") => {
            return vec!["TopLeftRadius", "TopRightRadius", "BottomLeftRadius", "BottomRightRadius"];
        }
        _ => {}
    }
    if class != "CharacterMesh" {
        if let Some(twin) = rustudio_core::doc::content_twin(name) {
            let db = rustudio_core::doc::db();
            let has_twin = db
                .classes
                .get(class)
                .is_some_and(|c| db.superclasses_iter(c).any(|s| s.properties.contains_key(twin)));
            if has_twin {
                return vec![twin];
            }
        }
    }
    vec![name]
}

/// State the server streams to clients and never takes back, or local/runtime
/// state the server never replicates: an instance copied from the live
/// DataModel keeps it, and sending it in a NewObject reset a test place's
/// session (0x104, 2026-11-21: a pasted R6 rig whose Parts carried
/// NetworkOwnerV3 and whose containers carried numExpectedDirectChildren).
/// Built-in Studio plugins also write non-replicated local properties (such as
/// `StarterGui.ProcessUserInput`), which the server's replication schema does
/// not list and which would otherwise fail sync and block saving.
///
/// Covers runtime-only properties (`DoesNotSerialize` with `NotScriptable` or
/// `NotReplicated`, excluding properties with an explicit wire alias in
/// `writer::wire_name` such as `MaterialVariant` and `Sandboxed`), stream-only
/// properties absent from the reflection DB, and newer non-replicated runtime
/// properties from `api-dump.json`.
pub fn server_owned(class: &str, name: &str) -> bool {
    use rbx_reflection::{PropertyKind, PropertySerialization, PropertyTag};
    if matches!(
        name,
        "numExpectedDirectChildren"
            | "NetworkOwnerV3"
            | "NetworkOwnerV2"
            | "NetworkIsSleeping"
            | "UniqueId"
            | "HistoryId"
    ) {
        return true;
    }
    // Terrain voxel grids replicate over 0x8d ClusterItem, never as a 0x03
    // ChangeProperty; sending SmoothGrid as a property fails sync and blocks saving.
    if class == "Terrain" && matches!(name, "SmoothGrid" | "PhysicsGrid") {
        return true;
    }
    // Local-only Studio viewport toggle (Explorer eye icon on StarterGui).
    if class == "StarterGui" && name == "ShowDevelopmentGui" {
        return true;
    }
    // Runtime-only animation joint transforms (never serialized or replicated in Studio).
    if name == "Transform" && matches!(class, "Motor6D" | "AnimationConstraint" | "Bone") {
        return true;
    }
    // Avatar/mesh asset properties not in Roblox's Team Create replication schema.
    if (matches!(class, "WrapTarget" | "WrapLayer" | "BaseWrap") && name == "HSRContent")
        || (class == "SpecialMesh" && matches!(name, "LODX" | "LODY"))
    {
        return true;
    }
    let has_wire_alias = rustudio_net::writer::wire_name_for(class, name) != name;
    let db = rustudio_core::doc::db();
    if let Some(cls) = db.classes.get(class) {
        if let Some(p) = db.superclasses_iter(cls).find_map(|c| c.properties.get(name)) {
            if !has_wire_alias
                && !matches!(name, "Source" | "ScriptGuid")
                && p.tags.contains(&PropertyTag::NotReplicated)
            {
                return true;
            }
            if !matches!(p.kind, PropertyKind::Canonical { serialization: PropertySerialization::DoesNotSerialize }) {
                return false;
            }
            return p.tags.contains(&PropertyTag::NotScriptable);
        }
    }
    if !has_wire_alias {
        if let Some(api) = rustudio_core::api::get() {
            if let Some((_, m)) = api.lookup(class, name) {
                return m.kind == rustudio_core::api::Kind::Property
                    && m.not_replicated
                    && !m.can_load
                    && !m.can_save;
            }
        }
    }
    false
}

/// `game.Workspace.Model.Part` (or `(removed) Part`).
pub fn path(doc: &Document, r: Ref) -> String {
    let root = doc.dom.root_ref();
    let mut names = Vec::new();
    let mut current = r;
    while let Some(inst) = doc.dom.get_by_ref(current) {
        if current == root {
            return names.into_iter().rev().collect::<Vec<_>>().join(".");
        }
        names.push(inst.name.clone());
        current = inst.parent();
    }
    let name = names.into_iter().rev().collect::<Vec<_>>().join(".");
    if name.is_empty() { format!("(removed instance {r:?})") } else { format!("(removed) {name}") }
}

/// Studio may create services locally when a plugin calls GetService.
/// Their presence in the schema does not make them valid NewObject edits.
/// Keep session-only services and detached plugin trees local.
/// Workspace.CurrentCamera when it is a camera the server doesn't have
/// (made locally on join, as Studio makes its own).
pub fn local_camera(doc: &Document, model: &LiveModel) -> Option<Ref> {
    let ws = doc.workspace()?;
    match doc.prop(ws, "CurrentCamera") {
        Some(Variant::Ref(c)) if doc.exists(c) && model.server_id(c).is_none() && doc.class_of(c).is_some_and(|k| k == "Camera") => Some(c),
        _ => None,
    }
}

pub fn is_local_live_instance(doc: &Document, model: &LiveModel, reference: Ref) -> bool {
    use rbx_reflection::ClassTag;

    // Studio's edit camera (Workspace.CurrentCamera) is each client's own:
    // the server never sends one, and it is never sent.
    if let Some(cam) = local_camera(doc, model) {
        if reference == cam || doc.is_ancestor(cam, reference) {
            return true;
        }
    }

    let mut current = reference;
    while let Some(instance) = doc.dom.get_by_ref(current) {
        if instance.parent().is_none() {
            return instance.class.as_str() == "Plugin";
        }
        let class = instance.class.as_str();
        // Native Roblox Studio 3D Comments (`WorkspaceAnnotation` / `Annotation`)
        // under `AnnotationsService` replicate via dedicated `AnnotationsService`
        // RPCs (`AnnotationAdded` / `AnnotationEdited` / `AnnotationResolved` /
        // `AnnotationDeleted`) rather than generic DOM journal replication.
        if matches!(class, "Annotation" | "WorkspaceAnnotation" | "AnnotationsService") {
            return true;
        }
        if instance.parent() == doc.dom.root_ref() {
            if rustudio_core::doc::UNSAVED_SERVICES.contains(&class) {
                return true;
            }
            return model.server_id(current).is_none()
                && rustudio_core::doc::db().classes.get(class).is_some_and(|descriptor| {
                    descriptor.tags.contains(&ClassTag::Service)
                        && (current == reference || descriptor.tags.contains(&ClassTag::NotReplicated))
                });
        }
        // Non-replicated classes (e.g. Camera / Accessory.ThumbnailCamera) and
        // anything parented beneath them are never sent to the Team Create server.
        if model.server_id(current).is_none()
            && rustudio_core::doc::db()
                .classes
                .get(class)
                .is_some_and(|descriptor| descriptor.tags.contains(&ClassTag::NotReplicated))
        {
            return true;
        }
        current = instance.parent();
    }
    false
}

pub fn live_value(value: &Variant, model: &LiveModel) -> Option<PropValue> {
    use rbx_types::Variant as V;
    use rustudio_net::replicator::PropValue as P;
    Some(match value {
        V::Bool(v) => P::Bool(*v), V::Int32(v) => P::Int(*v as i64), V::Int64(v) => P::Int(*v),
        V::Float32(v) => P::Float(*v as f64), V::Float64(v) => P::Float(*v),
        V::Enum(v) => P::Enum(v.to_u32()), V::String(v) => P::String(v.clone()),
        V::BinaryString(v)=>P::BinaryString(v.clone().into_vec()),
        V::Attributes(v)=>{let mut bytes=Vec::new();v.to_writer(&mut bytes).ok()?;P::BinaryString(bytes)},
        V::SharedString(v) => P::SharedString(v.data().to_vec()),
        V::Color3(v) => P::Color3([v.r, v.g, v.b]), V::Color3uint8(v) => P::Color3uint8([v.r, v.g, v.b]),
        V::Vector2(v) => P::Vector2([v.x, v.y]), V::Vector3(v) => P::Vector3([v.x, v.y, v.z]),
        V::CFrame(v) => P::CFrame { pos: [v.position.x, v.position.y, v.position.z], rot: [v.orientation.x.x, v.orientation.x.y, v.orientation.x.z, v.orientation.y.x, v.orientation.y.y, v.orientation.y.z, v.orientation.z.x, v.orientation.z.y, v.orientation.z.z] },
        V::Ref(v) if v.is_none() => P::Ref(None), V::Ref(v) => P::Ref(Some(model.server_id(*v)?)),
        other => rustudio_net::model::typed_value(other)?,
    })
}

/// Applies incoming Team Create `0x8d` terrain chunks to `Terrain.SmoothGrid`
/// via `terrain_store::Shared`.
pub(crate) fn write_live_terrain(
    inst: &mut rbx_dom_weak::Instance,
    lods: &mut HashMap<[i32; 3], u8>,
    shared: &mut Option<std::sync::Arc<rustudio_core::terrain_store::Shared>>,
    chunks: impl IntoIterator<Item = rustudio_net::replicator::TerrainChunk>,
) -> usize {
    use rustudio_core::terrain::Voxels;
    use rustudio_core::terrain_store::{stand_in_of, Shared};

    let property = rbx_dom_weak::ustr("SmoothGrid");
    let had_lods = !lods.is_empty();
    let inst_matches_shared = had_lods
        && match (inst.properties.get(&property), shared.as_ref()) {
            (Some(rbx_types::Variant::BinaryString(bytes)), Some(current)) => {
                stand_in_of(bytes.as_ref()).is_some_and(|(id, _)| id == current.id())
            }
            _ => false,
        };
    let mut boxes = Vec::new();
    let applied = collect_live_terrain_boxes(lods, chunks, &mut boxes);
    if applied == 0 {
        return 0;
    }
    let grid = if !had_lods {
        shared.insert(Shared::new())
    } else if !inst_matches_shared {
        let existing = match inst.properties.get(&property) {
            Some(rbx_types::Variant::BinaryString(bytes)) => {
                Voxels::decode(bytes.as_ref()).unwrap_or_else(|_| Voxels::empty())
            }
            _ => Voxels::empty(),
        };
        shared.insert(Shared::from_voxels(existing))
    } else {
        shared.get_or_insert_with(Shared::new)
    };
    let wrote = grid.write_boxes(boxes);
    if !had_lods || !inst_matches_shared || wrote {
        inst.properties.insert(property, rbx_types::Variant::BinaryString(grid.stand_in().into()));
    }
    applied
}

/// Filters incoming terrain chunks by LOD/authority and collapses each
/// run into world-space half-open voxel boxes `(lo, hi, raw)`.
pub(crate) fn collect_live_terrain_boxes(
    lods: &mut HashMap<[i32; 3], u8>,
    chunks: impl IntoIterator<Item = rustudio_net::replicator::TerrainChunk>,
    out: &mut Vec<([i32; 3], [i32; 3], (u8, u8, u16))>,
) -> usize {
    use rustudio_core::terrain::{material_name, WATER};
    use rustudio_net::replicator::TerrainRun;

    let mut applied = 0;
    for mut chunk in chunks {
        let authoritative = chunk.runs.is_empty() || matches!(chunk.mode, None | Some(2));
        let selected = (authoritative || lods.get(&chunk.origin).is_none_or(|lod| chunk.lod <= *lod))
            && chunk.runs.iter().all(|run| material_name(run.material) != "Unknown");
        if !selected {
            continue;
        }
        lods.insert(chunk.origin, chunk.lod);
        applied += 1;
        if chunk.runs.is_empty() {
            chunk.runs.push(TerrainRun {
                length: 1 << (3 * chunk.size_log2),
                material: 0,
                occupancy: 0,
                water: 0,
            });
        }
        let edge = 1i32 << chunk.size_log2;
        let scale = 1i32 << chunk.lod;
        let cells_total = edge * edge * edge;
        let mut index = 0i32;
        for run in chunk.runs {
            let water = if run.material > WATER && run.occupancy != 255 { run.water } else { 0 };
            let raw = if run.material == 0 { (0, 0, 0) } else { (run.material, run.occupancy, water) };
            let mut rem = i32::from(run.length).min(cells_total.saturating_sub(index));
            let mut pos = index;
            while rem > 0 {
                let x = pos % edge;
                let y = pos / (edge * edge);
                let z = (pos / edge) % edge;
                let (l_lo, l_hi, step) = if x == 0 && z == 0 && rem >= edge * edge {
                    let dy = (rem / (edge * edge)).min(edge - y);
                    (
                        [0, y * scale, 0],
                        [edge * scale, (y + dy) * scale, edge * scale],
                        dy * edge * edge,
                    )
                } else if x == 0 && rem >= edge {
                    let dz = (rem / edge).min(edge - z);
                    (
                        [0, y * scale, z * scale],
                        [edge * scale, (y + 1) * scale, (z + dz) * scale],
                        dz * edge,
                    )
                } else {
                    let dx = rem.min(edge - x);
                    (
                        [x * scale, y * scale, z * scale],
                        [(x + dx) * scale, (y + 1) * scale, (z + 1) * scale],
                        dx,
                    )
                };
                if chunk.boxes.is_empty() {
                    out.push((
                        [chunk.origin[0] + l_lo[0], chunk.origin[1] + l_lo[1], chunk.origin[2] + l_lo[2]],
                        [chunk.origin[0] + l_hi[0], chunk.origin[1] + l_hi[1], chunk.origin[2] + l_hi[2]],
                        raw,
                    ));
                } else {
                    for &(min, max) in &chunk.boxes {
                        let c_lo = [
                            l_lo[0].max(i32::from(min[0])),
                            l_lo[1].max(i32::from(min[1])),
                            l_lo[2].max(i32::from(min[2])),
                        ];
                        let c_hi = [
                            l_hi[0].min(i32::from(max[0])),
                            l_hi[1].min(i32::from(max[1])),
                            l_hi[2].min(i32::from(max[2])),
                        ];
                        if c_lo[0] < c_hi[0] && c_lo[1] < c_hi[1] && c_lo[2] < c_hi[2] {
                            out.push((
                                [chunk.origin[0] + c_lo[0], chunk.origin[1] + c_lo[1], chunk.origin[2] + c_lo[2]],
                                [chunk.origin[0] + c_hi[0], chunk.origin[1] + c_hi[1], chunk.origin[2] + c_hi[2]],
                                raw,
                            ));
                        }
                    }
                }
                pos += step;
                rem -= step;
            }
            index = index.saturating_add(i32::from(run.length));
        }
    }
    applied
}

fn encode_dirty_chunk_16(
    before: &rustudio_core::terrain::Voxels,
    after: &rustudio_core::terrain::Voxels,
    origin: [i32; 3],
) -> Option<rustudio_net::replicator::TerrainChunk> {
    use rustudio_net::replicator::{TerrainChunk, TerrainRun};

    let mut dirty = false;
    let mut all_air = true;
    let mut cells = [(0u8, 0u8, 0u16); 16 * 16 * 16];
    let mut idx = 0usize;
    for y in 0..16 {
        for z in 0..16 {
            for x in 0..16 {
                let v = [origin[0] + x, origin[1] + y, origin[2] + z];
                let a = after.get_raw(v);
                let b = before.get_raw(v);
                if a != b {
                    dirty = true;
                }
                if a.0 != 0 {
                    all_air = false;
                }
                cells[idx] = a;
                idx += 1;
            }
        }
    }
    if !dirty {
        return None;
    }
    let runs = if all_air {
        Vec::new()
    } else {
        let mut runs: Vec<TerrainRun> = Vec::new();
        let mut i = 0usize;
        while i < cells.len() {
            let (mat, occ, water) = cells[i];
            let (m, o, w) = if mat == 0 { (0, 0, 0) } else { (mat, occ, water) };
            if w > 0 {
                runs.push(TerrainRun { length: 1, material: m, occupancy: o, water: w });
                i += 1;
                continue;
            }
            let mut len = 1usize;
            while i + len < cells.len() && len < 256 {
                let (nm, no, nw) = cells[i + len];
                let next = if nm == 0 { (0, 0, 0) } else { (nm, no, nw) };
                if next != (m, o, 0) {
                    break;
                }
                len += 1;
            }
            runs.push(TerrainRun {
                length: len as u16,
                material: m,
                occupancy: o,
                water: 0,
            });
            i += len;
        }
        runs
    };
    Some(TerrainChunk {
        mode: None,
        origin,
        size_log2: 4,
        lod: 0,
        runs,
        boxes: Vec::new(),
    })
}

/// Diffs two `Voxels` grids only within the inclusive voxel box `(lo, hi)` into
/// changed 16×16×16 `TerrainChunk`s for fast mid-stroke 20 Hz streaming.
pub(crate) fn diff_terrain_chunks_in_box(
    before: &rustudio_core::terrain::Voxels,
    after: &rustudio_core::terrain::Voxels,
    lo: [i32; 3],
    hi: [i32; 3],
) -> Vec<rustudio_net::replicator::TerrainChunk> {
    let c_lo = lo.map(|c| c >> 4);
    let c_hi = hi.map(|c| c >> 4);
    let mut out = Vec::new();
    for cy in c_lo[1]..=c_hi[1] {
        for cz in c_lo[2]..=c_hi[2] {
            for cx in c_lo[0]..=c_hi[0] {
                let origin = [cx << 4, cy << 4, cz << 4];
                if let Some(chunk) = encode_dirty_chunk_16(before, after, origin) {
                    out.push(chunk);
                }
            }
        }
    }
    out
}

/// Diffs two `Voxels` grids into the minimal set of changed 16×16×16 (`size_log2 = 4`,
/// `lod = 0`) Roblox `TerrainChunk`s for outgoing `0x8d ClusterItem` replication.
pub(crate) fn diff_terrain_chunks(
    before: &rustudio_core::terrain::Voxels,
    after: &rustudio_core::terrain::Voxels,
) -> Vec<rustudio_net::replicator::TerrainChunk> {
    use std::collections::BTreeSet;

    let mut keys: BTreeSet<[i32; 3]> = BTreeSet::new();
    keys.extend(before.chunk_keys());
    keys.extend(after.chunk_keys());

    let mut out = Vec::new();
    for key in keys {
        if before.chunk_same_raw(after, key) {
            continue;
        }
        let base = key.map(|c| c << 5);
        for sy in 0..2 {
            for sz in 0..2 {
                for sx in 0..2 {
                    let origin = [base[0] + sx * 16, base[1] + sy * 16, base[2] + sz * 16];
                    if let Some(chunk) = encode_dirty_chunk_16(before, after, origin) {
                        out.push(chunk);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    use rustudio_net::model::LiveModel;

    #[test]
    fn live_journal_excludes_local_services_and_keeps_place_edits() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let run = dom.insert(root, InstanceBuilder::new("RunService"));
        let widgets = dom.insert(root, InstanceBuilder::new("PluginGuiService"));
        let widget = dom.insert(widgets, InstanceBuilder::new("Folder"));
        let plugin = dom.insert(Ref::none(), InstanceBuilder::new("Plugin"));
        let plugin_script = dom.insert(plugin, InstanceBuilder::new("Script"));
        let workspace = dom.insert(root, InstanceBuilder::new("Workspace"));
        let part = dom.insert(workspace, InstanceBuilder::new("Part"));
        let doc = Document::from_play_dom(dom, "Team Create".into());
        let mut model = LiveModel::new();
        model.bind_local(123, workspace);

        for reference in [run, widgets, widget, plugin, plugin_script] {
            assert!(is_local_live_instance(&doc, &model, reference));
        }
        for reference in [workspace, part] {
            assert!(!is_local_live_instance(&doc, &model, reference));
        }
    }

    /// A test place's reset: a rig copied from the live DataModel kept the
    /// server's streaming state. Creates carry the place's own values only.
    #[test]
    fn creates_leave_out_server_owned_state() {
        let (mut live, [server, ..]) = Live::new();
        live.start();
        let part = live.new_inst(
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("Size", rbx_types::Vector3::new(2.0, 1.0, 1.0))
                .with_property("NetworkOwnerV3", 2i32)
                .with_property("numExpectedDirectChildren", 6i32),
        );
        live.set_parent(part, server);
        let plan = live.plan();
        let Some(LiveOp::Create { props, .. }) = plan.ops.first() else { panic!("{:?}", kinds(&plan)) };
        let names: Vec<_> = props.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"Size"), "{names:?}");
        assert!(!names.contains(&"NetworkOwnerV3") && !names.contains(&"numExpectedDirectChildren"), "{names:?}");
        assert!(plan.skipped.is_empty(), "{:?}", plan.skipped);
        assert!(!server_owned("Part", "Size") && !server_owned("Script", "Source"));
    }

    /// Two copies of one script made by Clone() go out with different
    /// ScriptGuids; one keeps the original.
    #[test]
    fn copies_sharing_a_script_guid_get_fresh_ones() {
        let (mut live, [server, ..]) = Live::new();
        live.start();
        let guid = "{FC4009F0-1F59-4E83-8D70-0C5E9E5357A7}";
        let a = live.new_inst(InstanceBuilder::new("Script").with_name("Respawn").with_property("ScriptGuid", guid));
        let b = live.new_inst(InstanceBuilder::new("Script").with_name("Respawn").with_property("ScriptGuid", guid));
        live.set_parent(a, server);
        live.set_parent(b, server);
        let rustudio_core::doc::Marks::Some(marks) = live.doc.marks_for(rustudio_core::doc::Reader::TeamCreate) else { panic!() };
        renew_shared_script_guids(&mut live.doc, &live.model, &marks);
        let g = |r| live.doc.prop(r, "ScriptGuid");
        assert_ne!(g(a), g(b));
        assert!(g(a) == Some(Variant::String(guid.into())) || g(b) == Some(Variant::String(guid.into())));
        let Some(Variant::String(other)) = [g(a), g(b)].into_iter().flatten().find(|v| *v != Variant::String(guid.into())) else { panic!() };
        assert!(other.len() == 38 && other.starts_with('{') && other.as_bytes()[15] == b'4', "{other}");
    }

    /// A test place's rig: references never ride in a create (any Ref in a
    /// NewObject resets the session); they follow every create, so a
    /// Model's PrimaryPart can name a child created after it.
    #[test]
    fn references_follow_the_creates() {
        let (mut live, [server, ..]) = Live::new();
        live.start();
        let rig = live.new_inst(InstanceBuilder::new("Model").with_name("Rig"));
        let root = live.doc.dom.insert(rig, InstanceBuilder::new("Part").with_name("HumanoidRootPart"));
        let torso = live.doc.dom.insert(rig, InstanceBuilder::new("Part").with_name("Torso"));
        let joint = live.doc.dom.insert(root, InstanceBuilder::new("Motor6D").with_name("RootJoint"));
        live.doc.dom.get_by_ref_mut(rig).unwrap().properties.insert("PrimaryPart".into(), Variant::Ref(root));
        let j = live.doc.dom.get_by_ref_mut(joint).unwrap();
        j.properties.insert("Part0".into(), Variant::Ref(root));
        j.properties.insert("Part1".into(), Variant::Ref(torso));
        live.set_parent(rig, server);
        let plan = live.plan();
        assert!(plan.unsynced.is_empty(), "{:?}", plan.unsynced);
        let creates = plan.ops.iter().take_while(|op| matches!(op, LiveOp::Create { .. })).count();
        assert_eq!(creates, 4, "{:?}", kinds(&plan));
        for op in &plan.ops[..creates] {
            let LiveOp::Create { props, .. } = op else { unreachable!() };
            assert!(props.iter().all(|(_, v)| !matches!(v, PropValue::Ref(_))), "{props:?}");
        }
        let id = |r| live.model.server_id(r).unwrap();
        let mut refs: Vec<(String, u64, Option<u64>)> = plan.ops[creates..].iter().map(|op| match op {
            LiveOp::Property { id, name, value: PropValue::Ref(target), .. } => (name.clone(), *id, *target),
            other => panic!("{other:?}"),
        }).collect();
        refs.sort();
        assert_eq!(refs, vec![
            ("Part0".into(), id(joint), Some(id(root))),
            ("Part1".into(), id(joint), Some(id(torso))),
            ("PrimaryPart".into(), id(rig), Some(id(root))),
        ]);
    }

    struct Live {
        doc: Document,
        model: LiveModel,
        next: u64,
    }

    impl Live {
        /// game.ServerScriptService.Server.{A (with child Config), B} on the server.
        fn new() -> (Self, [Ref; 4]) {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            let sss = dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"));
            let server = dom.insert(sss, InstanceBuilder::new("Folder").with_name("Server"));
            let a = dom.insert(server, InstanceBuilder::new("ModuleScript").with_name("A").with_property("Source", "return 1"));
            let config = dom.insert(a, InstanceBuilder::new("Configuration").with_name("Config"));
            let doc = Document::from_play_dom(dom, "Team Create".into());
            let mut model = LiveModel::new();
            for (id, r) in [(0xd, root), (0x10, sss), (0x11, server), (0x12, a), (0x13, config)] {
                model.bind_local(id, r);
            }
            (Live { doc, model, next: (8 << 32) | 1 }, [server, a, config, root])
        }

        fn plan(&mut self) -> Plan {
            let rustudio_core::doc::Marks::Some(marks) = self.doc.marks_for(rustudio_core::doc::Reader::TeamCreate) else {
                panic!("the journal overflowed");
            };
            let next = &mut self.next;
            plan(&self.doc, &mut self.model, &marks, &mut || {
                *next += 1;
                Ok(*next)
            })
        }

        fn start(&mut self) {
            let _ = self.doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
        }

        fn new_inst(&mut self, builder: InstanceBuilder) -> Ref {
            let r = self.doc.dom.insert(Ref::none(), builder);
            self.doc.mark_tree(r);
            r
        }

        fn set_parent(&mut self, r: Ref, parent: Ref) {
            self.doc.dom.transfer_within(r, parent);
            self.doc.mark_tree(r);
        }
    }

    fn kinds(plan: &Plan) -> Vec<String> {
        plan.ops
            .iter()
            .map(|op| match op {
                LiveOp::Create { props, .. } => format!(
                    "create {}",
                    props.iter().find(|(n, _)| n == "Name").map_or("?".into(), |(_, v)| format!("{v:?}"))
                ),
                LiveOp::Reparent { id, parent, .. } => format!("move {id:#x} -> {parent:#x}"),
                LiveOp::Property { name, .. } => format!("prop {name}"),
                LiveOp::Source { id, .. } => format!("source {id:#x}"),
                LiveOp::Delete { id, .. } => format!("delete {id:#x}"),
                LiveOp::Terrain { id, .. } => format!("terrain {id:#x}"),
            })
            .collect()
    }

    /// The Place A push: a script is replaced in one frame by a new one of the
    /// same name (the old one's children moved into it), the old one
    /// Destroyed (left parentless in the document). The new script is
    /// created, the child moved into it, and only then the old one deleted.
    #[test]
    fn a_script_replaced_in_one_frame_is_created_moved_into_and_deleted() {
        let (mut live, [server, a, config, _]) = Live::new();
        live.start();
        let n = live.new_inst(InstanceBuilder::new("ModuleScript").with_name("A").with_property("Source", "return 2"));
        live.set_parent(config, n);
        live.set_parent(n, server);
        live.set_parent(a, Ref::none()); // Destroy
        let plan = live.plan();
        assert!(plan.unsynced.is_empty(), "{:?}", plan.unsynced);
        let new_id = live.model.server_id(n).unwrap();
        assert_eq!(
            kinds(&plan),
            [r#"create String("A")"#.to_string(), format!("move 0x13 -> {new_id:#x}"), "delete 0x12".into()]
        );
        assert!(matches!(&plan.ops[0], LiveOp::Create { parent: 0x11, props, .. }
            if props.iter().any(|(n, v)| n == "Source" && *v == PropValue::String("return 2".into()))));
        assert_eq!(live.model.server_id(a), None, "the old script's referent is forgotten");
        assert_eq!(live.model.server_id(config), Some(0x13), "the moved child keeps its own");
    }

    /// Instance.new, children parented bottom-up, the root last: one create
    /// tree from the root, parents first, whatever order the marks came in.
    #[test]
    fn a_tree_built_bottom_up_is_created_top_down() {
        let (mut live, [server, ..]) = Live::new();
        live.start();
        let folder = live.new_inst(InstanceBuilder::new("Folder").with_name("Kit"));
        let sub = live.new_inst(InstanceBuilder::new("Folder").with_name("Sub"));
        let leaf = live.new_inst(InstanceBuilder::new("ModuleScript").with_name("Leaf"));
        live.set_parent(leaf, sub);
        live.set_parent(sub, folder);
        live.set_parent(folder, server);
        let plan = live.plan();
        assert!(plan.unsynced.is_empty(), "{:?}", plan.unsynced);
        assert_eq!(kinds(&plan), [r#"create String("Kit")"#, r#"create String("Sub")"#, r#"create String("Leaf")"#]);
        let id = |r| live.model.server_id(r).unwrap();
        let parents: Vec<u64> = plan.ops.iter().map(|op| match op { LiveOp::Create { parent, .. } => *parent, _ => 0 }).collect();
        assert_eq!(parents, [0x11, id(folder), id(sub)]);
    }

    /// Defaults are not sent (the server's NewObject omits them too); a value
    /// with no wire form drops only itself.
    #[test]
    fn creates_carry_only_non_default_properties() {
        let (mut live, [server, ..]) = Live::new();
        live.start();
        let local = live.new_inst(
            InstanceBuilder::new("LocalScript")
                .with_name("Hud")
                .with_property("Source", "print(1)")
                .with_property("Disabled", false)
                .with_property("RunContext", rbx_types::Enum::from_u32(0)),
        );
        live.set_parent(local, server);
        let plan = live.plan();
        let LiveOp::Create { props, .. } = &plan.ops[0] else { panic!("{plan:?}") };
        let names: Vec<_> = props.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Name", "Source"]);
        let off = live.new_inst(InstanceBuilder::new("LocalScript").with_name("Off").with_property("Disabled", true));
        live.set_parent(off, server);
        let plan = live.plan();
        let LiveOp::Create { props, .. } = &plan.ops[0] else { panic!("{plan:?}") };
        assert!(props.iter().any(|(n, v)| n == "Disabled" && *v == PropValue::Bool(true)));
    }

    /// Parent = nil and Explorer deletes (to the undo limbo) both delete;
    /// a child is deleted before its parent; putting it back recreates it.
    #[test]
    fn removed_instances_are_deleted_deepest_first_and_recreated_on_return() {
        let (mut live, [server, a, config, _]) = Live::new();
        live.start();
        live.set_parent(config, Ref::none());
        live.set_parent(a, Ref::none());
        let plan = live.plan();
        assert_eq!(kinds(&plan), ["delete 0x13", "delete 0x12"]);
        live.set_parent(a, server);
        let plan = live.plan();
        assert_eq!(kinds(&plan), [r#"create String("A")"#]);
        assert!(live.model.server_id(a).is_some_and(|id| id != 0x12));
    }

    /// A new tree under ReplicatedFirst, which the editor made itself: it
    /// binds to the server's listed service and the tree is created there.
    /// (A join makes every listed service in the model's own tree, which
    /// becomes the document: this is a service listed with no instance.)
    #[test]
    fn a_local_service_the_server_lists_is_bound() {
        let (mut live, _) = Live::new();
        live.model.apply(rustudio_net::replicator::RepOp::Services(vec![(0x2110, "ReplicatedFirst".into())]));
        let made = live.model.reference(0x2110).expect("the model makes the listed service");
        live.model.unbind(made);
        let root = live.doc.dom.root_ref();
        let rf = live.doc.dom.insert(root, InstanceBuilder::new("ReplicatedFirst").with_name("ReplicatedFirst"));
        live.start();
        let first = live.new_inst(InstanceBuilder::new("Folder").with_name("First"));
        live.set_parent(first, rf);
        let plan = live.plan();
        assert!(plan.unsynced.is_empty(), "{:?}", plan.unsynced);
        assert!(matches!(&plan.ops[..], [LiveOp::Create { parent: 0x2110, .. }]), "{plan:?}");
    }

    /// A tree under a local-only parent is reported, not sent.
    #[test]
    fn a_tree_under_a_parent_the_server_lacks_is_reported() {
        let (mut live, _) = Live::new();
        let root = live.doc.dom.root_ref();
        let rf = live.doc.dom.insert(root, InstanceBuilder::new("ReplicatedFirst").with_name("ReplicatedFirst"));
        live.start();
        let first = live.new_inst(InstanceBuilder::new("Folder").with_name("First"));
        live.set_parent(first, rf);
        let plan = live.plan();
        assert!(plan.ops.is_empty());
        assert_eq!(plan.unsynced.len(), 1);
        assert!(plan.unsynced[0].1.starts_with("ReplicatedFirst.First"), "{:?}", plan.unsynced);
    }

    /// Place A's LocalMapAssets: a new script was given the folder's referent (a
    /// reused scope), so the folder lost it and its Destroy() went nowhere.
    /// Now the allocator skips taken referents, and a removed instance that
    /// lost its referent is reported instead of silently kept.
    #[test]
    fn taken_referents_are_skipped_and_lost_instances_reported() {
        let (mut live, [server, a, _, _]) = Live::new();
        live.start();
        // The session's allocator hands out 0x12, A's referent, first.
        let mut ids = vec![0x40u64, 0x12];
        let n = live.new_inst(InstanceBuilder::new("ModuleScript").with_name("New"));
        live.set_parent(n, server);
        let rustudio_core::doc::Marks::Some(marks) = live.doc.marks_for(rustudio_core::doc::Reader::TeamCreate) else { panic!() };
        let plan = plan(&live.doc, &mut live.model, &marks, &mut || Ok(ids.pop().unwrap()));
        assert!(matches!(&plan.ops[..], [LiveOp::Create { id: 0x40, .. }]), "{plan:?}");
        assert_eq!(live.model.server_id(a), Some(0x12), "A keeps its referent");

        // An instance that did lose its referent (a build before this fix).
        live.model.bind_local(0x12, n);
        assert!(live.model.lost_referent(a));
        live.set_parent(a, Ref::none());
        let plan = live.plan();
        assert!(plan.ops.is_empty(), "{plan:?}");
        assert_eq!(plan.unsynced.len(), 1);
        assert!(plan.unsynced[0].1.contains("still on the Team Create server"), "{:?}", plan.unsynced);
    }

    /// Built-in plugins write non-replicated runtime properties like
    /// `StarterGui.ProcessUserInput`; they must never be sent to Team Create
    /// (which would fail sync and block saving), while replicated properties
    /// that use a wire alias (`Size`, `Color`, `MaterialVariant`, `Sandboxed`…)
    /// must still be sent.
    #[test]
    fn non_replicated_runtime_properties_are_skipped_without_dropping_wire_aliases() {
        assert!(server_owned("StarterGui", "ProcessUserInput"));
        assert!(server_owned("WrapLayer", "Color"));
        for (class, prop) in [
            ("Part", "Size"),
            ("Part", "Color"),
            ("Part", "Shape"),
            ("Part", "MaterialVariant"),
            ("Part", "CollisionGroup"),
            ("MeshPart", "RenderFidelity"),
            ("MeshPart", "MeshId"),
            ("MeshPart", "TextureID"),
            ("Script", "Sandboxed"),
            ("Script", "Source"),
            ("Folder", "Attributes"),
            ("Frame", "Position"),
        ] {
            assert!(!server_owned(class, prop), "{class}.{prop} must replicate");
        }

        let (mut live, [.., root]) = Live::new();
        let sg = live.doc.dom.insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui"));
        live.model.bind_local(0x2444, sg);
        live.start();
        live.doc.set_props(
            "Plugin",
            vec![(sg, rbx_dom_weak::ustr("ProcessUserInput"), Variant::Bool(false))],
            None,
        );
        let plan = live.plan();
        assert!(plan.ops.is_empty(), "{:?}", plan.ops);
        assert!(plan.unsynced.is_empty(), "{:?}", plan.unsynced);
    }
}

#[cfg(test)]
mod studio_parity_tests {
    use super::*;

    /// One table for Names the wire leaves out, in both crates.
    #[test]
    fn default_name_tables_agree() {
        for class in rustudio_core::doc::db().classes.keys() {
            assert_eq!(rustudio_net::model::default_instance_name(class), rustudio_core::doc::default_instance_name(class), "{class}");
        }
    }

    /// The camera made on join (Studio's own) and CurrentCamera naming it are
    /// never sent to the server.
    #[test]
    fn the_local_camera_is_never_sent() {
        let mut doc = Document::empty();
        let root = doc.dom.root_ref();
        let ws = doc.dom.insert(root, rbx_dom_weak::InstanceBuilder::new("Workspace").with_name("Workspace"));
        let mut model = LiveModel::new();
        model.bind_local(13, root);
        model.bind_local(14, ws);
        let cam = doc.ensure_current_camera().unwrap();
        assert!(local_camera(&doc, &model) == Some(cam));
        let marks = vec![Mark::Tree(cam), Mark::Prop(ws, rbx_dom_weak::ustr("CurrentCamera")), Mark::Prop(cam, rbx_dom_weak::ustr("CFrame"))];
        let mut next = 100u64;
        let p = plan(&doc, &mut model, &marks, &mut || { next += 1; Ok(next) });
        assert!(p.ops.is_empty(), "{:?}", p.ops);
        assert!(p.unsynced.is_empty(), "{:?}", p.unsynced);
    }

    /// Offline repro of a live push: builds the project items named in
    /// RUSTUDIO_TC_REPRO_ITEMS (comma-separated paths) from the project at
    /// RUSTUDIO_TC_REPRO_PROJECT the way File Sync creates them, plans them,
    /// encodes them against the schema in the captured join stream at
    /// RUSTUDIO_TC_REPRO_STREAM and decodes each frame back. Prints every
    /// create: class, wire properties (name:type), bytes. Sends nothing.
    /// Offline: the creates one subtree of a place file (RUSTUDIO_TC_REPRO_RBXL,
    /// the first instance whose child is named RUSTUDIO_TC_REPRO_CHILD, or
    /// whose path is RUSTUDIO_TC_REPRO_PATH) turns into, encoded against the
    /// captured join stream's schema (RUSTUDIO_TC_REPRO_STREAM) and decoded
    /// back. Sends nothing.
    #[test]
    #[ignore = "needs a place file and a captured stream (env)"]
    fn repro_subtree_push_offline() {
        use rustudio_net::replicator::{Decoder, RepOp};
        let (Ok(file), Ok(stream)) = (std::env::var("RUSTUDIO_TC_REPRO_RBXL"), std::env::var("RUSTUDIO_TC_REPRO_STREAM")) else {
            return;
        };
        let data = std::fs::read(stream).unwrap();
        let mut dec = Decoder::new();
        let mut p = 7;
        while p + 4 <= data.len() && dec.schema.is_none() {
            let len = (u32::from_be_bytes(data[p..p + 4].try_into().unwrap()) & 0x7fff_ffff) as usize;
            let f = &data[p + 4..p + 4 + len];
            p += 4 + len;
            if !f.is_empty() {
                dec.decode_frame(f[0], &f[1..]);
            }
        }
        let schema = dec.schema.clone().unwrap();
        let mut doc = Document::open(std::path::Path::new(&file)).unwrap();
        let all = doc.subtree(doc.dom.root_ref());
        let top = match (std::env::var("RUSTUDIO_TC_REPRO_PATH"), std::env::var("RUSTUDIO_TC_REPRO_CHILD")) {
            (Ok(want), _) => all.iter().copied().find(|&r| path(&doc, r) == want),
            (_, Ok(child)) => all.iter().copied().find(|&r| {
                doc.dom.get_by_ref(r).unwrap().children().iter().any(|&c| doc.dom.get_by_ref(c).unwrap().name == child)
            }),
            _ => None,
        }
        .expect("no such instance");
        println!("subtree {} ({} instances)", path(&doc, top), doc.subtree(top).len());
        let inside: HashSet<Ref> = doc.subtree(top).into_iter().collect();
        let mut model = LiveModel::new();
        let mut next = 0x100u64;
        for r in all {
            if !inside.contains(&r) {
                next += 1;
                model.bind_local(next, r);
            }
        }
        let _ = doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
        doc.mark_tree(top);
        let rustudio_core::doc::Marks::Some(marks) = doc.marks_for(rustudio_core::doc::Reader::TeamCreate) else { panic!() };
        let mut next = (7u64 << 32) | 1;
        let plan = plan(&doc, &mut model, &marks, &mut || {
            next += 1;
            Ok(next)
        });
        for (_, line) in &plan.skipped {
            println!("SKIPPED {line}");
        }
        for (_, line) in &plan.unsynced {
            println!("UNSYNCED {line}");
        }
        for op in plan.ops {
            let (reference, class, frame, skipped) = match op {
                LiveOp::Create { reference, id, class, parent, props } => {
                    let (frame, skipped) = rustudio_net::writer::create_partial(&schema, id, &class, parent, &props).unwrap();
                    (reference, class, frame, skipped)
                }
                other => {
                    println!("OTHER {other:?}");
                    continue;
                }
            };
            let mut d = Decoder::new();
            d.schema = Some(schema.clone());
            let ops = d.decode_frame(frame[0], &frame[1..]);
            let wire: Vec<String> = match ops.first() {
                Some(RepOp::NewInstance { props, .. }) => props.iter().map(|(n, v)| format!("{n}={}", format!("{v:?}").chars().take(60).collect::<String>())).collect(),
                _ => vec![format!("DECODE FAILED {:?}", d.errors)],
            };
            println!("{} {class} {} bytes; wire: {}; writer skipped: {skipped:?}", path(&doc, reference), frame.len(), wire.join(" | "));
        }
    }

    #[test]
    fn not_replicated_camera_and_avatar_props_stay_local() {
        use rbx_dom_weak::InstanceBuilder;
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let mut model = LiveModel::new();
        model.bind_local(1, doc.dom.root_ref());
        model.bind_local(2, ws);
        let acc = doc.insert(ws, InstanceBuilder::new("Accessory").with_name("Hat"));
        let handle = doc.insert(acc, InstanceBuilder::new("Part").with_name("Handle"));
        let mesh = doc.insert(
            handle,
            InstanceBuilder::new("SpecialMesh")
                .with_name("Mesh")
                .with_property("LODX", Variant::Enum(rbx_types::Enum::from_u32(2)))
                .with_property("LODY", Variant::Enum(rbx_types::Enum::from_u32(2))),
        );
        let wrap = doc.insert(
            handle,
            InstanceBuilder::new("WrapTarget")
                .with_name("Wrap")
                .with_property("HSRContent", Variant::Content(rbx_types::Content::from_uri("rbxassetid://123"))),
        );
        let cam = doc.insert(
            acc,
            InstanceBuilder::new("Camera")
                .with_name("ThumbnailCamera")
                .with_property("CameraSubject", Variant::Ref(handle)),
        );
        let mut next = 100u64;
        let p = plan(&doc, &mut model, &[Mark::Tree(acc)], &mut || {
            next += 1;
            Ok(next)
        });
        assert!(p.unsynced.is_empty(), "{:?}", p.unsynced);
        assert!(p.skipped.is_empty(), "{:?}", p.skipped);
        assert!(model.server_id(cam).is_none(), "ThumbnailCamera must stay local");
        assert!(model.server_id(mesh).is_some());
        assert!(model.server_id(wrap).is_some());
        let mesh_op = p.ops.iter().find_map(|o| match o {
            LiveOp::Create { reference, props, .. } if *reference == mesh => Some(props),
            _ => None,
        }).unwrap();
        assert!(!mesh_op.iter().any(|(n, _)| n == "LODX" || n == "LODY"));
        let wrap_op = p.ops.iter().find_map(|o| match o {
            LiveOp::Create { reference, props, .. } if *reference == wrap => Some(props),
            _ => None,
        }).unwrap();
        assert!(!wrap_op.iter().any(|(n, _)| n == "HSRContent"));
    }

    #[test]
    fn lighting_clock_time_edits_replicate_time_of_day_once() {
        let mut doc = Document::new_place();
        let lighting = doc.find_child(doc.dom.root_ref(), "Lighting").unwrap();
        // Simulate Team Create join: Lighting holds only TimeOfDay.
        if let Some(inst) = doc.dom.get_by_ref_mut(lighting) {
            inst.properties.remove(&rbx_dom_weak::ustr("ClockTime"));
            inst.properties.insert(rbx_dom_weak::ustr("TimeOfDay"), Variant::String("07:36:00".into()));
        }
        let mut model = LiveModel::new();
        model.bind_local(1, doc.dom.root_ref());
        model.bind_local(2, lighting);

        // Slider drag path (`set_prop_live`).
        let _ = doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
        doc.set_prop_live(lighting, rbx_dom_weak::ustr("ClockTime"), Variant::Float32(9.0));
        let rustudio_core::doc::Marks::Some(marks) = doc.marks_for(rustudio_core::doc::Reader::TeamCreate) else { panic!() };
        let mut next = 100u64;
        let p = plan(&doc, &mut model, &marks, &mut || { next += 1; Ok(next) });
        assert!(p.unsynced.is_empty(), "{:?}", p.unsynced);
        let props: Vec<_> = p.ops.iter().filter_map(|o| match o {
            LiveOp::Property { class, name, value, .. } => Some((class.as_str(), name.as_str(), value.clone())),
            _ => None,
        }).collect();
        assert_eq!(props, vec![("Lighting", "TimeOfDay", PropValue::String("09:00:00".into()))]);

        // Even a bare ClockTime mark translates to TimeOfDay without sending ClockTime.
        let p2 = plan(&doc, &mut model, &[Mark::Prop(lighting, rbx_dom_weak::ustr("ClockTime"))], &mut || { next += 1; Ok(next) });
        assert!(p2.unsynced.is_empty(), "{:?}", p2.unsynced);
        let props2: Vec<_> = p2.ops.iter().filter_map(|o| match o {
            LiveOp::Property { class, name, value, .. } => Some((class.as_str(), name.as_str(), value.clone())),
            _ => None,
        }).collect();
        assert_eq!(props2, vec![("Lighting", "TimeOfDay", PropValue::String("09:00:00".into()))]);
    }

    #[test]
    fn twin_and_wire_aliased_properties_replicate_canonically() {
        use rbx_dom_weak::InstanceBuilder;
        use rbx_types::{BrickColor, ContentId, Enum, UDim};

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let lighting = doc.find_child(doc.dom.root_ref(), "Lighting").unwrap();

        let part = doc.insert(ws, InstanceBuilder::new("Part").with_name("P"));
        let script = doc.insert(ws, InstanceBuilder::new("Script").with_name("S"));
        let fire = doc.insert(part, InstanceBuilder::new("Fire").with_name("F"));
        let smoke = doc.insert(part, InstanceBuilder::new("Smoke").with_name("Sm"));
        let model_inst = doc.insert(ws, InstanceBuilder::new("Model").with_name("M"));
        let hum = doc.insert(model_inst, InstanceBuilder::new("Humanoid").with_name("H"));
        let truss = doc.insert(ws, InstanceBuilder::new("TrussPart").with_name("T"));
        let bc = doc.insert(model_inst, InstanceBuilder::new("BodyColors").with_name("BC"));
        let sg = doc.insert(ws, InstanceBuilder::new("ScreenGui").with_name("SG"));
        let corner = doc.insert(sg, InstanceBuilder::new("UICorner").with_name("UC"));
        let sky = doc.insert(lighting, InstanceBuilder::new("Sky").with_name("Sky"));
        let decal = doc.insert(part, InstanceBuilder::new("Decal").with_name("D"));
        let weld = doc.insert(part, InstanceBuilder::new("WeldConstraint").with_name("W"));

        let mut model = LiveModel::new();
        for (i, r) in [
            doc.dom.root_ref(), ws, lighting, part, script, fire, smoke, model_inst, hum, truss, bc, sg, corner, sky, decal, weld,
        ].into_iter().enumerate() {
            model.bind_local((i + 1) as u64, r);
        }

        let _ = doc.marks_for(rustudio_core::doc::Reader::TeamCreate);

        doc.set_prop_live(part, rbx_dom_weak::ustr("BrickColor"), Variant::BrickColor(BrickColor::BrightRed));
        doc.set_prop_live(script, rbx_dom_weak::ustr("Enabled"), Variant::Bool(false));
        doc.set_prop_live(fire, rbx_dom_weak::ustr("Heat"), Variant::Float32(15.0));
        doc.set_prop_live(fire, rbx_dom_weak::ustr("Size"), Variant::Float32(10.0));
        doc.set_prop_live(smoke, rbx_dom_weak::ustr("Opacity"), Variant::Float32(0.8));
        doc.set_prop_live(smoke, rbx_dom_weak::ustr("RiseVelocity"), Variant::Float32(4.0));
        doc.set_prop_live(smoke, rbx_dom_weak::ustr("Size"), Variant::Float32(3.0));
        doc.set_prop_live(model_inst, rbx_dom_weak::ustr("Scale"), Variant::Float32(2.0));
        doc.set_prop_live(hum, rbx_dom_weak::ustr("Health"), Variant::Float32(55.0));
        doc.set_prop_live(truss, rbx_dom_weak::ustr("Style"), Variant::Enum(Enum::from_u32(1)));
        doc.set_prop_live(bc, rbx_dom_weak::ustr("HeadColor"), Variant::BrickColor(BrickColor::BrightBlue));
        doc.set_prop_live(sg, rbx_dom_weak::ustr("IgnoreGuiInset"), Variant::Bool(true));
        doc.set_prop_live(corner, rbx_dom_weak::ustr("CornerRadius"), Variant::UDim(UDim::new(0.0, 12)));
        doc.set_prop_live(sky, rbx_dom_weak::ustr("SkyboxBk"), Variant::ContentId(ContentId::from("rbxassetid://999")));
        doc.set_prop_live(decal, rbx_dom_weak::ustr("Texture"), Variant::ContentId(ContentId::from("rbxassetid://888")));
        doc.set_prop_live(weld, rbx_dom_weak::ustr("Enabled"), Variant::Bool(false));

        let rustudio_core::doc::Marks::Some(marks) = doc.marks_for(rustudio_core::doc::Reader::TeamCreate) else { panic!() };
        let mut next = 100u64;
        let p = plan(&doc, &mut model, &marks, &mut || { next += 1; Ok(next) });
        assert!(p.unsynced.is_empty(), "{:?}", p.unsynced);

        let sent: Vec<(&str, &str)> = p.ops.iter().filter_map(|o| match o {
            LiveOp::Property { class, name, .. } => Some((class.as_str(), name.as_str())),
            _ => None,
        }).collect();

        for want in [
            ("Part", "Color"),
            ("Script", "Disabled"),
            ("Fire", "Heat"),
            ("Fire", "Size"),
            ("Smoke", "Opacity"),
            ("Smoke", "RiseVelocity"),
            ("Smoke", "Size"),
            ("Model", "Scale"),
            ("Humanoid", "Health_XML"),
            ("TrussPart", "Style"),
            ("BodyColors", "HeadColor3"),
            ("ScreenGui", "ScreenInsets"),
            ("UICorner", "TopLeftRadius"),
            ("UICorner", "TopRightRadius"),
            ("UICorner", "BottomLeftRadius"),
            ("UICorner", "BottomRightRadius"),
            ("Sky", "SkyboxBackContent"),
            ("Decal", "TextureContent"),
            ("WeldConstraint", "State"),
        ] {
            assert_eq!(
                sent.iter().filter(|&&x| x == want).count(),
                1,
                "expected {want:?} sent once; got {sent:?}"
            );
        }
        // None of the non-replicated legacy aliases should be sent directly.
        for forbidden in [
            ("Part", "BrickColor"),
            ("Script", "Enabled"),
            ("BodyColors", "HeadColor"),
            ("ScreenGui", "IgnoreGuiInset"),
            ("UICorner", "CornerRadius"),
            ("Sky", "SkyboxBk"),
            ("Decal", "Texture"),
            ("WeldConstraint", "Enabled"),
        ] {
            assert!(!sent.contains(&forbidden), "should not send non-replicated {forbidden:?}; got {sent:?}");
        }
        // Verify class-aware wire names for Fire/Smoke/Model/TrussPart/Humanoid.
        assert_eq!(rustudio_net::writer::wire_name_for("Fire", "Heat"), "heat_xml");
        assert_eq!(rustudio_net::writer::wire_name_for("Fire", "Size"), "size_xml");
        assert_eq!(rustudio_net::writer::wire_name_for("Part", "Size"), "size");
        assert_eq!(rustudio_net::writer::wire_name_for("Smoke", "Opacity"), "opacity_xml");
        assert_eq!(rustudio_net::writer::wire_name_for("Smoke", "RiseVelocity"), "riseVelocity_xml");
        assert_eq!(rustudio_net::writer::wire_name_for("Smoke", "Size"), "size_xml");
        assert_eq!(rustudio_net::writer::wire_name_for("Model", "Scale"), "ScaleFactor");
        assert_eq!(rustudio_net::writer::wire_name_for("TrussPart", "Style"), "style");
        assert_eq!(rustudio_net::writer::wire_name_for("Humanoid", "Health"), "Health_XML");
        assert_eq!(rustudio_net::writer::wire_name_for("Sound", "PlaybackSpeed"), "Pitch");
        assert!(!server_owned("Sound", "PlaybackSpeed"));
    }

    #[test]
    fn create_props_strips_materialized_default_base_properties() {
        let mut doc = Document::new_place();
        let ws = doc.find_child(doc.dom.root_ref(), "Workspace").unwrap();
        let mut model = LiveModel::new();
        model.bind_local(1, ws);

        let part = doc.insert(ws, rbx_dom_weak::InstanceBuilder::new("Part").with_name("PastedPart"));
        {
            let inst = doc.dom.get_by_ref_mut(part).unwrap();
            inst.properties.insert("Tags".into(), Variant::Tags(rbx_types::Tags::new()));
            inst.properties.insert("Attributes".into(), Variant::Attributes(rbx_types::Attributes::new()));
            inst.properties.insert("SourceAssetId".into(), Variant::Int64(-1));
            inst.properties.insert("Capabilities".into(), Variant::SecurityCapabilities(rbx_types::SecurityCapabilities::from_bits(0)));
            inst.properties.insert("DefinesCapabilities".into(), Variant::Bool(false));
            inst.properties.insert("CustomPhysicalProperties".into(), Variant::PhysicalProperties(rbx_types::PhysicalProperties::Default));
            inst.properties.insert("WorldPivotData".into(), Variant::OptionalCFrame(None));
            inst.properties.insert("Size".into(), Variant::Vector3(rbx_types::Vector3::new(6.0, 2.0, 4.0)));
        }
        let mut deferred = Vec::new();
        let mut skipped = Vec::new();
        let props = create_props(&doc, &model, part, &mut deferred, &mut skipped);
        let names: Vec<&str> = props.iter().map(|(n, _)| n.as_str()).collect();
        for forbidden in [
            "Tags",
            "Attributes",
            "SourceAssetId",
            "Capabilities",
            "DefinesCapabilities",
            "CustomPhysicalProperties",
            "WorldPivotData",
        ] {
            assert!(!names.contains(&forbidden), "default/empty {forbidden} should be stripped; got {names:?}");
        }
        assert!(names.contains(&"Size"), "non-default Size should be kept; got {names:?}");
    }

    #[test]
    fn server_owned_rejects_unique_id_and_history_id_and_create_props_normalizes_defaults() {
        assert!(server_owned("Part", "UniqueId"));
        assert!(server_owned("Part", "HistoryId"));
        assert!(server_owned("Script", "UniqueId"));
        assert!(server_owned("Frame", "HistoryId"));

        let mut doc = Document::new_place();
        let ws = doc.find_child(doc.dom.root_ref(), "Workspace").unwrap();
        let mut model = LiveModel::new();
        model.bind_local(1, ws);

        let part = doc.insert(ws, rbx_dom_weak::InstanceBuilder::new("Part").with_name("ClonedPart"));
        {
            let inst = doc.dom.get_by_ref_mut(part).unwrap();
            inst.properties.insert("UniqueId".into(), Variant::UniqueId(rbx_types::UniqueId::new(1, 2, 3)));
            inst.properties.insert("HistoryId".into(), Variant::UniqueId(rbx_types::UniqueId::new(4, 5, 6)));
            // Materialized default Medium stone grey (163, 162, 165) as Color3uint8.
            inst.properties.insert("Color".into(), Variant::Color3uint8(rbx_types::Color3uint8::new(163, 162, 165)));
            inst.properties.insert("formFactorRaw".into(), Variant::Enum(rbx_types::Enum::from_u32(1)));
            inst.properties.insert("formFactor".into(), Variant::Enum(rbx_types::Enum::from_u32(1)));
            inst.properties.insert("AttributesSerialize".into(), Variant::BinaryString(vec![1, 2, 3].into()));
        }
        let mut skipped = Vec::new();
        let mut deferred = Vec::new();
        let props = create_props(&doc, &model, part, &mut skipped, &mut deferred);
        let names: Vec<&str> = props.iter().map(|(n, _)| n.as_str()).collect();
        for forbidden in ["UniqueId", "HistoryId", "Color", "formFactorRaw", "formFactor", "AttributesSerialize"] {
            assert!(!names.contains(&forbidden), "{forbidden} should be omitted; got {names:?}");
        }
        assert!(skipped.is_empty(), "{skipped:?}");

        // Non-default Color3uint8 must still be emitted.
        doc.dom
            .get_by_ref_mut(part)
            .unwrap()
            .properties
            .insert("Color".into(), Variant::Color3uint8(rbx_types::Color3uint8::new(255, 0, 0)));
        let props2 = create_props(&doc, &model, part, &mut skipped, &mut deferred);
        assert!(props2.iter().any(|(n, _)| n == "Color"), "non-default Color must be emitted; got {props2:?}");
    }

    #[test]
    #[ignore = "needs a project and a captured stream (env)"]
    fn repro_live_push_offline() {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        use rustudio_net::replicator::{Decoder, RepOp};
        let (Ok(project), Ok(stream), Ok(items)) = (
            std::env::var("RUSTUDIO_TC_REPRO_PROJECT"),
            std::env::var("RUSTUDIO_TC_REPRO_STREAM"),
            std::env::var("RUSTUDIO_TC_REPRO_ITEMS"),
        ) else {
            return;
        };
        let data = std::fs::read(stream).unwrap();
        let mut dec = Decoder::new();
        let mut p = 7;
        while p + 4 <= data.len() && dec.schema.is_none() {
            let len = (u32::from_be_bytes(data[p..p + 4].try_into().unwrap()) & 0x7fff_ffff) as usize;
            let f = &data[p + 4..p + 4 + len];
            p += 4 + len;
            if !f.is_empty() {
                dec.decode_frame(f[0], &f[1..]);
            }
        }
        let schema = dec.schema.clone().unwrap();
        let (tree, _) = crate::mcp::project_apply::read(std::path::Path::new(&project)).unwrap();
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let mut doc = Document::from_play_dom(std::mem::replace(&mut dom, WeakDom::new(InstanceBuilder::new("DataModel"))), "repro".into());
        let mut model = LiveModel::new();
        model.bind_local(0xd, doc.dom.root_ref());
        let _ = root;
        let mut next = (7u64 << 32) | 1;
        for item in items.split(',') {
            let names: Vec<&str> = item.split('.').collect();
            let mut snap = &tree;
            let mut parent = doc.dom.root_ref();
            for (depth, name) in names.iter().enumerate() {
                snap = snap.children.iter().find(|c| c.name == *name).unwrap_or_else(|| panic!("{item}: no {name}"));
                if depth + 1 == names.len() {
                    break;
                }
                let existing = doc.dom.get_by_ref(parent).unwrap().children().iter().copied().find(|c| doc.dom.get_by_ref(*c).unwrap().name == *name);
                parent = existing.unwrap_or_else(|| {
                    let r = doc.dom.insert(parent, InstanceBuilder::new(snap.class.clone()).with_name(*name));
                    next += 1;
                    model.bind_local(0x1000 + next, r);
                    r
                });
            }
            let _ = doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
            crate::mcp::project_apply::create(&mut doc, parent, snap).unwrap();
            let rustudio_core::doc::Marks::Some(marks) = doc.marks_for(rustudio_core::doc::Reader::TeamCreate) else { panic!() };
            let plan = plan(&doc, &mut model, &marks, &mut || {
                next += 1;
                Ok(next)
            });
            for (_, line) in &plan.skipped {
                println!("SKIPPED {line}");
            }
            for op in plan.ops {
                let LiveOp::Create { reference, id, class, parent, props } = op else { continue };
                let (frame, skipped) = rustudio_net::writer::create_partial(&schema, id, &class, parent, &props).unwrap();
                let mut d = Decoder::new();
                d.schema = Some(schema.clone());
                let ops = d.decode_frame(frame[0], &frame[1..]);
                let wire: Vec<String> = match ops.first() {
                    Some(RepOp::NewInstance { props, .. }) => props.iter().map(|(n, v)| format!("{n}={}", format!("{v:?}").chars().take(48).collect::<String>())).collect(),
                    _ => vec![format!("DECODE FAILED {:?}", d.errors)],
                };
                println!("{} {class} {} bytes; wire: {}; writer skipped: {skipped:?}", path(&doc, reference), frame.len(), wire.join(" | "));
            }
        }
    }

    #[test]
    fn duplicate_materialized_empty_shared_strings_are_filtered() {
        let empty = Variant::SharedString(rbx_types::SharedString::new(Vec::new()));
        let non_empty = Variant::SharedString(rbx_types::SharedString::new(vec![1, 2, 3]));
        for prop in ["ModelMeshData", "PhysicalConfigData", "AeroMeshData", "MeshData", "MeshData2"] {
            assert!(is_materialized_default_base_prop(prop, &empty), "{prop} empty should be filtered");
            assert!(!is_materialized_default_base_prop(prop, &non_empty), "{prop} non-empty must be preserved");
        }
        assert!(is_materialized_default_base_prop("PrimaryPart", &Variant::Ref(Ref::none())));
        assert!(is_materialized_default_base_prop("NeedsPivotMigration", &Variant::Bool(false)));
        assert!(!is_materialized_default_base_prop("NeedsPivotMigration", &Variant::Bool(true)));
        assert!(is_materialized_default_base_prop(
            "ModelMeshSize",
            &Variant::Vector3(rbx_types::Vector3::new(0.0, 0.0, 0.0)),
        ));
        assert!(is_materialized_default_base_prop(
            "ModelMeshCFrame",
            &Variant::CFrame(rbx_types::CFrame::identity()),
        ));
    }
}
