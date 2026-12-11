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
    apply_breakdown, apply_easing_preset, bake_physics_to_keyframes, evaluate_joint_cframe,
    generate_luau_modulescript, mirror_part_name, mirror_pose_lr, retime_reverse, retime_scale,
    retime_shift, step_frame, ticks_per_frame, write_joint_cframe, EasingPreset, PhysicsBakeConfig,
    PoseLibrary, apply_pose_blended,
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
                c0: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                c1: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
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
    write_joint_cframe(&mut state, "Head", 0, Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
    write_joint_cframe(&mut state, "Head", t10, Xform { pos: Vec3::new(0.0, 10.0, 0.0), rot: Mat3::IDENTITY });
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
    let src = generate_luau_modulescript(&state);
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
    let hand0 = Xform { pos: Vec3::new(1.0, 1.0, 0.0), rot: Mat3::IDENTITY };
    let w0 = HashMap::from([("RightHand".to_string(), hand0)]);
    prop.switch_parent(&w0, 0, Some("RightHand".into()));

    let hand1 = Xform { pos: Vec3::new(6.0, 1.0, 0.0), rot: Mat3::IDENTITY };
    let w1 = HashMap::from([("RightHand".to_string(), hand1)]);
    let p1 = prop.evaluate_world(&w1, 800).pos;
    assert!((p1 - Vec3::new(7.0, 3.0, 0.0)).length() < 1e-3);

    prop.switch_parent(&w1, 800, None);
    let w2 = HashMap::from([("RightHand".to_string(), Xform { pos: Vec3::new(-50.0, 0.0, 0.0), rot: Mat3::IDENTITY })]);
    let p2 = prop.evaluate_world(&w2, 1600).pos;
    assert!((p2 - Vec3::new(7.0, 3.0, 0.0)).length() < 1e-3);

    let mut fx = CameraFxState { enabled: true, pip_preview: true, ..Default::default() };
    fx.keys.insert(0, CameraKey { pos: Vec3::new(0.0, 5.0, 10.0), yaw: 0.0, pitch: 0.0, fov_deg: 70.0 });
    fx.shakes.push(ShakeEvent { tick: 0, duration_frames: 5, intensity: 1.5, frequency: 20.0, seed: 1 });
    fx.impacts.push(ImpactEvent { tick: 0, duration_frames: 2, style: ImpactStyle::WhiteFlash });
    let ec = evaluate_camera_fx(&fx, 80, 30).expect("camera eval");
    assert!(ec.shake.length() > 0.0);
    assert_eq!(ec.impact.map(|(s, _)| s), Some(ImpactStyle::WhiteFlash));
}
