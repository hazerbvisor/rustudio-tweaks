//! Resolve Roblox Sound/SoundGroup properties without coupling the mixer to the DOM.
use crate::audio_dsp::{rolloff, Effect, Settings};
use rustudio_core::{
    doc::{self, Document},
    math::Xform,
};
use rustudio_render::scene::{self, xform_of};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
fn number(d: &Document, r: Ref, k: &str, default: f32) -> f32 {
    match d.prop(r, k) {
        Some(Variant::Float32(x)) => x,
        Some(Variant::Float64(x)) => x as f32,
        Some(Variant::Int32(x)) => x as f32,
        _ => default,
    }
}
fn effects(d: &Document, r: Ref) -> Vec<Effect> {
    let mut out = vec![];
    if let Some(i) = d.dom.get_by_ref(r) {
        for child in i.children() {
            let Some(c) = d.class_of(*child) else {
                continue;
            };
            if !c.ends_with("SoundEffect")
                || matches!(d.prop(*child, "Enabled"), Some(Variant::Bool(false)))
            {
                continue;
            }
            let props: &[(&str, f32)] = match c.as_str() {
                "ReverbSoundEffect" => &[
                    ("DecayTime", 1.5),
                    ("Density", 1.),
                    ("Diffusion", 1.),
                    ("WetLevel", -6.),
                    ("DryLevel", -6.),
                ],
                "EchoSoundEffect" => &[
                    ("Delay", 1.),
                    ("Feedback", 0.5),
                    ("WetLevel", -6.),
                    ("DryLevel", 0.),
                ],
                "EqualizerSoundEffect" => &[("LowGain", 0.), ("MidGain", 0.), ("HighGain", 0.)],
                "CompressorSoundEffect" => &[
                    ("Threshold", -40.),
                    ("Ratio", 40.),
                    ("Attack", 0.1),
                    ("Release", 0.1),
                    ("GainMakeup", 0.),
                ],
                "ChorusSoundEffect" | "FlangeSoundEffect" => {
                    &[("Rate", 0.5), ("Depth", 0.15), ("Mix", 0.5)]
                }
                "PitchShiftSoundEffect" => &[("Octave", 1.)],
                "DistortionSoundEffect" => &[("Level", 0.5)],
                "TremoloSoundEffect" => &[("Frequency", 5.), ("Depth", 1.), ("Duty", 0.5)],
                _ => continue,
            };
            out.push((
                number(d, *child, "Priority", 0.),
                Effect {
                    id: key(*child),
                    kind: c.to_string(),
                    p: props
                        .iter()
                        .map(|(k, v)| number(d, *child, k, *v))
                        .collect(),
                },
            ));
        }
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().map(|(_, e)| e).collect()
}
fn world(d: &Document, r: Ref, depth: u8) -> Option<Xform> {
    if depth > 32 {
        return None;
    }
    let c = d.class_of(r)?;
    if c == "Terrain" {
        return Some(Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        });
    }
    if doc::is_a(&c, "Attachment") {
        let local = match d.prop(r, "CFrame") {
            Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
            _ => Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            },
        };
        let parent = d.dom.get_by_ref(r)?.parent();
        let p = world(d, parent, depth + 1).unwrap_or(Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        });
        Some(Xform {
            pos: p.pos + p.rot * local.pos,
            rot: p.rot * local.rot,
        })
    } else {
        xform_of(d, r)
    }
}
/// Parameters retained after a PlayOnRemove sound leaves the DataModel.
#[derive(Clone)]
pub struct RemovedSound {
    pub source: Ref,
    pub id: String,
    pub volume: f32,
    pub speed: f32,
    pub position: f64,
    pub region: crate::audio::Region,
    pub groups: Vec<(u64, Settings)>,
    pub settings: Settings,
}

