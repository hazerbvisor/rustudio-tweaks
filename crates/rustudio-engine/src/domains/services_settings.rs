//! Settings roots (`GlobalSettings` / `UserSettings`) and settings service
//! defaults, writes, and `GetService` / `FindService` semantics.
//!
//! Adapted from `roblox-engine-emulator` (`src/services/settings.rs` &
//! `src/reflection.rs` `CAPABILITY_ONLY`).

use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Enum, Ref, Variant};
use rbx_dom_weak::ustr;

use crate::ltypes::LEnumItem;
use crate::runtime::*;
use crate::runtime::ext::cast_string_param;
use crate::runtime::security;

const GLOBAL_SERVICES: &[(&str, &str)] = &[
    ("GameSettings", "Game Options"),
    ("LuaSettings", "Lua"),
    ("DebugSettings", "Diagnostics"),
    ("PhysicsSettings", "Physics"),
    ("Studio", "Studio"),
    ("NetworkSettings", "Network"),
    ("RenderSettings", "Rendering"),
    ("TaskScheduler", "Task Scheduler"),
];

const USER_SERVICES: &[&str] = &["UserGameSettings"];

const PLUGIN_SETTINGS: &[&str] = &[
    "GameSettings",
    "DebugSettings",
    "PhysicsSettings",
    "RenderSettings",
    "Studio",
];

const ROOT_CLASSES: &[&str] = &[
    "GlobalSettings",
    "UserSettings",
    "GenericSettings",
    "ServiceProvider",
];

const REFUSED: &[&str] = &[
    "AdService", "AnalyticsService", "AnimationFromVideoCreatorService", "AssetDeliveryProxy", "AvatarCreationService",
    "AvatarEditorService", "BadgeService", "CaptureService", "ChangeHistoryService", "Chat", "CommerceService",
    "ConfigService", "CreatorStoreService", "DataStoreService", "DraftsService", "DraggerService", "EncodingService",
    "ExperienceNotificationService", "FeatureRestrictionManager", "FriendService", "GamePassService", "GamepadService",
    "GenerationService", "GenericChallengeService", "Geometry", "GeometryService", "GroupService", "HapticService",
    "HeapProfilerService", "HeightmapImporterService", "HttpRbxApiService", "HttpService", "IncrementalPatchBuilder",
    "InsertService", "InstanceExtensionsService", "Lighting", "LocalizationService", "LogService", "MLService",
    "MarketplaceService", "MatchmakingService", "MaterialService", "MemStorageService", "MemoryStoreService",
    "MessagingService", "MicroProfilerService", "ModerationService", "MouseService", "NetworkClient", "OpenCloudService",
    "PackageService", "PatchBundlerFileWatch", "PathfindingService", "PlacesService", "PlayerDataService",
    "PlayerViewService", "PluginManagementService", "PointsService", "PolicyService", "ProximityPromptService",
    "PublishService", "RecommendationService", "ReflectionService", "RemoteCommandService", "ReplicatedFirst",
    "ReplicatedStorage", "ScriptContext", "ScriptEditorService", "ScriptProfilerService", "SelectionHighlightManager",
    "SerializationService", "ServerScriptService", "ServerStorage", "ServiceVisibilityService", "SessionCheckService",
    "SharedTableRegistry", "SlimContentProvider", "SocialService", "SoundService", "StarterPlayer", "StartupMessageService",
    "StudioService", "StudioTestService", "StylingService", "TeamCreateData", "TeamCreateService", "Teams", "TestService",
    "TextBoxService", "TextChatService", "TimerService", "UGCValidationService", "UIDragDetectorService",
    "UniqueIdLookupService", "UserInputService", "UserService", "VRService", "VRStatusService", "VersionControlService",
    "VideoCaptureService", "VideoScreenCaptureService", "VideoService", "VirtualInputManager", "VirtualUser",
    "VisibilityCheckDispatcher", "Visit", "VisualizationModeService", "VoiceChatInternal", "VoiceChatService",
];

const PLUGIN_REFUSED: &[&str] = &[
    "DraftsService", "DraggerService", "ScriptEditorService", "SerializationService", "StudioService", "TeamCreateData",
    "TeamCreateService", "VersionControlService",
];

