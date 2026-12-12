use std::collections::HashMap;

use glam::{EulerRot, Mat3, Quat, Vec3};
use rbx_dom_weak::types::Ref;
use rustudio_core::math::Xform;

use crate::anim_editor::model::{AnimationData, EasingDirection, EasingStyle, TrackType};
use crate::anim_editor::ops as ace_ops;
use crate::anim_editor::state::{EditorState, RigJointInfo};
use crate::bee_animate::extras::{
    evaluate_camera_fx, AnimatedProp, CameraFxState, CameraKey, ImpactEvent, ImpactStyle,
    ShakeEvent,
};
use crate::bee_animate::ops::{
    apply_breakdown, apply_easing_preset, apply_pose_blended, bake_physics_to_keyframes,
    evaluate_joint_cframe, generate_luau_modulescript, mirror_part_name, mirror_pose_lr,
    retime_reverse, retime_scale, retime_shift, step_frame, ticks_per_frame, write_joint_cframe,
    EasingPreset, PhysicsBakeConfig, PoseLibrary,
};

fn test_ace_state() -> EditorState {
    let mut state = EditorState::default();
    state.active = true;
    state.frame_rate = 30;
    state.playback.editing_length = 4800;
    state.animation_data = Some(AnimationData::new("TestClip"));
    for part in ["Head", "LeftUpperArm", "RightUpperArm"] {
        state.rig_cache.joints_by_part.insert(
            part.to_string(),
            RigJointInfo {
                name: part.to_string(),
                joint_ref: Ref::none(),
                kind: crate::anim_editor::state::RigJointKind::Motor6D,
                part0_name: Some("UpperTorso".to_string()),
                part1_name: part.to_string(),
                part0_ref: None,
                part1_ref: None,
                c0: Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                },
                c1: Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                },
            },
        );
        ace_ops::add_track(&mut state, "Root", part, TrackType::CFrame);
    }
    state
}

#[test]
fn step_frame_and_easing_presets_operate_directly_on_ace_state() {
    let mut state = test_ace_state();
    step_frame(&mut state, 1);
    assert_eq!(state.playback.playhead, ticks_per_frame(30));
    step_frame(&mut state, -1);
    assert_eq!(state.playback.playhead, 0);

    let xf = Xform {
        pos: Vec3::new(1.0, 2.0, 3.0),
        rot: Mat3::from_quat(Quat::from_euler(EulerRot::XYZ, 0.5, 0.0, 0.0)),
    };
    write_joint_cframe(&mut state, "Head", 0, xf);
    assert!(apply_easing_preset(&mut state, EasingPreset::Bounce) > 0);
    let kf = &state.animation_data.as_ref().unwrap().instances["Root"].tracks["Head"].data[&0];
    assert_eq!(kf.easing_style, Some(EasingStyle::Bounce));
    assert_eq!(kf.easing_direction, Some(EasingDirection::Out));
}