pub fn on_remove(
    d: &Document,
    r: Ref,
    listener: Option<(u32, Option<Xform>, Option<Ref>)>,
) -> Option<RemovedSound> {
    if d.class_of(r).as_deref() != Some("Sound")
        || !matches!(d.prop(r, "PlayOnRemove"), Some(Variant::Bool(true)))
    {
        return None;
    }
    let id = match d.prop(r, "SoundId") {
        Some(Variant::ContentId(c)) => c.as_str().to_owned(),
        Some(Variant::Content(c)) => c.as_uri()?.to_owned(),
        Some(Variant::String(s)) => s,
        _ => return None,
    };
    if id.trim().is_empty() {
        return None;
    }
    let camera = d.workspace().and_then(|ws| match d.prop(ws, "CurrentCamera") {
        Some(Variant::Ref(camera)) if camera.is_some() => xform_of(d, camera),
        _ => d.find_child(ws, "Camera").and_then(|camera| xform_of(d, camera)),
    });
    let (cam, right) = camera.map_or((Vec3::ZERO, Vec3::X), |c| (c.pos, c.rot.x_axis));
    let (groups, settings) = settings(d, r, cam, right, listener);
    let region = if matches!(d.prop(r, "PlaybackRegionsEnabled"), Some(Variant::Bool(true))) {
        match d.prop(r, "PlaybackRegion") {
            Some(Variant::NumberRange(n)) => Some((n.min as f64, n.max as f64)),
            _ => None,
        }
    } else {
        None
    };
    Some(RemovedSound {
        source: r,
        id,
        volume: number(d, r, "Volume", 0.5),
        speed: number(d, r, "PlaybackSpeed", 1.0),
        position: number(d, r, "TimePosition", 0.0) as f64,
        region: crate::audio::Region { play: region, looped: None },
        groups,
        settings,
    })
}

pub fn settings(
    d: &Document,
    r: Ref,
    cam: Vec3,
    right: Vec3,
    listener: Option<(u32, Option<Xform>, Option<Ref>)>,
) -> (Vec<(u64, Settings)>, Settings) {
    let (cam, right) = match listener {
        Some((1, Some(cf), _)) => (cf.pos, cf.rot.x_axis),
        Some((mode, _, Some(part))) if mode == 2 || mode == 3 => world(d, part, 0)
            .map(|x| (x.pos, if mode == 3 { x.rot.x_axis } else { right }))
            .unwrap_or((cam, right)),
        _ => (cam, right),
    };
    let mut groups = vec![];
    let mut group = match d.prop(r, "SoundGroup") {
        Some(Variant::Ref(g)) => g,
        _ => Ref::none(),
    };
    for _ in 0..32 {
        if d.class_of(group).as_deref() != Some("SoundGroup") {
            break;
        }
        if groups.iter().any(|(id, _)| *id == key(group)) {
            break;
        }
        groups.push((
            key(group),
            Settings {
                gain: number(d, group, "Volume", 1.).clamp(0., 10.),
                pan: None,
                effects: effects(d, group),
            },
        ));
        group = d
            .dom
            .get_by_ref(group)
            .map(|i| i.parent())
            .unwrap_or_else(Ref::none);
    }
    groups.reverse();
    let service = d
        .find_child(d.dom.root_ref(), "SoundService")
        .unwrap_or_else(Ref::none);
    if let Some(reverb) = ambient_reverb_effect(scene::enum_u32(d.prop(service, "AmbientReverb")).unwrap_or(0)) {
        // Shared master ambient reverb bus (SoundService.AmbientReverb) so all sounds
        // feed one stereo reverb tail instead of allocating per-voice reverbs.
        groups.insert(
            0,
            (
                AMBIENT_REVERB_BUS_ID,
                Settings {
                    gain: 1.0,
                    pan: None,
                    effects: vec![reverb],
                },
            ),
        );
    }
    let mut s = Settings {
        effects: effects(d, r),
        ..Settings::default()
    };
    let parent = d
        .dom
        .get_by_ref(r)
        .map(|i| i.parent())
        .unwrap_or_else(Ref::none);
    let c = d.class_of(parent).unwrap_or_default();
    if doc::is_a(&c, "Attachment") || doc::is_a(&c, "BasePart") {
        if let Some(at) = world(d, parent, 0) {
            let delta = at.pos - cam;
            let distance = delta.length();
            let scale = number(d, service, "RolloffScale", 1.);
            s.gain = rolloff(
                scene::enum_u32(d.prop(r, "RollOffMode")).unwrap_or(0),
                distance,
                number(d, r, "RollOffMinDistance", 10.),
                number(d, r, "RollOffMaxDistance", 10000.),
                scale,
            );
            s.pan = Some(delta.normalize_or_zero().dot(right));
        }
    }
    (groups, s)
}