const PHYSICS_ROBLOX_SCRIPT_PROPS: &[&str] = &[
    "AreAssemblyCentersOfMassShown",
    "AreCollisionCostsShown",
    "AreConstraintForcesShownForSelectedOrHoveredInstances",
    "AreConstraintTorquesShownForSelectedOrHoveredInstances",
    "AreContactForcesShownForSelectedOrHoveredAssemblies",
    "AreGravityForcesShownForSelectedOrHoveredAssemblies",
    "AreMagnitudesShownForDrawnForcesAndTorques",
    "AreSolverIslandsShown",
    "AreTimestepsShown",
    "DrawConstraintsNetForce",
    "DrawContactsNetForce",
    "DrawTotalNetForce",
    "EnableForceVisualizationSmoothing",
    "FluidForceDrawScale",
    "ForceDrawScale",
    "ForceVisualizationSmoothingSteps",
    "ShowFluidForcesForSelectedOrHoveredMechanisms",
    "ShowInstanceNamesForDrawnForcesAndTorques",
    "SolverConvergenceMetricType",
    "SolverConvergenceVisualizationMode",
    "TorqueDrawScale",
];

const READ_ONLY_PROPS: &[(&str, &str)] = &[
    ("DebugSettings", "DataModel"),
    ("DebugSettings", "InstanceCount"),
    ("DebugSettings", "JobCount"),
    ("DebugSettings", "PlayerCount"),
    ("DebugSettings", "RobloxVersion"),
    ("NetworkSettings", "EmulatedTotalMemoryInMB"),
    ("NetworkSettings", "FreeMemoryMBytes"),
    ("TaskScheduler", "SchedulerDutyCycle"),
    ("TaskScheduler", "SchedulerRate"),
    ("TaskScheduler", "ThreadPoolSize"),
];