#[test]
fn mirror_breakdown_retime_physics_poses_and_luau_export() {
    let mut state = test_ace_state();
    assert_eq!(mirror_part_name("LeftUpperArm"), "RightUpperArm");

    // Write LeftUpperArm at tick 0 and mirror -> RightUpperArm gets mirrored rotation/pos
    let left_xf = Xform {
        pos: Vec3::new(1.0, 0.0, 0.0),
        rot: Mat3::from_quat(Quat::from_euler(EulerRot::XYZ, 0.4, 0.3, -0.2)),
    };
    write_joint_cframe(&mut state, "LeftUpperArm", 0, left_xf);
    state.playback.playhead = 0;
    assert!(mirror_pose_lr(&mut state) > 0);
    let right_xf = evaluate_joint_cframe(&state, "RightUpperArm", 0);
    assert!((right_xf.pos.x + 1.0).abs() < 1e-3);

    // Breakdown between frame 0 (0) and frame 10 (10 on Y)
    let t10 = 10 * ticks_per_frame(30);
    write_joint_cframe(
        &mut state,
        "Head",
        0,
        Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        },
    );
    write_joint_cframe(
        &mut state,
        "Head",
        t10,
        Xform {
            pos: Vec3::new(0.0, 10.0, 0.0),
            rot: Mat3::IDENTITY,
        },
    );
    state.playback.playhead = 5 * ticks_per_frame(30);
    assert!(apply_breakdown(&mut state, 0.25) > 0);
    let mid = evaluate_joint_cframe(&state, "Head", state.playback.playhead);
    assert!((mid.pos.y - 2.5).abs() < 1e-2);

    // Retiming: scale 2x, shift +1f, reverse
    assert!(retime_scale(&mut state, 2.0) > 0);
    assert!(retime_shift(&mut state, 1) > 0);
    assert!(retime_reverse(&mut state) > 0);

    // Physics bake writes keys directly onto AnimationData
    let baked = bake_physics_to_keyframes(&mut state, &PhysicsBakeConfig::default());
    assert!(baked > 0);

    // Pose library applies cleanly
    let lib = PoseLibrary::load_with_builtins();
    assert!(apply_pose_blended(&mut state, &lib.poses[1], 1.0) > 0);

    // Luau ModuleScript export
    let src = generate_luau_modulescript(&state).unwrap();
    assert!(src.contains("local Clip = {"));
    assert!(src.contains("function Clip.Sample"));
}

#[test]
fn prop_parenting_and_camera_fx_work() {
    let init = Xform {
        pos: Vec3::new(2.0, 3.0, 0.0),
        rot: Mat3::IDENTITY,
    };
    let mut prop = AnimatedProp {
        name: "Sword".into(),
        part_ref: Ref::none(),
        initial_cframe: init,
        switches: Vec::new(),
    };
    let hand0 = Xform {
        pos: Vec3::new(1.0, 1.0, 0.0),
        rot: Mat3::IDENTITY,
    };
    let w0 = HashMap::from([("RightHand".to_string(), hand0)]);
    prop.switch_parent(&w0, 0, Some("RightHand".into()));

    let hand1 = Xform {
        pos: Vec3::new(6.0, 1.0, 0.0),
        rot: Mat3::IDENTITY,
    };
    let w1 = HashMap::from([("RightHand".to_string(), hand1)]);
    let p1 = prop.evaluate_world(&w1, 800).pos;
    assert!((p1 - Vec3::new(7.0, 3.0, 0.0)).length() < 1e-3);

    prop.switch_parent(&w1, 800, None);
    let w2 = HashMap::from([(
        "RightHand".to_string(),
        Xform {
            pos: Vec3::new(-50.0, 0.0, 0.0),
            rot: Mat3::IDENTITY,
        },
    )]);
    let p2 = prop.evaluate_world(&w2, 1600).pos;
    assert!((p2 - Vec3::new(7.0, 3.0, 0.0)).length() < 1e-3);

    let mut fx = CameraFxState {
        enabled: true,
        pip_preview: true,
        ..Default::default()
    };
    fx.keys.insert(
        0,
        CameraKey {
            pos: Vec3::new(0.0, 5.0, 10.0),
            yaw: 0.0,
            pitch: 0.0,
            fov_deg: 70.0,
        },
    );
    fx.shakes.push(ShakeEvent {
        tick: 0,
        duration_frames: 5,
        intensity: 1.5,
        frequency: 20.0,
        seed: 1,
    });
    fx.impacts.push(ImpactEvent {
        tick: 0,
        duration_frames: 2,
        style: ImpactStyle::WhiteFlash,
    });
    let ec = evaluate_camera_fx(&fx, 80, 30).expect("camera eval");
    assert!(ec.shake.length() > 0.0);
    assert_eq!(ec.impact.map(|(s, _)| s), Some(ImpactStyle::WhiteFlash));
}