const AMBIENT_REVERB_BUS_ID: u64 = 0xA1B1_E27B_0000_0001;
const AMBIENT_REVERB_FX_ID: u64 = 0xA1B1_E27B_0000_0002;
const OCCLUSION_EQ_FX_ID: u64 = 0xA1B1_E27B_0000_0003;

/// Maps `Enum.ReverbType` (`SoundService.AmbientReverb`, 0 = NoReverb, 1..=23 presets)
/// to a `ReverbSoundEffect` parameter set `(DecayTime, Density, Diffusion, WetLevel dB, DryLevel dB)`,
/// matching the standard FMOD reverb presets used by Roblox.
pub fn ambient_reverb_effect(reverb_type: u32) -> Option<Effect> {
    let params: [f32; 5] = match reverb_type {
        0 => return None, // NoReverb
        1 => [1.5, 1.0, 1.0, -8.0, 0.0],    // GenericReverb
        2 => [0.17, 1.0, 1.0, -7.8, 0.0],   // PaddedCell
        3 => [0.17, 1.0, 1.0, -7.8, 0.0],   // Room
        4 => [1.5, 0.6, 1.0, 0.5, 0.0],     // Bathroom
        5 => [0.5, 1.0, 1.0, -19.0, 0.0],   // LivingRoom
        6 => [2.3, 1.0, 1.0, -8.5, 0.0],    // StoneRoom
        7 => [4.3, 1.0, 1.0, -11.7, 0.0],   // Auditorium
        8 => [3.9, 1.0, 1.0, -9.8, 0.0],    // ConcertHall
        9 => [2.9, 1.0, 1.0, -11.3, 0.0],   // Cave
        10 => [7.2, 1.0, 1.0, -9.6, 0.0],   // Arena
        11 => [10.0, 1.0, 1.0, -7.4, 0.0],  // Hangar
        12 => [0.3, 1.0, 1.0, -24.0, 0.0],  // CarpettedHallway
        13 => [1.5, 1.0, 1.0, -5.5, 0.0],   // Hallway
        14 => [0.27, 1.0, 1.0, -6.0, 0.0],  // StoneCorridor
        15 => [1.5, 1.0, 1.0, -9.8, 0.0],   // Alley
        16 => [1.5, 1.0, 0.79, -12.3, 0.0], // Forest
        17 => [1.5, 1.0, 0.5, -26.0, 0.0],  // City
        18 => [1.5, 1.0, 0.27, -24.0, 0.0], // Mountains
        19 => [1.5, 1.0, 1.0, -5.0, 0.0],   // Quarry
        20 => [1.5, 1.0, 0.21, -28.0, 0.0], // Plain
        21 => [1.7, 1.0, 1.0, -19.5, 0.0],  // ParkingLot
        22 => [2.8, 0.6, 0.8, 1.2, 0.0],    // SewerPipe
        23 => [1.5, 1.0, 1.0, 7.0, 0.0],    // UnderWater
        _ => [1.5, 1.0, 1.0, -8.0, 0.0],
    };
    Some(Effect {
        id: AMBIENT_REVERB_FX_ID,
        kind: "ReverbSoundEffect".to_string(),
        p: params.to_vec(),
    })
}

