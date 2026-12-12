//! Studio 0.750 UIBackdropEffect. A distinct texture marker per object
//! prevents egui from batching adjacent backdrops into a single capture.
use egui::{Rect, TextureId};
use egui_wgpu::{Backdrop, BackdropUsage, CallbackResources, wgpu};
use rustudio_core::{beta, mech};
use std::sync::atomic::{AtomicU32, Ordering};
use wgpu::util::DeviceExt;

const MARKER: u64 = 0x5542_0000_0000_0000;

pub fn marker(rs: &egui_wgpu::RenderState, detail: Option<u8>, strength: u32) -> TextureId {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut renderer = rs.renderer.write();
    let resources = &mut renderer.callback_resources;
    if resources.get::<Filter>().is_none() {
        resources.insert(Filter::new(&rs.device));
        resources.insert(Backdrop {
            matches: |id| matches!(id,TextureId::User(n) if n >> 48 == MARKER >> 48),
            prepare,
        });
    }
    let tier =
        detail.unwrap_or_else(|| {
            match rustudio_core::rustudio_settings::performance_value("detail") {
                "low" => 0,
                "medium" => 1,
                _ => 2,
            }
        });
    TextureId::User(
        MARKER
            | (u64::from(NEXT.fetch_add(1, Ordering::Relaxed)) << 8)
            | (u64::from(tier) << 4)
            | u64::from(strength.min(2)),
    )
}

fn reserve(usage: &mut BackdropUsage, area: f32, screen: f32) -> bool {
    if !(area > 0.)
        || usage.count >= mech::UI_BLUR_LIMIT
        || usage.area + area > screen * mech::UI_BLUR_AREA
    {
        return false;
    }
    usage.count += 1;
    usage.area += area;
    true
}

fn gaussian(sigma: f32) -> [[f32; 4]; 9] {
    let mut data = [[0.; 4]; 9];
    let weight = |x: f32| (-x * x / (2. * sigma * sigma)).exp();
    let mut sum = 1.;
    for (i, tap) in data[1..].iter_mut().enumerate() {
        let x = (2 * i + 1) as f32;
        let w = weight(x) + weight(x + 1.);
        *tap = [x + weight(x + 1.) / w, w, 0., 0.];
        sum += 2. * w;
    }
    data[0] = [1., 1., 0., 1. / sum];
    for tap in &mut data[1..] {
        tap[1] /= sum;
    }
    data
}

struct Filter {
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

impl Filter {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("ui_blur.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("UIBlur"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            min_filter: wgpu::FilterMode::Linear,
            mag_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { pipeline, sampler }
    }