#[test]
fn scene_overrides_interpolate_without_changing_place_data() {
    use super::project::{SceneTrack, Values};
    let mut d = rustudio_core::doc::Document::new_place();
    let r = d.find_child(d.dom.root_ref(), "Lighting").unwrap();
    let original = d.prop(r, "Brightness");
    let revision = d.place_revision;
    let tr = SceneTrack {
        target: r,
        property: "Brightness".into(),
        keys: [(0, Values::Scalar(1.)), (2400, Values::Scalar(3.))].into(),
    };
    tr.apply(&mut d, 1200);
    assert_eq!(
        d.visual_prop(r, "Brightness"),
        Some(rbx_dom_weak::types::Variant::Float32(2.))
    );
    assert_eq!(d.prop(r, "Brightness"), original);
    tr.clear(&mut d);
    assert_eq!(d.visual_prop(r, "Brightness"), original);
    assert_eq!(revision, d.place_revision);
}

#[test]
fn camera_easing_and_wrap_take_shortest_yaw_path() {
    let mut fx = CameraFxState::default();
    for (tick, angle) in [(0, 179.0f32), (2400, -179.)] {
        fx.keys.insert(
            tick,
            CameraKey {
                pos: Vec3::X * tick as f32,
                yaw: angle.to_radians(),
                pitch: 0.,
                fov_deg: 60.,
            },
        );
    }
    let mid = evaluate_camera_fx(&fx, 1200, 30).unwrap();
    assert!((mid.yaw.abs() - std::f32::consts::PI).abs() < 0.001);
    fx.easing.insert(0, [0., 0.]);
    assert!((evaluate_camera_fx(&fx, 1200, 30).unwrap().pos.x - 300.).abs() < 0.001);
}

#[test]
fn object_particle_and_post_effect_keys_round_trip_and_clear() {
    use super::{
        project::{SceneTrack, Values},
        BeeAnimatePlugin,
    };
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::{self, Document};
    let mut doc = Document::new_place();
    let part = doc.insert(doc.workspace().unwrap(), InstanceBuilder::new("Part"));
    let emitter = doc.insert(part, InstanceBuilder::new("ParticleEmitter"));
    let light = doc.find_child(doc.dom.root_ref(), "Lighting").unwrap();
    let blur = doc.insert(light, InstanceBuilder::new("BlurEffect"));
    let mut bee = BeeAnimatePlugin::default();
    for (target, property) in [(emitter, "Rate"), (blur, "Size")] {
        bee.project.tracks.push(SceneTrack {
            target,
            property: property.into(),
            keys: [(0, Values::Scalar(4.)), (2400, Values::Scalar(16.))].into(),
        });
    }
    let key = |x| {
        Values::Transform(Xform {
            pos: Vec3::new(x, 1., 0.),
            rot: Mat3::IDENTITY,
        })
    };
    bee.project.tracks.push(SceneTrack {
        target: part,
        property: "CFrame".into(),
        keys: [(0, key(0.)), (2400, key(4.))].into(),
    });
    let data = bee.encode(&doc).unwrap();
    bee.decode(&mut doc, &data).unwrap();
    bee.inner.state.playback.playhead = 1200;
    bee.step_all(&mut doc, None);
    assert_eq!(doc.visual_part_cframes[&part].pos.x, 2.);
    assert_eq!(doc::f32_of(doc.visual_prop(emitter, "Rate")), Some(10.));
    assert_eq!(doc::f32_of(doc.visual_prop(blur, "Size")), Some(10.));
    bee.release(&mut doc);
    assert!(!doc.visual_part_cframes.contains_key(&part));
    assert_eq!(doc.visual_prop(emitter, "Rate"), doc.prop(emitter, "Rate"));
    assert_eq!(doc.visual_prop(blur, "Size"), doc.prop(blur, "Size"));
}