/// Returns `(world_pos, host_basepart_ref)` for a 3D sound parented under a BasePart or Attachment.
pub fn emitter_pos_and_part(d: &Document, r: Ref) -> Option<(Vec3, Ref)> {
    let parent = d.dom.get_by_ref(r)?.parent();
    let c = d.class_of(parent)?;
    if doc::is_a(&c, "BasePart") {
        let xf = world(d, parent, 0)?;
        Some((xf.pos, parent))
    } else if doc::is_a(&c, "Attachment") {
        let xf = world(d, parent, 0)?;
        let mut cur = d.dom.get_by_ref(parent)?.parent();
        for _ in 0..8 {
            if d.class_of(cur).is_some_and(|k| doc::is_a(&k, "BasePart")) {
                return Some((xf.pos, cur));
            }
            cur = d.dom.get_by_ref(cur)?.parent();
        }
        Some((xf.pos, parent))
    } else {
        None
    }
}

/// Computes Roblox's 3D Doppler pitch multiplier for a sound from `SoundService.DopplerScale`
/// and `SoundService.DistanceFactor` (default `3.33` studs/m, speed of sound `343 m/s`).
pub fn doppler_factor(d: &Document, r: Ref, listener_pos: Vec3, listener_vel: Vec3) -> f32 {
    let Some((emitter_pos, host_part)) = emitter_pos_and_part(d, r) else {
        return 1.0;
    };
    let service = d
        .find_child(d.dom.root_ref(), "SoundService")
        .unwrap_or_else(Ref::none);
    let doppler_scale = number(d, service, "DopplerScale", 1.0).max(0.0);
    if doppler_scale <= 1e-4 {
        return 1.0;
    }
    let emitter_vel = match d
        .prop(host_part, "AssemblyLinearVelocity")
        .or_else(|| d.prop(host_part, "Velocity"))
    {
        Some(Variant::Vector3(v)) if v.x.is_finite() && v.y.is_finite() && v.z.is_finite() => {
            Vec3::new(v.x, v.y, v.z)
        }
        _ => Vec3::ZERO,
    };
    if listener_vel.length_squared() < 1e-4 && emitter_vel.length_squared() < 1e-4 {
        return 1.0;
    }
    let dir = (emitter_pos - listener_pos).normalize_or_zero();
    if dir == Vec3::ZERO {
        return 1.0;
    }
    let dist_factor = number(d, service, "DistanceFactor", 3.33).max(0.1);
    let speed_of_sound = 340.0 * dist_factor;
    // Positive radial velocity along listener -> emitter means moving away (lower pitch);
    // negative means approaching (higher pitch).
    let vl = listener_vel.dot(dir) * doppler_scale;
    let vs = emitter_vel.dot(dir) * doppler_scale;
    let num = (speed_of_sound + vl).max(speed_of_sound * 0.25);
    let den = (speed_of_sound + vs).max(speed_of_sound * 0.25);
    (num / den).clamp(0.25, 4.0)
}

/// Applies acoustic occlusion attenuation & low-pass EQ filtering (`occlusion` in `0.0..=1.0`).
pub fn apply_occlusion(settings: &mut Settings, occlusion: f32) {
    let occ = occlusion.clamp(0.0, 1.0);
    if occ <= 0.01 {
        return;
    }
    settings.gain *= 1.0 - 0.5 * occ;
    settings.effects.push(Effect {
        id: OCCLUSION_EQ_FX_ID,
        kind: "EqualizerSoundEffect".to_string(),
        p: vec![0.0, -6.0 * occ, -22.0 * occ],
    });
}