    fn bind(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        src: &wgpu::Texture,
        params: Option<&wgpu::Buffer>,
    ) -> wgpu::BindGroup {
        let view = src.create_view(&Default::default());
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&self.sampler),
            },
        ];
        if let Some(buffer) = params {
            entries.push(wgpu::BindGroupEntry {
                binding: 2,
                resource: buffer.as_entire_binding(),
            });
        }
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("UIBlur"),
            layout,
            entries: &entries,
        })
    }

    fn pass(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        src: &wgpu::Texture,
        rect: [f32; 4],
        size: [u32; 2],
        data: [[f32; 4]; 9],
    ) -> wgpu::Texture {
        let mut uniforms = [[0.; 4]; 10];
        uniforms[0] = rect;
        uniforms[1..].copy_from_slice(&data);
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("UIBlur parameters"),
            contents: bytemuck::bytes_of(&uniforms),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = self.bind(
            device,
            &self.pipeline.get_bind_group_layout(0),
            src,
            Some(&params),
        );
        let dst = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("UIBlur scratch"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = dst.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("UIBlur"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        dst
    }
}

fn prepare(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    scene: &wgpu::Texture,
    layout: &wgpu::BindGroupLayout,
    resources: &CallbackResources,
    id: TextureId,
    rect: Rect,
    usage: &mut BackdropUsage,
) -> Option<wgpu::BindGroup> {
    let TextureId::User(n) = id else { return None };
    let tier = ((n >> 4) & 3) as usize;
    let strength = (n & 3) as usize;
    if !beta::enabled(&beta::UI_BLUR)
        || !rect.is_positive()
        || !reserve(
            usage,
            rect.area(),
            scene.width() as f32 * scene.height() as f32,
        )
    {
        return None;
    }
    let filter = resources.get::<Filter>()?;
    let [w, h] = [rect.width().ceil() as u32, rect.height().ceil() as u32];
    let region = [rect.left(), rect.top(), rect.width(), rect.height()];
    let result = if tier == 2 {
        // Include the vertical kernel halo in the horizontal pass. The
        // horizontal samples themselves can read directly outside the rect.
        let mut taps = gaussian(mech::UI_BLUR_SIGMA[strength]);
        let pad = 16.min((device.limits().max_texture_dimension_2d - h) / 2);
        let scratch = filter.pass(
            device,
            encoder,
            scene,
            [
                region[0],
                region[1] - pad as f32,
                region[2],
                region[3] + 2. * pad as f32,
            ],
            [w, h + 2 * pad],
            taps,
        );
        taps[0][1] = 0.;
        taps[0][2] = 1.;
        filter.pass(
            device,
            encoder,
            &scratch,
            [0., pad as f32, w as f32, h as f32],
            [w, h],
            taps,
        )
    } else {
        let low = tier == 0;
        let passes = if low { 1 } else { 2 };
        let pre = strength + usize::from(low);
        let mut src = scene.clone();
        let mut bounds = region;
        let mut size = [w, h];
        let mut data = [[0.; 4]; 9];
        let mut levels = Vec::new();
        // Low captures at half resolution before the pyramid.
        for i in 0..(usize::from(low) + pre + passes) {
            levels.push(size);
            size = size.map(|n| n.div_ceil(2));
            if !low || i > 0 {
                data[0] = [2., mech::UI_BLUR_DOWN, mech::UI_BLUR_DOWN, 0.];
            }
            src = filter.pass(device, encoder, &src, bounds, size, data);
            bounds = [0., 0., size[0] as f32, size[1] as f32];
        }
        let offset = mech::UI_BLUR_UP[tier][strength];
        data[0] = [3., offset, offset, 0.];
        for i in 0..passes {
            let dst = if i + 1 == passes {
                [w, h]
            } else {
                levels.pop().unwrap()
            };
            src = filter.pass(device, encoder, &src, bounds, dst, data);
            bounds = [0., 0., dst[0] as f32, dst[1] as f32];
        }
        src
    };
    Some(filter.bind(device, layout, &result, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paired_taps_match_all_33_samples() {
        for sigma in mech::UI_BLUR_SIGMA {
            let data = gaussian(sigma);
            let mut sum = data[0][3];
            for (i, t) in data[1..].iter().enumerate() {
                sum += 2. * t[1];
                let x = (2 * i + 1) as f32;
                for (p, w) in [(x, 1. - (t[0] - x)), (x + 1., t[0] - x)] {
                    assert!(
                        (t[1] * w - data[0][3] * (-p * p / (2. * sigma * sigma)).exp()).abs()
                            < 1e-6
                    );
                }
            }
            assert!((sum - 1.).abs() < 1e-6);
        }
    }
    #[test]
    fn frame_limits() {
        let mut usage = BackdropUsage::default();
        assert!(reserve(&mut usage, 100., 100.));
        assert!(!reserve(&mut usage, 51., 100.));
        assert!(reserve(&mut usage, 50., 100.));
        let mut usage = BackdropUsage::default();
        for _ in 0..10 {
            assert!(reserve(&mut usage, 1., 100.));
        }
        assert!(!reserve(&mut usage, 1., 100.));
    }
}
