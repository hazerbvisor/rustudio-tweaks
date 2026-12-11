//! Engine API domain: avatar. See crates/rustudio-engine/src/domains/mod.rs for the hook contract.
#![allow(unused_imports, unused_variables)]

use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::Ref;

use crate::runtime::*;

#[path = "avatar_props.rs"]
mod props;
#[path = "avatar_desc.rs"]
pub mod desc;
#[path = "avatar_rig.rs"]
mod rig;
#[path = "avatar_web.rs"]
pub mod web;
#[path = "avatar_face.rs"]
pub mod face;

pub const METHODS: &[(&str, &str)] = &[
    // HumanoidDescription (avatar_desc.rs)
    ("GetAccessories", "HumanoidDescription"),
    ("SetAccessories", "HumanoidDescription"),
    ("AddEmote", "HumanoidDescription"),
    ("RemoveEmote", "HumanoidDescription"),
    ("GetEmotes", "HumanoidDescription"),
    ("SetEmotes", "HumanoidDescription"),
    ("GetEquippedEmotes", "HumanoidDescription"),
    ("SetEquippedEmotes", "HumanoidDescription"),
    // HumanoidRigDescription / DigitsRigDescription (avatar_rig.rs)
    ("GetJoint", "HumanoidRigDescription"),
    ("GetJointFromName", "HumanoidRigDescription"),
    ("GetJointNames", "HumanoidRigDescription"),
    ("GetR15JointLabels", "HumanoidRigDescription"),
    ("GetR15JointNames", "HumanoidRigDescription"),
    ("GetR6JointNames", "HumanoidRigDescription"),
    ("SetJoint", "HumanoidRigDescription"),
    ("SetTposeAdjustment", "HumanoidRigDescription"),
    ("GetFingerControl", "DigitsRigDescription"),
    ("GetFingerTip", "DigitsRigDescription"),
    ("SetFingerControl", "DigitsRigDescription"),
    ("SetFingerTip", "DigitsRigDescription"),
    ("SetJoint", "DigitsRigDescription"),
    ("GetAccessoryType", "AvatarEditorService"),
];
pub const EVENTS: &[(&str, &str)] = &[
    ("PromptAllowInventoryReadAccessCompleted", "AvatarEditorService"),
    ("PromptCreateOutfitCompleted", "AvatarEditorService"),
    ("PromptDeleteOutfitCompleted", "AvatarEditorService"),
    ("PromptRenameOutfitCompleted", "AvatarEditorService"),
    ("PromptSaveAvatarCompleted", "AvatarEditorService"),
    ("PromptSetFavoriteCompleted", "AvatarEditorService"),
    ("PromptUpdateOutfitCompleted", "AvatarEditorService"),
    ("ApplyDescriptionFinished", "Humanoid"),
    ("EmoteTriggered", "Humanoid"),
    ("EmotesChanged", "HumanoidDescription"),
    ("EquippedEmotesChanged", "HumanoidDescription"),
    // avatar_apply.luau: ApplyDescription replacing or removing a Shirt / Pants.
    ("OutfitChanged", "BasePart"),
];
/// Methods written in Luau because they yield (installed into
/// `__rs_lua_methods` by `install`).
pub const LUA_METHODS: &[(&str, &str)] = &[
    // Humanoid:ApplyDescription family, GetAppliedInstance (avatar_apply.luau)
    ("ApplyDescription", "Humanoid"),
    ("ApplyDescriptionAsync", "Humanoid"),
    ("ApplyDescriptionReset", "Humanoid"),
    ("ApplyDescriptionResetAsync", "Humanoid"),
    ("PlayAvatarEffectAsync", "Humanoid"),
    ("GetAppliedInstance", "AccessoryDescription"),
    ("GetAppliedInstance", "MakeupDescription"),
    ("SetCageMeshContent", "WrapDeformer"),
    ("CreateEditableMeshAsync", "WrapDeformer"),
    ("GetDeformedCFrameAsync", "WrapDeformer"),
    ("CreateTextureInCageSpaceAsync", "WrapTarget"),
    ("CreateTextureInTargetSpaceAsync", "WrapTarget"),
    ("PrepareProjectionMeshDataAsync", "WrapTextureTransfer"),
    // AvatarEditorService / AvatarCreationService (avatar_aes.luau)
    ("PromptAllowInventoryReadAccess", "AvatarEditorService"),
    ("PromptCreateOutfit", "AvatarEditorService"),
    ("PromptDeleteOutfit", "AvatarEditorService"),
    ("PromptRenameOutfit", "AvatarEditorService"),
    ("PromptSaveAvatar", "AvatarEditorService"),
    ("PromptSetFavorite", "AvatarEditorService"),
    ("PromptUpdateOutfit", "AvatarEditorService"),
    ("CheckApplyDefaultClothing", "AvatarEditorService"),
    ("CheckApplyDefaultClothingAsync", "AvatarEditorService"),
    ("ConformToAvatarRules", "AvatarEditorService"),
    ("ConformToAvatarRulesAsync", "AvatarEditorService"),
    ("GetAvatarRules", "AvatarEditorService"),
    ("GetAvatarRulesAsync", "AvatarEditorService"),
    ("GetBatchItemDetails", "AvatarEditorService"),
    ("GetBatchItemDetailsAsync", "AvatarEditorService"),
    ("GetBundlesByAssetIdAsync", "AvatarEditorService"),
    ("GetFavorite", "AvatarEditorService"),
    ("GetFavoriteAsync", "AvatarEditorService"),
    ("GetHeadShapesAsync", "AvatarEditorService"),
    ("GetInventory", "AvatarEditorService"),
    ("GetInventoryAsync", "AvatarEditorService"),
    ("GetItemDetails", "AvatarEditorService"),
    ("GetItemDetailsAsync", "AvatarEditorService"),
    ("GetOutfitDetails", "AvatarEditorService"),
    ("GetOutfitDetailsAsync", "AvatarEditorService"),
    ("GetOutfits", "AvatarEditorService"),
    ("GetOutfitsAsync", "AvatarEditorService"),
    ("GetRecommendedAssets", "AvatarEditorService"),
    ("GetRecommendedAssetsAsync", "AvatarEditorService"),
    ("GetRecommendedBundles", "AvatarEditorService"),
    ("GetRecommendedBundlesAsync", "AvatarEditorService"),
    ("SearchCatalog", "AvatarEditorService"),
    ("SearchCatalogAsync", "AvatarEditorService"),
    ("GetValidationRules", "AvatarCreationService"),
    ("AutoSetupAvatarAsync", "AvatarCreationService"),
    ("GenerateAvatar2DPreviewAsync", "AvatarCreationService"),
    ("GenerateAvatarAsync", "AvatarCreationService"),
    ("GetBatchTokenDetailsAsync", "AvatarCreationService"),
    ("LoadAvatar2DPreviewAsync", "AvatarCreationService"),
    ("LoadGeneratedAvatarAsync", "AvatarCreationService"),
    ("PrepareAvatarForPreviewAsync", "AvatarCreationService"),
    ("PromptCreateAvatarAssetAsync", "AvatarCreationService"),
    ("PromptCreateAvatarAsync", "AvatarCreationService"),
    ("PromptCreateMakeupAsync", "AvatarCreationService"),
    ("PromptSelectAvatarGenerationImageAsync", "AvatarCreationService"),
    ("RequestAvatarGenerationSessionAsync", "AvatarCreationService"),
    ("ValidateUGCAccessoryAsync", "AvatarCreationService"),
    ("ValidateUGCBodyPartAsync", "AvatarCreationService"),
    ("ValidateUGCFullBodyAsync", "AvatarCreationService"),
];