fn key(r: Ref) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    r.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    #[test]
    fn audio_terrain_attachment_and_group_graph() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let ws = d.workspace().unwrap();
        let terrain = d.dom.insert(ws, InstanceBuilder::new("Terrain"));
        let a = d.dom.insert(
            terrain,
            InstanceBuilder::new("Attachment").with_property(
                "CFrame",
                rbx_dom_weak::types::CFrame::new(
                    rbx_dom_weak::types::Vector3::new(60., 0., 0.),
                    rbx_dom_weak::types::Matrix3::identity(),
                ),
            ),
        );
        let master = d.dom.insert(
            root,
            InstanceBuilder::new("SoundGroup").with_property("Volume", 0.5f32),
        );
        let category = d.dom.insert(
            master,
            InstanceBuilder::new("SoundGroup").with_property("Volume", 0.25f32),
        );
        let disabled = d.dom.insert(
            category,
            InstanceBuilder::new("EchoSoundEffect").with_property("Enabled", false),
        );
        let _ = disabled;
        d.dom.insert(
            category,
            InstanceBuilder::new("EqualizerSoundEffect").with_property("Priority", 3i32),
        );
        d.dom.insert(
            category,
            InstanceBuilder::new("ReverbSoundEffect").with_property("Priority", 1i32),
        );
        let sound = d.dom.insert(
            a,
            InstanceBuilder::new("Sound")
                .with_property("SoundGroup", category)
                .with_property("RollOffMinDistance", 6f32)
                .with_property("RollOffMaxDistance", 120f32),
        );
        let (groups, s) = settings(&d, sound, Vec3::ZERO, Vec3::X, None);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].1.gain * groups[1].1.gain, 0.125);
        assert_eq!(groups[1].1.effects.len(), 2);
        assert_eq!(groups[1].1.effects[0].kind, "EqualizerSoundEffect");
        assert_eq!(groups[1].1.effects[1].kind, "ReverbSoundEffect");
        assert!((s.gain - 0.1).abs() < 1e-6);
        assert_eq!(s.pan, Some(1.));
        let (_, s) = settings(
            &d,
            sound,
            Vec3::ZERO,
            Vec3::X,
            Some((
                1,
                Some(Xform {
                    pos: Vec3::new(60., 0., 0.),
                    rot: Mat3::IDENTITY,
                }),
                None,
            )),
        );
        assert_eq!(s.gain, 1.);
    }

    #[test]
    fn ambient_reverb_doppler_and_occlusion_work() {
        let mut d = Document::new_place();
        let root = d.dom.root_ref();
        let ws = d.workspace().unwrap();
        let ss = d.find_child(root, "SoundService").unwrap();
        d.set_prop_live(ss, "AmbientReverb".into(), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(9))); // Cave
        let car = d.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property(
                    "CFrame",
                    rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(100.0, 0.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    ),
                )
                .with_property(
                    "AssemblyLinearVelocity",
                    rbx_dom_weak::types::Vector3::new(-200.0, 0.0, 0.0), // approaching listener at origin
                ),
        );
        let sound = d.dom.insert(car, InstanceBuilder::new("Sound"));
        let (groups, mut s) = settings(&d, sound, Vec3::ZERO, Vec3::X, None);
        assert_eq!(groups.len(), 1, "AmbientReverb should inject shared master reverb bus");
        assert_eq!(groups[0].1.effects[0].kind, "ReverbSoundEffect");

        let approach = doppler_factor(&d, sound, Vec3::ZERO, Vec3::ZERO);
        assert!(approach > 1.1, "approaching emitter should pitch up: {approach}");
        d.set_prop_live(
            car,
            "AssemblyLinearVelocity".into(),
            Variant::Vector3(rbx_dom_weak::types::Vector3::new(200.0, 0.0, 0.0)),
        );
        let recede = doppler_factor(&d, sound, Vec3::ZERO, Vec3::ZERO);
        assert!(recede < 0.9, "receding emitter should pitch down: {recede}");

        let g0 = s.gain;
        apply_occlusion(&mut s, 0.8);
        assert!(s.gain < g0 * 0.7, "occlusion should attenuate gain");
        assert!(s.effects.iter().any(|e| e.kind == "EqualizerSoundEffect"));
    }
}
