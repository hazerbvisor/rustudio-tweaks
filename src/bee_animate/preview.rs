use super::{
    extras::*,
    host::{BeeAnimatePlugin, PLUGIN_ID},
    ops::ticks_per_frame,
};
use crate::app::Editor;
use rbx_dom_weak::types::Ref;
use rustudio_core::math::{cf_inv, cf_mul};
use rustudio_render::render::TexMode;

// Client windows use their player IDs. Reserve a separate display for the edit monitor.
const MONITOR: u64 = u64::MAX - 1;
impl Editor {
    pub(crate) fn sync_bee_preview(&mut self, immersive: bool) {
        let Some(host) = self.plugins.native_mut().find_mut(PLUGIN_ID) else {
            return;
        };
        let Some(bee) = host.plugin.as_any_mut().downcast_mut::<BeeAnimatePlugin>() else {
            return;
        };
        let game = &mut self.game;
        let open = host.widget_open && !immersive && !game.is_playing();
        let fx = &bee.extras.camera_fx;
        let state = &bee.inner.state;
        let Some(renderer) = game.renderer.as_mut() else {
            return;
        };
        // Ghosts are real mesh draws in the transparent pass, excluded from the camera feed.
        if let Some(r) = bee.ghost_id {
            if renderer.item_draws(r).is_some() {
                renderer.remove_item(r)
            }
        }
        if open && fx.enabled && fx.pip_preview {
            let mut c = game.cam.clone();
            if let Some(view) = evaluate_camera_fx(fx, state.playback.playhead, state.frame_rate) {
                c.pos = view.pos;
                c.pitch = view.pitch;
                c.yaw = view.yaw;
                c.fov_deg = view.fov_deg;
            }
            bee.monitor = game.camera_monitor(c, MONITOR);
        } else if bee.monitor.take().is_some() {
            if let Some(rs) = game.render_state.as_ref() {
                renderer.drop_extra_viewport(rs, MONITOR)
            }
        }
        let onion = &bee.extras.onion_skin;
        if !open || !onion.enabled || !onion.solid {
            return;
        }
        let Some(renderer) = game.renderer.as_mut() else {
            return;
        };
        let mut draws = vec![];
        for e in std::iter::once(&bee.inner).chain(bee.project.actors.iter().map(|a| &a.editor)) {
            let state = &e.state;
            let Some(data) = &state.animation_data else {
                continue;
            };
            let step = ticks_per_frame(state.frame_rate) * onion.frame_step.max(1) as i32;
            for (count, dir, rgb) in [
                (onion.before_count, -1, onion.past),
                (onion.after_count, 1, onion.future),
            ] {
                for i in 1..=count.min(5) {
                    let t = state.playback.playhead + dir * i as i32 * step;
                    if t < 0 || t > data.metadata.end_tick {
                        continue;
                    }
                    let world = sample_rig_world_at(state, &game.doc, t);
                    for (name, xf) in world {
                        let Some(&r) = state.rig_cache.part_refs.get(&name) else {
                            continue;
                        };
                        let Some(&idx) = game.scene.index.get(&r) else {
                            continue;
                        };
                        let Some(mut draw) =
                            renderer.item_draws(r).and_then(|v| v.first()).copied()
                        else {
                            continue;
                        };
                        if draw.alpha <= 0.001 {
                            continue;
                        }
                        let local = cf_mul(&cf_inv(&game.scene.parts[idx].xf), &draw.xf);
                        draw.xf = cf_mul(&xf, &local);
                        draw.color = rgb.map(|v| (v as f32 / 255.).powi(2));
                        draw.texture = None;
                        draw.tex_mode = TexMode::None;
                        draw.surface_tint = None;
                        draw.cast_shadow = false;
                        draw.mat_layer = -1;
                        draw.reflectance = 0.;
                        draw.material = 0.;
                        draw.alpha *= onion.opacity.clamp(0., 0.95) / (i as f32).sqrt();
                        draws.push(draw);
                    }
                }
            }
        }
        if !draws.is_empty() {
            renderer.set_item(*bee.ghost_id.get_or_insert_with(Ref::new), draws);
        }
    }
}