#[derive(Clone, Copy)]
enum SettingVal {
    Bool(bool),
    Num(f64),
    Str(&'static str),
    Enum(&'static str, &'static str),
}

use SettingVal::{Bool, Enum as SEnum, Num, Str};

const DEFAULTS: &[(&str, &str, SettingVal)] = &[
    ("RenderSettings", "AutoFRMLevel", Num(1.0)),
    ("RenderSettings", "EagerBulkExecution", Bool(false)),
    ("RenderSettings", "EditQualityLevel", SEnum("QualityLevel", "Automatic")),
    ("RenderSettings", "Enable VR Mode", Bool(false)),
    ("RenderSettings", "EnableFRM", Bool(true)),
    ("RenderSettings", "ExportMergeByMaterial", Bool(false)),
    ("RenderSettings", "FrameRateManager", SEnum("FramerateManagerMode", "Automatic")),
    ("RenderSettings", "GraphicsMode", SEnum("GraphicsMode", "Automatic")),
    ("RenderSettings", "MeshCacheSize", Num(33554432.0)),
    ("RenderSettings", "MeshPartDetailLevel", SEnum("MeshPartDetailLevel", "DistanceBased")),
    ("RenderSettings", "QualityLevel", SEnum("QualityLevel", "Automatic")),
    ("RenderSettings", "ReloadAssets", Bool(false)),
    ("RenderSettings", "RenderCSGTrianglesDebug", Bool(false)),
    ("RenderSettings", "ShowBoundingBoxes", Bool(false)),
    ("RenderSettings", "ViewMode", SEnum("ViewMode", "None")),
    ("GameSettings", "VideoCaptureEnabled", Bool(true)),
    ("DebugSettings", "DataModel", Num(1.0)),
    ("DebugSettings", "InstanceCount", Num(1362.0)),
    ("DebugSettings", "IsScriptStackTracingEnabled", Bool(true)),
    ("DebugSettings", "JobCount", Num(0.0)),
    ("DebugSettings", "PlayerCount", Num(1.0)),
    ("DebugSettings", "ReportSoundWarnings", Bool(false)),
    ("DebugSettings", "RobloxVersion", Str("0.747.0")),
    ("DebugSettings", "TickCountPreciseOverride", SEnum("TickCountSampleMethod", "Precise")),
    ("PhysicsSettings", "AllowSleep", Bool(true)),
    ("PhysicsSettings", "AreAnchorsShown", Bool(false)),
    ("PhysicsSettings", "AreAssembliesShown", Bool(false)),
    ("PhysicsSettings", "AreAwakePartsHighlighted", Bool(false)),
    ("PhysicsSettings", "AreBodyTypesShown", Bool(false)),
    ("PhysicsSettings", "AreContactIslandsShown", Bool(false)),
    ("PhysicsSettings", "AreContactPointsShown", Bool(false)),
    ("PhysicsSettings", "AreJointCoordinatesShown", Bool(false)),
    ("PhysicsSettings", "AreMechanismsShown", Bool(false)),
    ("PhysicsSettings", "AreModelCoordsShown", Bool(false)),
    ("PhysicsSettings", "AreNonAnchorsShown", Bool(false)),
    ("PhysicsSettings", "AreOwnersShown", Bool(false)),
    ("PhysicsSettings", "ArePartCoordsShown", Bool(false)),
    ("PhysicsSettings", "AreRegionsShown", Bool(false)),
    ("PhysicsSettings", "AreTerrainReplicationRegionsShown", Bool(false)),
    ("PhysicsSettings", "AreUnalignedPartsShown", Bool(false)),
    ("PhysicsSettings", "AreWorldCoordsShown", Bool(false)),
    ("PhysicsSettings", "DisableCSGv2", Bool(false)),
    ("PhysicsSettings", "DisableCSGv3ForPlugins", Bool(false)),
    ("PhysicsSettings", "ForceCSGv2", Bool(true)),
    ("PhysicsSettings", "IsInterpolationThrottleShown", Bool(false)),
    ("PhysicsSettings", "IsReceiveAgeShown", Bool(false)),
    ("PhysicsSettings", "IsTreeShown", Bool(false)),
    ("PhysicsSettings", "PhysicsEnvironmentalThrottle", SEnum("EnviromentalPhysicsThrottle", "DefaultAuto")),
    ("PhysicsSettings", "ShowDecompositionGeometry", Bool(false)),
    ("PhysicsSettings", "ThrottleAdjustTime", Num(1.0)),
    ("PhysicsSettings", "UseCSGv2", Bool(false)),
    ("NetworkSettings", "EmulatedTotalMemoryInMB", Num(63115.0)),
    ("NetworkSettings", "FreeMemoryMBytes", Num(31029.57421875)),
    ("NetworkSettings", "HttpProxyEnabled", Bool(false)),
    ("NetworkSettings", "HttpProxyURL", Str("")),
    ("NetworkSettings", "IncomingReplicationLag", Num(0.0)),
    ("NetworkSettings", "PrintJoinSizeBreakdown", Bool(false)),
    ("NetworkSettings", "PrintPhysicsErrors", Bool(false)),
    ("NetworkSettings", "PrintStreamInstanceQuota", Bool(false)),
    ("NetworkSettings", "RandomizeJoinInstanceOrder", Bool(true)),
    ("NetworkSettings", "RenderStreamedRegions", Bool(false)),
    ("NetworkSettings", "ShowActiveAnimationAsset", Bool(false)),
    ("TaskScheduler", "SchedulerDutyCycle", Num(0.0)),
    ("TaskScheduler", "SchedulerRate", Num(0.0)),
    ("TaskScheduler", "ThreadPoolConfig", SEnum("ThreadPoolConfig", "Auto")),
];

pub fn is_settings_service_class(class: &str) -> bool {
    GLOBAL_SERVICES.iter().any(|(c, _)| *c == class) || USER_SERVICES.contains(&class)
}

fn is_plugin_code(lua: &Lua) -> bool {
    let id = security::current(lua);
    matches!(id, security::COMMAND | security::CORE | security::PLUGIN_IDENT | security::BUILTIN_PLUGIN)
}

fn known_class(name: &str) -> bool {
    if name == "BulkImportService" {
        return false;
    }
    rustudio_core::doc::db().classes.contains_key(name)
        || rustudio_core::api::get().is_some_and(|a| a.classes.contains_key(name))
}

fn is_roblox_script(lua: &Lua) -> bool {
    let id = security::current(lua);
    matches!(id, security::CORE | security::BUILTIN_PLUGIN)
}

fn find_child_of_class(lua: &Lua, root: Ref, class: &str) -> mlua::Result<Option<Ref>> {
    let w = world(lua)?;
    let d = w.d();
    Ok(d.dom.get_by_ref(root).and_then(|inst| {
        inst.children()
            .iter()
            .copied()
            .find(|c| d.dom.get_by_ref(*c).is_some_and(|ci| ci.class.as_str() == class))
    }))
}

fn service_name_arg(lua: &Lua, args: &MultiValue) -> mlua::Result<String> {
    let v = args.get(1).cloned().unwrap_or(Value::Nil);
    if matches!(v, Value::Nil) {
        return Err(rt_err("Argument 1 missing or nil"));
    }
    cast_string_param(lua, &v, 1, true)
}

/// `GlobalSettings` and `UserSettings` `GetService` / `FindService`.
pub fn root_service_call(lua: &Lua, method: &str, root: Ref, root_class: &str, args: &MultiValue) -> mlua::Result<MultiValue> {
    let name = service_name_arg(lua, args)?;
    if !known_class(&name) {
        return Err(rt_err(format!("'{name}' is not a valid Service name")));
    }
    if let Some(found) = find_child_of_class(lua, root, &name)? {
        return Ok(MultiValue::from_iter([inst_value(lua, found)?]));
    }
    if method == "FindService" {
        return Ok(MultiValue::from_iter([Value::Nil]));
    }
    // Create own settings service if it was missing.
    let own_child = match root_class {
        "GlobalSettings" => GLOBAL_SERVICES.iter().find(|(c, _)| *c == name).map(|(c, n)| (*c, *n)),
        "UserSettings" if name == "UserGameSettings" => Some(("UserGameSettings", "GameSettings")),
        _ => None,
    };
    if let Some((cls, child_name)) = own_child {
        let r = {
            let mut w = world(lua)?;
            w.dm().dom.insert(
                root,
                rbx_dom_weak::InstanceBuilder::new(cls).with_name(child_name),
            )
        };
        return Ok(MultiValue::from_iter([inst_value(lua, r)?]));
    }
    let plugin = is_plugin_code(lua);
    if is_settings_service_class(&name) {
        if !plugin && PLUGIN_SETTINGS.contains(&name.as_str()) {
            return Ok(MultiValue::from_iter([Value::Nil]));
        }
        let root_name = world(lua)?
            .d()
            .dom
            .get_by_ref(root)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        return Err(rt_err(format!(
            "Invalid parent for Service. {name} cannot be parented to {root_name} ."
        )));
    }
    if ROOT_CLASSES.contains(&name.as_str()) {
        return Ok(MultiValue::from_iter([Value::Nil]));
    }
    match name.as_str() {
        "NetworkServer" => Err(rt_err(
            "The current thread cannot create 'NetworkServer' (lacking capability RobloxEngine)",
        )),
        "NetworkClient" if !plugin => Err(rt_err(
            "The current thread cannot create 'NetworkClient' (lacking capability Plugin)",
        )),
        s if REFUSED.contains(&s) && (plugin || !PLUGIN_REFUSED.contains(&s)) => {
            Err(rt_err("Not allowed to add that under settings"))
        }
        _ => Ok(MultiValue::from_iter([Value::Nil])),
    }
}

/// Intercepts `DataModel:GetService` / `FindService` for settings services and
/// settings roots (returns `Some(result)` if handled).
pub fn data_model_service_intercept(lua: &Lua, method: &str, dm: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let v = args.get(1)?;
    let name = match v {
        Value::String(s) => s.to_str().ok()?.to_string(),
        _ => return None,
    };
    if ROOT_CLASSES.contains(&name.as_str()) {
        return Some(Ok(MultiValue::from_iter([Value::Nil])));
    }
    if !is_settings_service_class(&name) {
        return None;
    }
    if method == "FindService" {
        return Some(Ok(MultiValue::from_iter([Value::Nil])));
    }
    if !is_plugin_code(lua) && PLUGIN_SETTINGS.contains(&name.as_str()) {
        return Some(Ok(MultiValue::from_iter([Value::Nil])));
    }
    let place = world(lua)
        .ok()
        .and_then(|w| w.d().dom.get_by_ref(dm).map(|i| i.name.clone()))
        .unwrap_or_default();
    Some(Err(rt_err(format!(
        "Invalid parent for Service. {name} cannot be parented to {place} ."
    ))))
}

fn default_entry(class: &str, key: &str) -> Option<SettingVal> {
    DEFAULTS
        .iter()
        .find(|(c, k, _)| *c == class && *k == key)
        .map(|(_, _, v)| *v)
}

fn setting_to_lua(lua: &Lua, v: SettingVal) -> mlua::Result<Value> {
    Ok(match v {
        Bool(b) => Value::Boolean(b),
        Num(n) => Value::Number(n),
        Str(s) => Value::String(lua.create_string(s)?),
        SEnum(en, item) => match LEnumItem::from_name(en, item) {
            Some(e) => crate::ltypes::enum_value(lua, e)?,
            None => Value::Nil,
        },
    })
}

fn variant_to_lua_setting(lua: &Lua, v: &Variant, expected: SettingVal) -> mlua::Result<Option<Value>> {
    Ok(match (v, expected) {
        (Variant::Bool(b), _) => Some(Value::Boolean(*b)),
        (Variant::Float64(n), _) => Some(Value::Number(*n)),
        (Variant::Float32(n), _) => Some(Value::Number(*n as f64)),
        (Variant::Int32(n), _) => Some(Value::Number(*n as f64)),
        (Variant::Int64(n), _) => Some(Value::Number(*n as f64)),
        (Variant::String(s), _) => Some(Value::String(lua.create_string(s.as_str())?)),
        (Variant::Enum(e), SEnum(en, _)) => LEnumItem::from_value(en, e.to_u32())
            .map(|it| crate::ltypes::enum_value(lua, it))
            .transpose()?,
        _ => None,
    })
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if class == "PhysicsSettings" && PHYSICS_ROBLOX_SCRIPT_PROPS.contains(&key) && !is_roblox_script(lua) {
        return Err(rt_err(format!(
            "The current thread cannot read '{key}' (lacking capability RobloxScript)"
        )));
    }
    if class == "NetworkSettings" && key == "OpenCertManagerDialog" {
        let name = world(lua)?.d().dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
        return Err(rt_err(format!("{key} is not a valid member of {class} \"{name}\"")));
    }
    if class == "LuaSettings" && matches!(key, "GcPause" | "DefaultWaitTime") {
        let name = world(lua)?.d().dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
        return Err(rt_err(format!("{key} is not a valid member of {class} \"{name}\"")));
    }
    if class == "GameSettings" && key == "VideoCaptureEnabled" {
        return Ok(Some(Value::Boolean(true)));
    }
    let Some(def) = default_entry(class, key) else {
        return Ok(None);
    };
    let stored = {
        let w = world(lua)?;
        w.d().prop(r, key)
    };
    if let Some(v) = &stored {
        if let Some(lv) = variant_to_lua_setting(lua, v, def)? {
            return Ok(Some(lv));
        }
    }
    Ok(Some(setting_to_lua(lua, def)?))
}

fn coerce_setting(lua: &Lua, key: &str, val: &Value, expected: SettingVal) -> mlua::Result<Variant> {
    match expected {
        Bool(_) => match val {
            Value::Boolean(b) => Ok(Variant::Bool(*b)),
            _ => Err(rt_err(format!(
                "Unable to assign property {key}. bool expected, got {}",
                crate::cmeta::type_name(val)
            ))),
        },
        Num(_) => match val {
            Value::Number(n) => Ok(Variant::Float64(*n)),
            Value::Integer(n) => Ok(Variant::Float64(*n as f64)),
            _ => Err(rt_err(format!(
                "Unable to assign property {key}. number expected, got {}",
                crate::cmeta::type_name(val)
            ))),
        },
        Str(_) => match val {
            Value::String(s) => Ok(Variant::String(s.to_str()?.to_string())),
            _ => Err(rt_err(format!(
                "Unable to assign property {key}. string expected, got {}",
                crate::cmeta::type_name(val)
            ))),
        },
        SEnum(en, _) => match val {
            Value::UserData(_) => {
                if let Some(item) = opt_ud::<LEnumItem>(val) {
                    if item.enum_type == en {
                        Ok(Variant::Enum(Enum::from_u32(item.value)))
                    } else {
                        Err(rt_err(format!(
                            "Unable to assign property {key}. EnumItem of type {en} expected, got an EnumItem of type {}",
                            item.enum_type
                        )))
                    }
                } else {
                    Err(rt_err(format!(
                        "Unable to assign property {key}. EnumItem, number, or string expected, got {}",
                        crate::cmeta::type_name(val)
                    )))
                }
            }
            Value::String(s) => {
                let text = s.to_str()?;
                match LEnumItem::from_name(en, &text) {
                    Some(item) => Ok(Variant::Enum(Enum::from_u32(item.value))),
                    None => Err(rt_err(format!(
                        "Unable to assign property {key}. Invalid value \"{text}\" for enum {en}"
                    ))),
                }
            }
            Value::Integer(n) => {
                let u = u32::try_from(*n).ok();
                match u.and_then(|v| LEnumItem::from_value(en, v)) {
                    Some(item) => Ok(Variant::Enum(Enum::from_u32(item.value))),
                    None => Err(rt_err(format!(
                        "Unable to assign property {key}. Invalid value {n} for enum {en}"
                    ))),
                }
            }
            Value::Number(n) => {
                let u = if n.is_finite() && *n >= 0.0 { Some(*n as u32) } else { None };
                match u.and_then(|v| LEnumItem::from_value(en, v)) {
                    Some(item) => Ok(Variant::Enum(Enum::from_u32(item.value))),
                    None => Err(rt_err(format!(
                        "Unable to assign property {key}. Invalid value {n} for enum {en}"
                    ))),
                }
            }
            _ => Err(rt_err(format!(
                "Unable to assign property {key}. EnumItem, number, or string expected, got {}",
                crate::cmeta::type_name(val)
            ))),
        },
    }
}

pub fn prop_set(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    // Settings services keep their name silently once parented under their root
    // (library.luau assigns the initial display name before parenting).
    if key == "Name" && is_settings_service_class(class) {
        let parented = world(lua)?
            .d()
            .dom
            .get_by_ref(r)
            .is_some_and(|i| i.parent().is_some());
        if parented {
            if !matches!(value, Value::String(_) | Value::Number(_) | Value::Integer(_)) {
                return Err(rt_err(format!(
                    "Unable to assign property Name. string expected, got {}",
                    crate::cmeta::type_name(value)
                )));
            }
            return Ok(true);
        }
        return Ok(false);
    }
    if class == "PhysicsSettings" && PHYSICS_ROBLOX_SCRIPT_PROPS.contains(&key) && !is_roblox_script(lua) {
        return Err(rt_err(format!(
            "The current thread cannot write '{key}' (lacking capability RobloxScript)"
        )));
    }
    if class == "NetworkSettings" && matches!(key, "HttpProxyEnabled" | "HttpProxyURL") && !is_roblox_script(lua) {
        return Err(rt_err(format!(
            "The current thread cannot write '{key}' (lacking capability RobloxScript)"
        )));
    }
    if READ_ONLY_PROPS.iter().any(|(c, k)| *c == class && *k == key) {
        return Err(rt_err(format!("Unable to assign property {key}. Property is read only")));
    }
    if class == "GameSettings" && key == "VideoCaptureEnabled" {
        let _ = coerce_setting(lua, key, value, Bool(true))?;
        return Ok(true);
    }
    let Some(def) = default_entry(class, key) else {
        return Ok(false);
    };
    let next = coerce_setting(lua, key, value, def)?;
    let changed = {
        let mut w = world(lua)?;
        let prev = w.d().prop(r, key);
        let diff = prev.as_ref() != Some(&next);
        if let Some(inst) = w.dm().dom.get_by_ref_mut(r) {
            inst.properties.insert(ustr(key), next);
        }
        diff
    };
    // RenderSettings writes store without firing Changed (measured in Roblox).
    if changed && class != "RenderSettings" {
        let mut w = world(lua)?;
        w.fire(r, "Changed", vec![Value::String(lua.create_string(key)?)]);
        w.fire(r, &format!("Changed:{key}"), vec![]);
    }
    Ok(true)
}