#[test]
fn retime_keeps_existing_keys_at_a_collision() {
    let mut keys = std::collections::BTreeMap::from([(0, "first"), (2400, "last")]);
    assert!(!super::project::move_key(&mut keys, 0, 2400));
    assert_eq!(keys[&0], "first");
    assert_eq!(keys[&2400], "last");
    assert!(super::project::move_key(&mut keys, 0, 1200));
    assert_eq!(keys[&1200], "first");
}

fn fragment_clip() -> EditorState {
    use crate::anim_editor::event_preview::Fragment;
    let mut state = test_ace_state();
    let data = state.animation_data.as_mut().unwrap();
    data.metadata.frame_rate = 30;
    data.add_event(480, "Step", "Left");
    data.add_event(960, "Step", "Right");
    data.add_event(1440, "Land", "Floor");
    let scripts = &mut state
        .event_preview
        .get_or_insert_with(Default::default)
        .settings
        .scripts;
    scripts.insert(
        "Step".into(),
        Fragment::loaded(
            r#"
assert(not testing and not reverse and not scrub)
assert(track:IsA("AnimationTrack") and name == "Step")
assert(frame == math.round(seconds * 30))
rig:SetAttribute("Hits", rig:GetAttribute("Hits") .. parameter .. frame)
"#
            .to_owned(),
        ),
    );
    scripts.insert(
        "Land".into(),
        Fragment::loaded("rig:SetAttribute('Landed', parameter)".into()),
    );
    state
}

#[test]
fn live_module_sync_preserves_helpers_relinks_and_respects_undo() {
    use super::live::sync;
    use rbx_dom_weak::{types::Variant, ustr, InstanceBuilder};
    let mut doc = rustudio_core::doc::Document::new_place();
    let parent = doc
        .find_child(doc.dom.root_ref(), "ReplicatedStorage")
        .unwrap();
    let unrelated = doc.insert(
        parent,
        InstanceBuilder::new("ModuleScript")
            .with_name("TestClip_Anim")
            .with_property("Source", "return 7".to_owned()),
    );
    let mut state = fragment_clip();
    sync(&mut doc, &mut state, false).unwrap();
    let r = state.event_preview.as_ref().unwrap().link.handle.unwrap();
    assert_ne!(r, unrelated);
    assert_eq!(doc.dom.get_by_ref(r).unwrap().name, "TestClip_Anim_2");
    let src = state.event_preview.as_ref().unwrap().link.source.clone();
    let edited = format!(
        "local function shared() return 42 end\n{}",
        src.replace("rig:SetAttribute('Landed', parameter)", "return shared()")
    );
    doc.set_props(
        "Edit",
        vec![(r, ustr("Source"), Variant::String(edited.clone()))],
        None,
    );
    sync(&mut doc, &mut state, false).unwrap();
    let p = state.event_preview.as_mut().unwrap();
    assert_eq!(p.settings.scripts["Land"].source, "return shared()");
    assert!(!p.settings.scripts["Land"].enabled);
    p.draft = Some(p.settings.clone());
    p.draft
        .as_mut()
        .unwrap()
        .scripts
        .get_mut("Step")
        .unwrap()
        .source = "return shared() + 1".into();
    p.commit(&state.animation_data.as_ref().unwrap().events);
    assert_eq!(sync(&mut doc, &mut state, true).unwrap(), Some(r));
    let lua = mlua::Lua::new();
    let source = &state.event_preview.as_ref().unwrap().link.source;
    let module = lua.load(source).eval::<mlua::Table>().unwrap();
    let f = module.get::<mlua::Table>("Fragments").unwrap();
    assert_eq!(
        f.get::<mlua::Function>("Land")
            .unwrap()
            .call::<i32>(())
            .unwrap(),
        42
    );
    assert_eq!(
        f.get::<mlua::Function>("Step")
            .unwrap()
            .call::<i32>(())
            .unwrap(),
        43
    );
    doc.undo();
    sync(&mut doc, &mut state, false).unwrap();
    assert_eq!(doc.prop(r, "Source"), Some(Variant::String(edited)));
    state.event_preview = None;
    assert_eq!(sync(&mut doc, &mut state, true).unwrap(), Some(r));
    assert_eq!(
        state.event_preview.as_ref().unwrap().settings.scripts["Land"].source,
        "return shared()"
    );
    assert_eq!(
        doc.prop(unrelated, "Source"),
        Some(Variant::String("return 7".into()))
    );
}