fn class_of(lua: &Lua, r: Ref) -> Option<String> {
    lua.app_data_ref::<World>()?.d().class_of(r).map(|c| c.to_string())
}

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let class = class_of(lua, this)?;
    if class == "HumanoidDescription" && desc::METHODS.iter().any(|(m, _)| *m == name) {
        return Some(desc::call(lua, name, this, args));
    }
    if class == "AvatarEditorService" && name == "GetAccessoryType" {
        return Some(accessory_type(lua, args));
    }
    if matches!(class.as_str(), "HumanoidRigDescription" | "DigitsRigDescription") {
        if let Some(r) = rig::call(lua, &class, name, this, args) {
            return Some(r);
        }
    }
    None
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if class == "HumanoidDescription" && key == "NumberEmotesLoaded" {
        let n = match world(lua)?.d().prop(r, key) {
            Some(Variant::Int32(v)) => v as i64,
            Some(Variant::Int64(v)) => v,
            _ => 0,
        };
        return Ok(Some(crate::lua_int(n)));
    }
    if let Some(v) = props::prop_get(lua, r, class, key)? {
        return Ok(Some(v));
    }
    // A body part's id: its BodyPartDescription's, where it has one
    // (desc::note_body_part_write).
    if class == "HumanoidDescription" && matches!(key, "Head" | "Torso" | "LeftArm" | "RightArm" | "LeftLeg" | "RightLeg") {
        let id = desc::body_part_id(&world(lua)?.d().dom, r, key);
        return Ok(Some(Value::Number(id as f64)));
    }
    if class == "FaceControls" {
        if let Some(v) = face::prop_get(lua, r, key)? {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    if props::newindex(lua, r, class, key, value)? {
        return Ok(true);
    }
    // (the property itself is then written as usual)
    if class == "HumanoidDescription" && matches!(key, "Head" | "Torso" | "LeftArm" | "RightArm" | "LeftLeg" | "RightLeg") {
        desc::note_body_part_write(lua, r, key, value)?;
    }
    if class == "FaceControls" && face::newindex(lua, r, key, value)? {
        return Ok(true);
    }
    Ok(false)
}

pub fn write_acts(class: &str, key: &str) -> bool {
    (class == "HumanoidDescription" && matches!(key, "Head" | "Torso" | "LeftArm" | "RightArm" | "LeftLeg" | "RightLeg"))
        || props::write_acts(class, key)
        || (class == "FaceControls" && face::is_control(key))
}

/// AvatarEditorService:GetAccessoryType: the AccessoryType an accessory
/// AvatarAssetType becomes (Hat → Hat, HairAccessory → Hair, …), Unknown
/// for everything else (checked item by item against Studio).
fn accessory_type(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    let it = match args.get(1) {
        None | Some(Value::Nil) => return Err(rt_err("Argument 1 missing or nil")),
        Some(v) => match opt_ud::<crate::ltypes::LEnumItem>(v) {
            Some(e) if e.enum_type == "AvatarAssetType" => e,
            _ => match num(v).and_then(|n| crate::ltypes::LEnumItem::from_value("AvatarAssetType", n as u32)) {
                Some(e) => e,
                None => return Err(rt_err("Unable to cast value to AvatarAssetType")),
            },
        },
    };
    let name = if it.name == "Hat" {
        "Hat"
    } else {
        it.name.strip_suffix("Accessory").unwrap_or("Unknown")
    };
    let item = crate::ltypes::LEnumItem::from_name("AccessoryType", name)
        .or_else(|| crate::ltypes::LEnumItem::from_name("AccessoryType", "Unknown"))
        .ok_or_else(|| rt_err("Enum.AccessoryType missing"))?;
    Ok(MultiValue::from_iter([crate::ltypes::enum_value(lua, item)?]))
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(rig::Fingers::default());
    lua.set_app_data(face::Dirty::default());
    let web_fn = lua.create_function(|_, (method, url, body): (String, String, Option<String>)| {
        Ok(web::start(&method, url, body) as f64)
    })?;
    let poll_fn = lua.create_function(|lua, id: f64| {
        Ok(match web::poll(id as u64) {
            None => MultiValue::from_iter([Value::Boolean(false)]),
            Some(Ok((status, text))) => MultiValue::from_iter([
                Value::Boolean(true),
                Value::Number(status as f64),
                Value::String(lua.create_string(&text)?),
            ]),
            Some(Err(e)) => MultiValue::from_iter([Value::Nil, Value::String(lua.create_string(&e)?)]),
        })
    })?;
    let httperr = lua.create_function(|_, status: f64| Ok(web::http_error(status as u16)))?;
    let uid = lua.create_function(|_, ()| Ok(web::user_id() as f64))?;
    let is_client = lua.create_function(|lua, ()| Ok(world(lua)?.side == Side::Client))?;
    let fire = lua.create_function(|lua, args: MultiValue| {
        let mut it = args.into_iter();
        let inst = it.next().and_then(|v| opt_inst(&v)).ok_or_else(|| rt_err("fire: Instance expected"))?;
        let name = match it.next() {
            Some(Value::String(s)) => s.to_str()?.to_string(),
            _ => return Err(rt_err("fire: event name expected")),
        };
        world(lua)?.fire(inst, &name, it.collect());
        Ok(())
    })?;
    let create = lua.create_function(|lua, class: String| {
        let r = crate::runtime::ext::create_any(lua, &class)?;
        inst_value(lua, r)
    })?;
    let rules_fn: mlua::Function = lua
        .load(include_str!("avatar_rules.luau"))
        .set_name("=rustudio.avatar.rules")
        .call(())?;
    let warnf = lua.create_function(|lua, msg: String| {
        world(lua)?.output.push((rustudio_core::log::Level::Warn, msg));
        Ok(())
    })?;
    lua.load(include_str!("avatar_aes.luau"))
        .set_name("=rustudio.avatar")
        .call::<()>((web_fn, poll_fn, httperr, uid, is_client, fire, create, rules_fn, warnf))?;
    let fire = lua.create_function(|lua, args: MultiValue| {
        let mut it = args.into_iter();
        let inst = it.next().and_then(|v| opt_inst(&v)).ok_or_else(|| rt_err("fire: Instance expected"))?;
        let name = match it.next() {
            Some(Value::String(s)) => s.to_str()?.to_string(),
            _ => return Err(rt_err("fire: event name expected")),
        };
        world(lua)?.fire(inst, &name, it.collect());
        Ok(())
    })?;
    // Asset loads for ApplyDescription (yielding: Luau polls the worker).
    let load_start = lua.create_function(|_, (id, format): (f64, Option<String>)| {
        Ok(web::start_asset(id as u64, format) as f64)
    })?;
    let load_poll = lua.create_function(|lua, job: f64| {
        Ok(match web::poll_asset(job as u64) {
            None => MultiValue::from_iter([Value::Boolean(false)]),
            Some(Err(e)) => MultiValue::from_iter([Value::Nil, Value::String(lua.create_string(&e)?)]),
            Some(Ok(bytes)) => match rustudio_core::doc::Document::decode(&bytes) {
                Err(e) => MultiValue::from_iter([Value::Nil, Value::String(lua.create_string(&e)?)]),
                Ok(mut tmp) => {
                    let model = {
                        let mut w = world(lua)?;
                        let dom = &mut w.dm().dom;
                        let model = dom.insert(Ref::none(), rbx_dom_weak::InstanceBuilder::new("Model").with_name("Model"));
                        for c in tmp.root().children().to_vec() {
                            tmp.transfer(c, dom, model);
                        }
                        model
                    };
                    MultiValue::from_iter([inst_value(lua, model)?])
                }
            },
        })
    })?;
    // WrapDeformer's cage field (cage_rbf.rs): (reference cage, deformer
    // cage, mesh vertices, points) as flat x, y, z lists, all in cage space;
    // the points moved, or nil when the cages don't pair up.
    let wrap_rbf = lua.create_function(|lua, (rest, goal, mesh, pts): (Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>)| {
        let v = |f: &[f32]| -> Vec<glam::Vec3> { f.chunks_exact(3).map(|c| glam::Vec3::new(c[0], c[1], c[2])).collect() };
        match rustudio_core::cage_rbf::fit_points_near(&v(&rest), &v(&goal), &v(&mesh), &v(&pts)) {
            Some(out) => Ok(Value::Table(lua.create_sequence_from(out.iter().flat_map(|p| [p.x, p.y, p.z]))?)),
            None => Ok(Value::Nil),
        }
    })?;
    // Draw a part with an EditableMesh's snapshot (a WrapDeformer's result),
    // or with its own mesh again (nil): (part, mesh or nil, centre).
    let wrap_show = lua.create_function(|lua, (part, em, centre): (Value, Value, Value)| {
        let Some(part) = opt_inst(&part) else { return Ok(()) };
        let c = opt_ud::<crate::runtime::LVector3>(&centre).map(|v| v.0).unwrap_or(glam::Vec3::ZERO);
        crate::runtime::editable::show_mesh(lua, part, opt_inst(&em), c)
    })?;
    let wrap_bind = lua.create_function(|lua, (deformer, cage): (Value, Value)| {
        if let Some(d) = opt_inst(&deformer) {
            if let Ok(w) = world(lua) {
                crate::runtime::editable::bind_wrap_deformer(w.d().id, d, opt_inst(&cage));
            }
        }
        Ok(())
    })?;
    // A client's ApplyDescription on a Humanoid the server made: the error
    // Studio's Humanoid::setupApplyDescription raises (a network client,
    // server-created Humanoid), else nil.
    let server_made = lua.create_function(|lua, h: Value| {
        let w = world(lua)?;
        let made = opt_inst(&h).is_some_and(|r| w.side == Side::Client && w.server_humanoids.contains(&r));
        if !made {
            return Ok(None);
        }
        // (FFlagHumanoidApplyDescriptionErrorMessage, off in the player's
        // compiled-in defaults; Roblox's served client flags decide first)
        let newer = rustudio_core::client_flags::current()
            .and_then(|f| f.flag("HumanoidApplyDescriptionErrorMessage", 0))
            .unwrap_or_else(|| rustudio_core::engine_flags::engine_variable("HumanoidApplyDescriptionErrorMessage") == Some("true"));
        Ok(Some(if newer {
            "Humanoid::ApplyDescription() on a server-created Humanoid can only be called on the server"
        } else {
            "Humanoid::ApplyDescription() can only be called by the backend server"
        }))
    })?;
    let spawn_effect_played = lua.create_function(|lua, plr: Value| {
        let Some(r) = opt_inst(&plr) else { return Ok(()) };
        store_prop(lua, r, "InternalSpawnEffectPlayed", rbx_dom_weak::types::Variant::Bool(true))
    })?;
    let spawn_effects_enabled = lua.create_function(|lua, ()| {
        Ok(world(lua)?.d().spawn_effects_enabled())
    })?;
    let refresh: mlua::Function = lua
        .load(include_str!("avatar_apply.luau"))
        .set_name("=rustudio.avatar.apply")
        .call((
            server_made,
            fire,
            load_start,
            load_poll,
            wrap_rbf,
            wrap_show,
            wrap_bind,
            spawn_effect_played,
            spawn_effects_enabled,
            rustudio_core::mech::SPAWN_EFFECT_LIFETIME_S,
            rustudio_core::mech::SPAWN_EFFECT_DESTROY_DELAY_S,
        ))?;
    lua.set_named_registry_value("rs_wrap_deformer_refresh", refresh)?;
    Ok(())
}

pub fn step(lua: &Lua, _dt: f64) -> mlua::Result<()> {
    face::step(lua)?;
    let doc_id = match world(lua) {
        Ok(w) => w.d().id,
        Err(_) => return Ok(()),
    };
    let dirty = crate::runtime::editable::take_dirty_wrap_deformers(doc_id);
    if !dirty.is_empty() {
        if let Ok(refresh) = lua.named_registry_value::<mlua::Function>("rs_wrap_deformer_refresh") {
            for r in dirty {
                let alive = world(lua).is_ok_and(|w| w.d().exists(r));
                if alive {
                    if let Ok(inst) = inst_value(lua, r) {
                        let _ = refresh.call::<()>(inst);
                    }
                } else {
                    crate::runtime::editable::bind_wrap_deformer(doc_id, r, None);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::runtime::{RunMode, Runtime, World};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;

    /// OutfitChanged fires once per apply on each body part a removed Shirt /
    /// Pants covered, and on nothing when an apply leaves the clothing alone.
    #[test]
    fn outfit_changed_fires_on_the_parts_the_clothing_covered() {
        let mut d = Document::new_place();
        let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            sss,
            InstanceBuilder::new("Script").with_name("T").with_property(
                "Source",
                r##"
local char = Instance.new("Model"); char.Name = "Dummy"
for _, n in {"HumanoidRootPart", "Head", "Torso", "Left Arm", "Right Arm", "Left Leg", "Right Leg"} do
    local p = Instance.new("Part"); p.Name = n; p.Parent = char
end
local h = Instance.new("Humanoid"); h.RigType = Enum.HumanoidRigType.R6; h.Parent = char
char.Parent = workspace
local other = Instance.new("Part", workspace); other.Name = "Torso"
local log = {}
for _, p in {char.Head, char.Torso, char["Left Arm"], char["Right Arm"], char["Left Leg"], char["Right Leg"], char.HumanoidRootPart, other} do
    p.OutfitChanged:Connect(function(...) table.insert(log, p.Name .. ":" .. select("#", ...)) end)
end
local twice = 0
char.Torso.OutfitChanged:Connect(function() twice += 1 end)
local function flush() task.wait(); task.wait() end
-- Nothing applied yet, nothing changed.
flush()
assert(#log == 0, table.concat(log, ","))
-- An apply that leaves the (absent) clothing alone fires nothing.
h:ApplyDescription(Instance.new("HumanoidDescription"))
flush()
assert(#log == 0, "no-op apply fired: " .. table.concat(log, ","))
-- The character wears a Shirt only; a reset to no clothing removes it.
Instance.new("Shirt", char)
h:ApplyDescriptionReset(Instance.new("HumanoidDescription"))
flush()
table.sort(log)
assert(table.concat(log, ",") == "Left Arm:0,Right Arm:0,Torso:0", table.concat(log, ","))
assert(twice == 1, twice)
-- Shirt and Pants together: the torso once, every limb once.
log = {}
Instance.new("Shirt", char); Instance.new("Pants", char)
h:ApplyDescriptionReset(Instance.new("HumanoidDescription"))
flush()
table.sort(log)
assert(table.concat(log, ",") == "Left Arm:0,Left Leg:0,Right Arm:0,Right Leg:0,Torso:0", table.concat(log, ","))
assert(twice == 2, twice)
-- Applying the same (empty) outfit again: nothing to change.
log = {}
h:ApplyDescriptionReset(Instance.new("HumanoidDescription"))
flush()
assert(#log == 0 and twice == 2, table.concat(log, ","))
print("outfit-pass")
"##
                .to_string(),
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        for _ in 0..20 {
            rt.step(1.0 / 60.0);
        }
        let out = rt.leave().output;
        assert!(out.iter().any(|(_, t)| t.contains("outfit-pass")), "{out:?}");
    }
}