#[test]
fn clip_module_escapes_strings_and_skips_unused_fragments() {
    use crate::anim_editor::event_preview::Fragment;
    let mut s = fragment_clip();
    let data = s.animation_data.as_mut().unwrap();
    let special = "quote\"\\\n\t\u{1f980}";
    data.metadata.name = special.into();
    data.add_event(200, special, special);
    let scripts = &mut s.event_preview.as_mut().unwrap().settings.scripts;
    scripts.insert(
        special.into(),
        Fragment::loaded("return [=[multi\nline]=]".into()),
    );
    scripts.insert("Removed".into(), Fragment::loaded("invalid code!".into()));
    let src = generate_luau_modulescript(&s).unwrap();
    let lua = mlua::Lua::new();
    let module = lua.load(&src).eval::<mlua::Table>().unwrap();
    assert_eq!(module.get::<String>("Name").unwrap(), special);
    let fragments = module.get::<mlua::Table>("Fragments").unwrap();
    assert!(!fragments.contains_key("Removed").unwrap());
    assert_eq!(
        fragments
            .get::<mlua::Function>(special)
            .unwrap()
            .call::<String>(())
            .unwrap(),
        "multi\nline"
    );
}

#[test]
fn clip_module_binds_real_animation_track_without_duplicate_listeners() {
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_engine::runtime::{RunMode, World};
    let mut doc = rustudio_core::doc::Document::new_place();
    super::live::sync(&mut doc, &mut fragment_clip(), false).unwrap();
    let server = doc
        .find_child(doc.dom.root_ref(), "ServerScriptService")
        .unwrap();
    let source = r#"
local clip = require(game:GetService("ReplicatedStorage").TestClip_Anim)
local rig = Instance.new("Model", workspace)
rig:SetAttribute("Hits", "")
local animator = Instance.new("Animator", Instance.new("AnimationController",rig))
local root = Instance.new("Part",rig)
root.Name = "Root"
local limb = Instance.new("Part",rig)
limb.Name = "Limb"
local motor = Instance.new("Motor6D",root)
motor.Part0 = root
motor.Part1 = limb
local seq = Instance.new("KeyframeSequence")
seq.Loop = false
for i = 0,4 do
    local k = Instance.new("Keyframe",seq)
    k.Time = i/5
    local pose = Instance.new("Pose",k)
    pose.Name = "Root"
    Instance.new("Pose",pose).Name = "Limb"
    if i > 0 and i < 4 then
        local m = Instance.new("KeyframeMarker",k)
        m.Name = if i == 3 then "Land" else "Step"
        m.Value = ({"Left","Right","Floor"})[i]
    end
end
local a = Instance.new("Animation")
a.AnimationId = __rs_lua_methods.RegisterAnimationClip(nil,seq)
local track = animator:LoadAnimation(a)
local previous = clip.Bind(track,rig)
local disconnect = clip.Bind(track,rig)
previous()
track:Play(0)
task.wait(1)
assert(rig:GetAttribute("Hits") == "Left6Right12",rig:GetAttribute("Hits"))
assert(rig:GetAttribute("Landed") == "Floor")
disconnect()
disconnect()
track:Play(0)
task.wait(1)
assert(rig:GetAttribute("Hits") == "Left6Right12")
print("bee-clip-bind-pass")
"#;
    let run = doc.insert(
        server,
        InstanceBuilder::new("Script").with_property("Source", source.to_owned()),
    );
    rustudio_engine::globals_parity::show_internals(true);
    let rt = crate::studio_hooks::new_runtime().unwrap();
    rt.enter(World::new(doc, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(run);
    let rs = {
        let world = rt.world_mut().unwrap();
        world
            .d()
            .find_child(world.d().dom.root_ref(), "RunService")
            .unwrap()
    };
    for _ in 0..180 {
        rt.fire(rs, "PreAnimation", vec![mlua::Value::Number(1.0 / 60.0)]);
        rt.step(1. / 60.);
    }
    let output = rt.leave().output;
    rustudio_engine::globals_parity::show_internals(false);
    assert!(
        output.iter().any(|(_, s)| s.contains("bee-clip-bind-pass")),
        "{output:?}"
    );
}

#[test]
fn live_module_survives_place_round_trip() {
    use crate::anim_editor::serialization;
    use rustudio_core::doc::Document;
    let mut doc = Document::new_place();
    let mut state = fragment_clip();
    let ws = doc.workspace().unwrap();
    serialization::to_keyframe_sequence(&mut doc, ws, state.animation_data.as_ref().unwrap(), None);
    super::live::sync(&mut doc, &mut state, false).unwrap();
    for xml in [false, true] {
        let bytes = doc.encode_all(xml).unwrap();
        let mut loaded = Document::from_place_bytes(&bytes, "test.rbxl".into()).unwrap();
        let seq = loaded
            .find_named(loaded.workspace().unwrap(), "TestClip")
            .unwrap();
        let clip = serialization::from_keyframe_sequence(&loaded, seq, 30).unwrap();
        assert_eq!(
            clip.metadata.guid,
            state.animation_data.as_ref().unwrap().metadata.guid,
            "xml={xml} {:?}",
            loaded.prop(seq, "Attributes")
        );
        let mut next = EditorState::default();
        next.animation_data = Some(clip);
        let r = loaded
            .find_named(loaded.dom.root_ref(), "TestClip_Anim")
            .unwrap();
        assert_eq!(
            super::live::sync(&mut loaded, &mut next, true).unwrap(),
            Some(r)
        );
        assert!(next.event_preview.unwrap().settings.scripts["Step"]
            .source
            .contains("Hits"));
    }
}

#[test]
fn live_module_preview_uses_shared_locals_and_refreshes_source() {
    use crate::anim_editor::event_preview::Invocation;
    use rbx_dom_weak::InstanceBuilder;
    let context = egui::Context::default();
    let mut app = crate::app::RustudioApp::new_in(
        &context,
        None,
        None,
        None,
        crate::app::Harness::test_empty(),
        false,
    );
    let ed = &mut app.ed;
    let ws = ed.game.doc.workspace().unwrap();
    let rig = ed
        .game
        .doc
        .insert(ws, InstanceBuilder::new("Model").with_name("Dancer"));
    let mut state = fragment_clip();
    super::live::sync(&mut ed.game.doc, &mut state, false).unwrap();
    let p = state.event_preview.unwrap();
    let (r, src) = p
        .link
        .preview(
            "Step",
            Some("count += 1; print('hit', count, script.Name, rig.Name)"),
        )
        .unwrap();
    let mut hit = Invocation {
        rig,
        module: Some(r),
        source: format!("local count = 0\n{src}"),
        name: "Step".into(),
        parameter: "Left".into(),
        tick: 1200,
        fps: 30,
        reverse: false,
        scrub: false,
        testing: false,
    };
    ed.run_animation_fragment(hit.clone());
    ed.run_animation_fragment(hit.clone());
    hit.source = format!("local count = 9\n{src}");
    ed.run_animation_fragment(hit);
    let log: Vec<_> = ed
        .game
        .log
        .iter()
        .map(|l| l.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    for n in [1, 2, 10] {
        assert!(
            log.iter()
                .any(|line| line.contains(&format!("hit {n} TestClip_Anim Dancer"))),
            "{log:?}"
        );
    }
}
