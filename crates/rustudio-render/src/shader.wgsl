const VIEWPORT_SAMPLES: i32 = 4;

//#if PIXEL_PROBE
struct PixelProbeEvent {
    info: vec4<f32>,
    albedo_rough: vec4<f32>,
    normal_f0: vec4<f32>,
    ambient_sky: vec4<f32>,
    outdoor_lgsun: vec4<f32>,
    env_diff_shadow: vec4<f32>,
    env_spec_fog: vec4<f32>,
    sun_diff_pad: vec4<f32>,
    sun_spec_pad: vec4<f32>,
    local_diff_pad: vec4<f32>,
    local_spec_pad: vec4<f32>,
    out_rgb_pad: vec4<f32>,
};
struct PixelProbeBuf {
    target_x: u32,
    target_y: u32,
    count: atomic<u32>,
    _pad: u32,
    events: array<PixelProbeEvent, 16>,
};
@group(3) @binding(0) var<storage, read_write> pixel_probe: PixelProbeBuf;

fn pixel_probe_push(
    clip_pos: vec4<f32>,
    stage: f32,
    flags: u32,
    alpha: f32,
    albedo: vec3<f32>,
    rough: f32,
    normal: vec3<f32>,
    f0: f32,
    ambient: vec3<f32>,
    sv: f32,
    outdoor: vec3<f32>,
    lgy: f32,
    env_diff: vec3<f32>,
    shadow: f32,
    env_spec: vec3<f32>,
    fog_f: f32,
    sun_diff: vec3<f32>,
    sun_spec: vec3<f32>,
    local_diff: vec3<f32>,
    local_spec: vec3<f32>,
    out_rgb: vec3<f32>,
) {
    if (u32(clip_pos.x) == pixel_probe.target_x && u32(clip_pos.y) == pixel_probe.target_y) {
        let idx = atomicAdd(&pixel_probe.count, 1u);
        if (idx < 16u) {
            pixel_probe.events[idx] = PixelProbeEvent(
                vec4<f32>(stage, f32(flags), clip_pos.z, alpha),
                vec4<f32>(albedo, rough),
                vec4<f32>(normal, f0),
                vec4<f32>(ambient, sv),
                vec4<f32>(outdoor, lgy),
                vec4<f32>(env_diff, shadow),
                vec4<f32>(env_spec, fog_f),
                vec4<f32>(sun_diff, 0.0),
                vec4<f32>(sun_spec, 0.0),
                vec4<f32>(local_diff, 0.0),
                vec4<f32>(local_spec, 0.0),
                vec4<f32>(out_rgb, 0.0),
            );
        }
    }
}
//#endif

// rustudio viewport shader: sky, parts, lines, shadows and the final image.
//
// Lighting follows Roblox Studio's own shaders and measurements (see
// docs/MECHANICS.md, "Lighting"): colours are linearised by squaring (gamma 2.0),
// light = Ambient + max(OutdoorAmbient - Ambient, 0) x sky visibility
// + sun x shadow + local lights, the scene is drawn into a float target,
// and the post pass applies exposure, the tone mapper (Default: Studio's
// measured curve; Retro: sqrt), colour correction and bloom.

struct Globals {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>, // camera-relative (camera at the origin): world = cam_pos + (inv * ndc).xyz / w
    cam_pos: vec4<f32>,
    sun_dir: vec4<f32>,      // xyz toward the sun, w irradiance (0.5 x Brightness)
    sun_color: vec4<f32>,    // rgb (ColorShift_Top hue, average 1), w LightingStyle (0 Realistic, 1 Soft)
    ambient: vec4<f32>,      // Ambient (squared)
    outdoor: vec4<f32>,      // max(OutdoorAmbient - Ambient, 0) (squared)
    sky_top: vec4<f32>,
    sky_horizon: vec4<f32>,
    params: vec4<f32>,       // x lights, y exposure (2^ExposureCompensation), z tonemapper (0 Default, 1 Retro), w sky (0 gradient, 1 box)
    fog: vec4<f32>,          // x FogStart, y FogEnd, z on, w sky brightness
    fog_color: vec4<f32>,
    cc: vec4<f32>,           // ColorCorrection Brightness, Contrast, Saturation, on
    cc_tint: vec4<f32>,      // TintColor, w Bloom Intensity
    bloom: vec4<f32>,        // x Threshold, y Size (BloomEffect units, 24 = Studio's glow), z shadows on
    sun_casc: array<mat4x4<f32>, 4>, // the sun's shadow cascades: world to the tile's (u, v, depth)
    sun_sphere: array<vec4<f32>, 4>, // each cascade's sphere: centre, radius squared
    sun_rect: array<vec4<f32>, 4>,   // each tile in the atlas: corner, size (UV)
    sky_rot: vec4<f32>,      // x stars (0/1), y blur size, z debug view, w 1 = the drawn sky takes the time-of-day levels (a custom Sky)
    env: array<vec4<f32>, 6>, // skybox irradiance x EnvironmentDiffuseScale (+X, -X, +Y, -Y, +Z, -Z)
    sky_tint: vec4<f32>,     // the sky (and its light) by time of day: 1 by day, a dim blue at dusk, 0 deep at night
    lightgrid: vec4<f32>,    // xyz Studio's light grid's first voxel, w studs out along the normal (0 = none yet)
    atmos: vec4<f32>,        // Atmosphere: rgb haze band colour, w band strength at the horizon (0 = none)
    env_spec: vec4<f32>,     // x EnvironmentSpecularScale (0 when the Technology has no sky reflection), y roughness
    lightocc: vec4<f32>,     // xyz the light occupancy grid's first voxel, w studs per voxel (0 = no grid)
    atmos_cube: array<vec4<f32>, 6>, // Atmosphere haze toward +X, -X, +Y, -Y, +Z, -Z (irradiance x FogColor)
    atmos_sky: vec4<f32>,    // x fogOffset.x, y fogOffset.y, z Glare, w Offset
    atmos_glare: vec4<f32>,  // xyz glare exponents (from Decay)
    env_indoor: array<vec4<f32>, 6>, // AmbientCube[6..11]: indoor environment irradiance x EnvironmentDiffuseScale
    sky_grad: array<vec4<f32>, 2>,   // SkyGradientTop (c0^2, w EnvDiffuse), SkyGradientBottom (c1^2, w EnvSpecular)
    lamp1: vec4<f32>,        // Lamp1: the back light (faces turned away from the sun / moon), rgb
    ssao: vec4<f32>,         // half projection diagonal, near plane, SSAO on
    dof: vec4<f32>,
    perf: vec4<f32>,         // x shading detail, y 1 = flat probe (see render.rs), z/w spare
    low_ambient: vec4<f32>,
    low_outdoor: vec4<f32>,
    sun_disc: vec4<f32>,       // xyz true astronomical sun direction, w tan(SunAngularSize/2) (0 = hidden)
    sun_disc_color: vec4<f32>, // xyz linear HDR sun colour (pre-texture, pre-atmos), w 1 = sample bound sun tex, 0 = procedural disc
    moon_disc: vec4<f32>,      // xyz moon direction, w tan(MoonAngularSize/2) (0 = hidden)
    moon_disc_color: vec4<f32>, // xyz linear HDR moon colour (pre-texture, pre-atmos), w 1 = sample bound moon tex, 0 = procedural disc
};

struct Light {
    pos_range: vec4<f32>,    // position, Range
    color: vec4<f32>,        // rgb colour^2 x Brightness, w kind (0 point, 1 spot, 2 surface)
    dir: vec4<f32>,          // spot / surface direction, w cos(half angle)
    extra: vec4<f32>,        // surface: half width / height of the face, z 1 = Shadows (parts block it), w unused
    surface_u: vec4<f32>,
    surface_v: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
//#if STORAGE_LIGHTS
@group(0) @binding(1) var<storage, read> lights: array<Light>;
//#else
@group(0) @binding(1) var<uniform> lights: array<Light, 64>;
//#endif

//#if FULL_BINDINGS
// The lights per world cell (light_cells.rs): 28-word header for three nested
// cascades (near, mid, and tight-AABB far), cell start tables, concatenated
// light indices, then cull records.
@group(0) @binding(23) var<storage, read> light_cells: array<u32>;
//#endif

/// The lights a surface walks: its cascade cell's listing (`listed`), empty
/// when outside every light's reach, or every light when reduced bindings or
/// overflow disable the grid.
struct LightSpan { start: u32, end: u32, listed: bool, cull: u32 };
fn light_span(world: vec3<f32>) -> LightSpan {
    var s: LightSpan;
    s.start = 0u;
    s.listed = false;
    s.cull = 0u;
//#if STORAGE_LIGHTS
    s.end = u32(g.params.x);
//#else
    s.end = min(u32(g.params.x), 64u);
//#endif
//#if FULL_BINDINGS
    let size0 = bitcast<f32>(light_cells[3]);
    if (size0 > 0.0) {
        let first = light_cells[23];
        let cull_base = light_cells[7];
        let origin0 = vec3<f32>(bitcast<f32>(light_cells[0]), bitcast<f32>(light_cells[1]), bitcast<f32>(light_cells[2]));
        let dims0 = vec3<i32>(i32(light_cells[4]), i32(light_cells[5]), i32(light_cells[6]));
        let c0 = vec3<i32>(floor((world - origin0) / size0));
        if (all(c0 >= vec3<i32>(0)) && all(c0 < dims0)) {
            let at = 28u + u32(c0.x + dims0.x * (c0.y + dims0.y * c0.z));
            s.start = light_cells[at];
            s.end = light_cells[at + 1u];
            s.listed = true;
            s.cull = cull_base + 8u * (s.start - first);
            return s;
        }
        let size1 = bitcast<f32>(light_cells[11]);
        if (size1 > 0.0) {
            let origin1 = vec3<f32>(bitcast<f32>(light_cells[8]), bitcast<f32>(light_cells[9]), bitcast<f32>(light_cells[10]));
            let dims1 = vec3<i32>(i32(light_cells[12]), i32(light_cells[13]), i32(light_cells[14]));
            let c1 = vec3<i32>(floor((world - origin1) / size1));
            if (all(c1 >= vec3<i32>(0)) && all(c1 < dims1)) {
                let at = light_cells[15] + u32(c1.x + dims1.x * (c1.y + dims1.y * c1.z));
                s.start = light_cells[at];
                s.end = light_cells[at + 1u];
                s.listed = true;
                s.cull = cull_base + 8u * (s.start - first);
                return s;
            }
        }
        let starts2 = light_cells[19];
        if (starts2 > 0u) {
            let origin2 = vec3<f32>(bitcast<f32>(light_cells[16]), bitcast<f32>(light_cells[17]), bitcast<f32>(light_cells[18]));
            let inv2 = vec3<f32>(bitcast<f32>(light_cells[20]), bitcast<f32>(light_cells[21]), bitcast<f32>(light_cells[22]));
            let dims2 = vec3<i32>(i32(light_cells[24]), i32(light_cells[25]), i32(light_cells[26]));
            let c2 = vec3<i32>(floor((world - origin2) * inv2));
            if (all(c2 >= vec3<i32>(0)) && all(c2 < dims2)) {
                let at = starts2 + u32(c2.x + dims2.x * (c2.y + dims2.y * c2.z));
                s.start = light_cells[at];
                s.end = light_cells[at + 1u];
                s.listed = true;
                s.cull = cull_base + 8u * (s.start - first);
                return s;
            }
        }
        // Grid is active and `world` is outside every light's reach.
        s.end = 0u;
        s.listed = true;
    }
//#endif
    return s;
}
fn light_index(s: LightSpan, j: u32) -> u32 {
//#if FULL_BINDINGS
    if (s.listed) { return light_cells[j]; }
//#endif
    return j;
}
/// Whether listing `j` of a listed span gives `world` (facing `n`) no light
/// at all, from its cull record alone (light_cells.rs), without reading the
/// light: past its reach, or (point and spot lights: local_light's N·L and
/// cone) behind the surface or outside the cone, each with a margin so only
/// exact zeros are skipped; false when not listed.
fn light_culled(s: LightSpan, j: u32, world: vec3<f32>, n: vec3<f32>) -> bool {
//#if FULL_BINDINGS
    if (s.listed) {
        let o = s.cull + 8u * (j - s.start);
        let dv = vec3<f32>(bitcast<f32>(light_cells[o]), bitcast<f32>(light_cells[o + 1u]), bitcast<f32>(light_cells[o + 2u])) - world;
        let r = bitcast<f32>(light_cells[o + 3u]);
        let d2 = dot(dv, dv);
        if (d2 >= r * r) { return true; }
        // (a SurfaceLight, negative reach: lit from its face, wrapped N·L)
        if (r < 0.0) { return false; }
        let d = sqrt(d2);
        if (dot(n, dv) < -1e-4 * d) { return true; }
        let axis = vec3<f32>(bitcast<f32>(light_cells[o + 4u]), bitcast<f32>(light_cells[o + 5u]), bitcast<f32>(light_cells[o + 6u]));
        let cosine = bitcast<f32>(light_cells[o + 7u]);
        return dot(-dv, axis) < (cosine - 1e-4) * d;
    }
//#endif
    return false;
}
@group(0) @binding(2) var sky_tex: texture_cube<f32>;
@group(0) @binding(3) var sky_sampler: sampler;
// The sun's shadow cascades (sun_shadow.rs): EVSM moments, four tiles.
@group(0) @binding(4) var sun_evsm_tex: texture_2d<f32>;
@group(0) @binding(11) var lightgrid_tex: texture_3d<f32>;
// Local light shadows (Studio's Future path, Studio measurements "Local light
// shadows"): EVSM moments per cube face, packed in one atlas.
struct ShadowSlot {
    vp: array<mat4x4<f32>, 6>, // per face (+X, −X, +Y, −Y, +Z, −Z): view-projection
    pos: vec4<f32>,            // light position, w 1 / Range
    tile: vec4<f32>,           // x fade-in, yz the light's face block in the atlas (uv), w a face's side (lshadow.rs)
};
// (Bindings 14, 15, 17 and 21 are left out of the reduced binding set for
// OpenGL's 16 texture units / WebGL2 & OpenGL 4.0 without storage buffers: render.rs REDUCED_BINDINGS.)
//#if FULL_BINDINGS
@group(0) @binding(15) var lshadow_tex: texture_2d<f32>;
//#endif
@group(0) @binding(16) var lshadow_sampler: sampler;
//#if FULL_BINDINGS
@group(0) @binding(17) var<storage, read> lshadow_slots: array<ShadowSlot>;
//#endif
@group(0) @binding(20) var localgrid_tex: texture_3d<f32>;
//#if STANDARD_BINDINGS
@group(0) @binding(12) var lightocc_tex: texture_3d<f32>;
// The scene environment probe (env_probe.rs): PrefilteredEnvIndoorTexture
// and PrefilteredEnvBlendTargetTexture, linear RGB, 128 px, 8 levels.
@group(0) @binding(13) var indoor_tex: texture_cube<f32>;
//#endif
//#if FULL_BINDINGS
@group(0) @binding(21) var indoor_next: texture_cube<f32>;
@group(0) @binding(14) var brdf_lut: texture_2d<f32>;
//#endif

//#if STANDARD_BINDINGS
@group(2) @binding(0) var glass_scene: texture_2d<f32>;
@group(2) @binding(1) var glass_depth: texture_2d<f32>;

fn glass_scene_at(rel: vec3<f32>, normal: vec3<f32>, alpha: f32) -> vec4<f32> {
    let delta = -rel;
    let eta = mix(0.66, 1.0, (1.0 - alpha) * (1.0 - alpha));
    let projected = g.view_proj * vec4<f32>(rel, 1.0);
    let displaced = g.view_proj * vec4<f32>(
        -(delta * (1.0 + 3.0 * eta / max(dot(delta, normal), 0.01)) + normal * (3.0 * (1.0 - eta))), 1.0);
    let uv = projected.xy / projected.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    let refracted = displaced.xy / displaced.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    let edge = refracted - vec2<f32>(0.5);
    let offset = (refracted - uv) * clamp(vec2<f32>(1.0) - 4.0 * edge * edge, vec2<f32>(0.0), vec2<f32>(1.0));
    let size = vec2<f32>(textureDimensions(glass_scene));
    let bias = offset / max(length(offset), 1e-8) / size;
    var behind = 1e9;
    for (var side = -1; side <= 1; side += 2) {
        let test_uv = clamp(refracted + f32(side) * bias, vec2<f32>(0.0), vec2<f32>(1.0));
        let pixel = clamp(vec2<i32>(test_uv * size), vec2<i32>(0), vec2<i32>(size) - vec2<i32>(1));
        // Reversed-Z infinite-far depth (near / view_z) -> linear view_z (matching projected.w).
        let z = textureLoad(glass_depth, pixel, 0).r;
        if (z > 0.0) {
            behind = min(behind, g.ssao.z / z);
        }
    }
    let s = textureSampleLevel(glass_scene, sky_sampler, uv + offset * clamp(behind - projected.w, 0.0, 1.0), 0.0);
    return vec4<f32>(scene_dec(s.rgb), s.a);
}
//#endif

fn sq(c: vec3<f32>) -> vec3<f32> {
    return c * c;
}

// DefaultUnifiedNeonFS.0..3: 4 * pow(1.35 * encoded Color3, 4).
// Instance colours are already squared, so square again in linear space.
const NEON_GLOW: f32 = 13.286025; // 4 * 1.35^4

// See-through Neon, as Studio draws it (Laser Tag RenderDoc captures,
// checks/laser-tag-parity/render/findings.md): DefaultUnifiedNeonFS writes
// e = sqrt(clamp(L × Exposure_DoFDistance.y)) (CB0[20].y = 0.25 × exposure)
// with alpha 1 − visibility × Transparency, and the pipeline blends
// SrcAlpha / InvSrcAlpha into the R10G10B10A2_UNORM scene, i.e. in that
// square-root encoding; ImageProcessFXCompositionLinearFS decodes 4 e².
// The scene here is linear float, so the encoded blend is done against the
// opaque snapshot (glass_scene) and returned premultiplied: exact over the
// opaque scene, see-through layers between keep their (1 − alpha) share.
fn neon_over_scene(glow: vec3<f32>, a: f32, frag: vec2<f32>) -> vec4<f32> {
//#if STANDARD_BINDINGS
    let k = 0.25 * max(g.params.y, 1e-4);
    let size = vec2<i32>(textureDimensions(glass_scene));
    let behind = max(textureLoad(glass_scene, clamp(vec2<i32>(frag), vec2<i32>(0), size - vec2<i32>(1)), 0).rgb, vec3<f32>(0.0));
    let e = a * sqrt(clamp(glow * k, vec3<f32>(0.0), vec3<f32>(1.0)))
        + (1.0 - a) * sqrt(clamp(behind * k, vec3<f32>(0.0), vec3<f32>(1.0)));
    let blended = e * e / k;
    return vec4<f32>(max(blended - (1.0 - a) * behind, vec3<f32>(0.0)), a);
//#else
    return vec4<f32>(glow * a, a);
//#endif
}
// Terrain water: the share of the sun its colour takes (all of it, shadowed,
// as Studio's LQ water: CB0[15] × skylight shadow), and
// how opaque its surface is seen from below (Studio draws it as the lit
// colour; estimated from an offline Studio's underwater shot).
const WATER_SUN: f32 = 1.0;
const WATER_BELOW_ALPHA: f32 = 0.9;
// With the camera under water, Studio draws the surface over it (terrain
// Place A) but none of the water's walls to air (Place B F4, round 25): only
// faces whose normal is at least this upright are drawn then (fog.z 2 is
// the underwater fog).
const WATER_INSIDE_MIN_UP: f32 = 0.5;
// Local lights (fitted to Studio, RMS ~3 levels): full strength out to
// LIGHT_FADE_START x Range, then x = d - 0.7 Range fades as
// 110 / (110 + x^2) times a smoothstep window to 0 at Range.
const LIGHT_FADE_START: f32 = 0.71; // Studio light record: inner = 0.71 × Range (mech::LIGHT_INNER)
const LIGHT_FALLOFF_K: f32 = 110.0;

// Glass reflection (fitted to Studio's Glass cubes, day and unlit).

/// ImageProcessFXCompositionLinearFS consumes linear scene values and emits
/// the rational curve directly. Its coefficients already map to display colour;
/// applying a second square root lifted highlights and flattened contrast.
fn tonemap(x: vec3<f32>) -> vec3<f32> {
    let y = max(x, vec3<f32>(0.0));
    if (g.params.z >= 0.5) { return sqrt(clamp(y,vec3<f32>(0.0),vec3<f32>(1.0))); }
    let mapped = y * (0.3 * y + vec3<f32>(0.4)) / (y * (0.3 * y + vec3<f32>(0.38)) + vec3<f32>(0.12));
    return clamp(mapped,vec3<f32>(0.0),vec3<f32>(1.0));
}

/// Split-sum environment BRDF terms (A, B) for a roughness and N·V: the
/// analytic fit to the usual lookup table (Karis 2014, mobile). Studio
/// reads PrecomputedBRDFTexture at (roughness, N·V).
fn env_brdf(rough: f32, nv: f32) -> vec2<f32> {
    let q = rough * vec4<f32>(-1.0, -0.0275, -0.572, 0.022) + vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let a004 = min(q.x * q.x, exp2(-9.28 * nv)) * q.x + q.y;
    return vec2<f32>(-1.04, 1.04) * a004 + q.zw;
}

/// Distance falloff of a local light at distance `d` with range `r`.
fn light_falloff(d: f32, r: f32) -> f32 {
    let start = LIGHT_FADE_START * r;
    let x = clamp(d, start, r) - start;
    let t = x / max(r - start, 1e-4);
    let window = 2.0 * t * t * t - 3.0 * t * t + 1.0;
    return window * LIGHT_FALLOFF_K / (LIGHT_FALLOFF_K + x * x);
}

// Atmosphere: Studio's AdvSkyFS. The
// sky shows through the haze by t = exp2(fogOffset.x / (0.001 +
// max(dir.y, 1e-5)^fogOffset.y)); the haze is the skybox's irradiance cube
// times FogColor, plus the sun's glare; sky = mix(haze, skybox, t).

/// How much of the skybox shows through the haze in this direction (1 = no Atmosphere).
fn atmos_t(dir: vec3<f32>) -> f32 {
    if (g.atmos.w < 0.5) {
        return 1.0;
    }
    let y = max(dir.y, 1e-5);
    return clamp(exp2(g.atmos_sky.x / (ATMOS_T_EPS + pow(y, g.atmos_sky.y))), 0.0, 1.0);
}

/// The haze in this direction: the irradiance cube weighted by dir² (AdvSkyFS).
fn atmos_haze(dir: vec3<f32>) -> vec3<f32> {
    let p = clamp(dir, vec3<f32>(0.0), vec3<f32>(1.0));
    let n = clamp(-dir, vec3<f32>(0.0), vec3<f32>(1.0));
    let p2 = p * p;
    let n2 = n * n;
    return g.atmos_cube[0].rgb * p2.x + g.atmos_cube[1].rgb * n2.x
        + g.atmos_cube[2].rgb * p2.y + g.atmos_cube[3].rgb * n2.y
        + g.atmos_cube[4].rgb * p2.z + g.atmos_cube[5].rgb * n2.z;
}

fn sky_color(dir: vec3<f32>) -> vec3<f32> {
    return sky_color_lod(dir, 0.0);
}

/// The sky as a surface of this roughness reflects it: Studio reads its
/// prefiltered cube at mip roughness × ENV_SPEC_LOD_SPAN; here that span
/// ends at the skybox's coarsest mip.
fn sky_rough(dir: vec3<f32>, rough: f32) -> vec3<f32> {
    let top = f32(textureNumLevels(sky_tex)) - 1.0;
    return sky_color_lod(dir, max(top - ENV_SPEC_LOD_SPAN * (1.0 - rough), 0.0));
}

fn sky_color_lod(dir: vec3<f32>, lod: f32) -> vec3<f32> {
    return sky_color_lod_k(dir, lod, vec3<f32>(1.0));
}

/// Studio's PrefilteredEnvTexture at `lod_from_base` (0..5 from the 128px
/// base mip). When Atmosphere is baked into the prefiltered mips of `sky_tex`
/// (`g.atmos_glare.w > 0.5`), those mips already contain AdvSkyEnvFS
/// (sky + haze + sun glare) GGX-prefiltered and sqrt(lin / 4) encoded, so
/// sampling stays smooth across the horizon instead of dropping to haze at
/// dir.y <= 0.
fn env_sky_lod(dir: vec3<f32>, lod_from_base: f32) -> vec3<f32> {
    let top = f32(textureNumLevels(sky_tex)) - 1.0;
    let lod = min(max(top - (ATMOS_ENV_CUBE_LEVELS - 1.0), 0.0) + lod_from_base, top);
    if (g.atmos_glare.w > 0.5 && g.params.w > 0.5) {
        let t = textureSampleLevel(sky_tex, sky_sampler, dir, lod).rgb;
        return 4.0 * sq(t);
    }
    return sky_color_lod(dir, lod);
}

/// The drawn sky's time-of-day level in this direction, squared: Studio's
/// SkyVS / AdvSkyVS multiply the skybox texel by
/// mix(c1, c0, clamp(worldY / 1700, 0, 1)) and the FS squares it (c0, c1 from
/// SkyGradientTop / Bottom, unsquared). The skybox mesh is a cube centered on
/// the camera with half-extent 1350 for AdvSky (with Atmosphere) and 2700 for
/// plain Sky (without Atmosphere).
fn sky_level(dir: vec3<f32>) -> vec3<f32> {
    if (g.sky_rot.w <= 0.0) {
        return vec3<f32>(1.0);
    }
    let m = max(max(abs(dir.x), abs(dir.y)), abs(dir.z));
    let half_extent = select(2700.0, 1350.0, g.atmos.w > 0.5);
    let cube_y = dir.y * half_extent / max(m, 1e-5);
    let q = clamp(cube_y * (1.0 / 1700.0), 0.0, 1.0);
    let l = mix(sqrt(max(g.sky_grad[1].rgb, vec3<f32>(0.0))), sqrt(max(g.sky_grad[0].rgb, vec3<f32>(0.0))), q);
    return l * l;
}

/// sky_color_lod with the skybox's texels (before any haze) times `k`.
fn sky_color_lod_k(dir: vec3<f32>, lod: f32, k: vec3<f32>) -> vec3<f32> {
    var c: vec3<f32>;
    if (g.params.w > 0.5) {
        // Skybox faces (custom or default sky512_*), dimmed by time-of-day levels.
        let t = textureSampleLevel(sky_tex, sky_sampler, dir, lod).rgb;
        c = sq(t) * k;
    } else {
        let h = clamp(dir.y, -1.0, 1.0);
        c = mix(g.sky_horizon.rgb, g.sky_top.rgb, pow(clamp(h, 0.0, 1.0), 0.55));
        if (h < 0.0) {
            c = mix(g.sky_horizon.rgb, g.sky_horizon.rgb * 0.55, clamp(-h * 3.0, 0.0, 1.0));
        }
        c = c * k;
    }
    if (g.atmos.w < 0.5) {
        return c;
    }
    let t = atmos_t(dir);
    // The sun's glare: Lamp0Color x clamp((0.5 + 0.5 dot(dir, toward sun))^exp x (1 - t)) x Glare.
    let gl = clamp(pow(vec3<f32>(0.5 + 0.5 * dot(dir, normalize(g.sun_dir.xyz))), g.atmos_glare.xyz) * (1.0 - t),
        vec3<f32>(0.0), vec3<f32>(1.0)) * g.atmos_sky.z;
    let haze = atmos_haze(dir) + g.sun_color.rgb * g.sun_dir.w * gl;
    return mix(haze, c, t);
}

// ------------------------------------------------------------------ sky

struct SkyOut {
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_sky(@builtin(vertex_index) i: u32) -> SkyOut {
    let x = f32(i32(i & 1u) * 4 - 1);
    let y = f32(i32(i >> 1u) * 4 - 1);
    var o: SkyOut;
    o.pos = vec4<f32>(x, y, 0.0, 1.0);
    o.ndc = vec2<f32>(x, y);
    return o;
}

/// The camera is in terrain water (fog.z 2; 3 is Atmosphere).
fn under_water() -> bool {
    return g.fog.z > 1.5 && g.fog.z < 2.5;
}

/// How fogged a point `d` studs away is: Lighting's FogStart / FogEnd fog,
/// or under terrain water (fog.z 2) Studio's exp2 curve, 2^(a − k·d) − 1
/// visible. FogStart / FogEnd use the same form (Windows 0.744 Studio:
/// k = 1 / (FogEnd − FogStart), FogParams = (k·FogEnd, 0, −k, 1)), so
/// 2^((FogEnd − d) / (FogEnd − FogStart)) − 1 is visible: not linear
///.
fn fog_amount(d: f32) -> f32 {
    if (g.fog.z > 2.5) {
        // Atmosphere: e^(−k·d), kept in exp2 form.
        return 1.0 - clamp(exp2(g.fog.x - g.fog.y * d), 0.0, 1.0);
    }
    if (g.fog.z > 1.5) {
        return 1.0 - clamp(exp2(g.fog.x - g.fog.y * d) - 1.0, 0.0, 1.0);
    }
    return 1.0 - clamp(exp2((g.fog.y - d) / max(g.fog.y - g.fog.x, 1e-3)) - 1.0, 0.0, 1.0);
}

/// The fog's colour; under water the WaterColor lit by ambient and sun.
fn fog_rgb() -> vec3<f32> {
    if (under_water()) {
        return g.fog_color.rgb * (g.ambient.rgb + g.outdoor.rgb + g.sun_color.rgb * g.sun_dir.w * max(g.sun_dir.y, 0.0));
    }
    return g.fog_color.rgb;
}

/// The fog's colour for a point: with an Atmosphere, the sky behind it
/// (Studio's FS samples its sky cube along the view ray when FogParams.w
/// is 0); otherwise fog_rgb.
fn fog_rgb_at(world: vec3<f32>) -> vec3<f32> {
    if (g.fog.z > 2.5) {
        // Studio's part FS: PrefilteredEnvTexture along the view ray at
        // mip max(Offset, visibility) x 5.
        let rel = world - g.cam_pos.xyz;
        let vis = 1.0 - fog_amount(length(rel));
        return env_sky_lod(normalize(rel), max(g.atmos_sky.w, vis) * ATMOS_FOG_MIP);
    }
    return fog_rgb();
}

fn hash3(p: vec3<f32>) -> f32 {
    return fract(sin(dot(p, vec3<f32>(12.9898, 78.233, 37.719))) * 43758.5453);
}

/// Sun celestial body (Studio's AdvSunVS / AdvSunFS): tangent-plane billboard
/// at the astronomical sun direction with angular diameter Sky.SunAngularSize,
/// modulated by Sky.SunTextureId (or a matched procedural disc fallback),
/// attenuated by Atmosphere zenith transmittance exp2(fogOffset.x), and
/// additively blended in Studio's sqrt-encoded HDR scene space so the bright
/// white core clips cleanly into Bloom.
fn add_sun_disc(c: vec3<f32>, dir: vec3<f32>) -> vec3<f32> {
    if (g.sun_disc.w <= 0.0) {
        return c;
    }
    let s = g.sun_disc.xyz;
    let cos_a = dot(dir, s);
    if (cos_a <= 0.0) {
        return c;
    }
    let u_raw = vec3<f32>(0.0, 1.0, 0.0) - s * s.y;
    let sun_up = select(
        normalize(vec3<f32>(0.0, 0.0, 1.0) - s * s.z),
        normalize(u_raw),
        length(u_raw) > 0.001,
    );
    let sun_right = cross(s, sun_up);
    let p = dir / cos_a - s;
    let q = vec2<f32>(dot(p, sun_right), dot(p, sun_up)) / g.sun_disc.w;
    if (abs(q.x) > 1.0 || abs(q.y) > 1.0) {
        return c;
    }

    var tex_rgb = vec3<f32>(1.0);
    var tex_a = 0.0;
    if (g.sun_disc_color.w > 0.5) {
        let uv = vec2<f32>(q.x * 0.5 + 0.5, 0.5 - q.y * 0.5);
        let t = textureSampleLevel(tex, tex_sampler, uv, 0.0);
        tex_rgb = t.rgb;
        tex_a = t.a;
    } else {
        // Offline procedural fallback matching Roblox's default sun texture (6196665106).
        let r = length(q);
        tex_a = pow(max(1.0 - smoothstep(0.45, 1.0, r), 0.0), 0.95);
    }

    if (tex_a <= 0.0) {
        return c;
    }

    // AdvSunFS / SkyFS: (tex.rgb * color)^2 * exp2(fogOffset.x), then additive
    // blend in Studio's sqrt(clamp(L * 0.25 * exposure, 0, 1)) scene encoding.
    // With Atmosphere (AdvSky), Studio draws the sun quad 3 consecutive times
    // with (ONE, ONE) additive blending; legacy Sky (no Atmosphere) draws 1x.
    let atmos_on = g.atmos.w > 0.5;
    let atmos_atten = select(1.0, exp2(g.atmos_sky.x), atmos_on);
    let draws = select(1.0, 3.0, atmos_on);
    let sun_lin = (tex_rgb * tex_rgb) * g.sun_disc_color.rgb * atmos_atten;
    let k = 0.25 * max(g.params.y, 1e-4);
    let e_sky = sqrt(clamp(max(c, vec3<f32>(0.0)) * k, vec3<f32>(0.0), vec3<f32>(1.0)));
    let e_sun = sqrt(clamp(max(sun_lin, vec3<f32>(0.0)) * k, vec3<f32>(0.0), vec3<f32>(1.0))) * tex_a;
    let e_out = min(e_sky + e_sun * draws, vec3<f32>(1.0));
    return e_out * e_out / k;
}

/// Moon celestial body: tangent-plane billboard at GetMoonDirection with
/// angular diameter Sky.MoonAngularSize, modulated by Sky.MoonTextureId (bound
/// at emissive_tex) or a procedural lunar disc fallback, attenuated by
/// Atmosphere zenith transmittance exp2(fogOffset.x) and additively blended in
/// Studio's sqrt-encoded HDR scene space.
fn add_moon_disc(c: vec3<f32>, dir: vec3<f32>) -> vec3<f32> {
    if (g.moon_disc.w <= 0.0) {
        return c;
    }
    let m = g.moon_disc.xyz;
    let cos_a = dot(dir, m);
    if (cos_a <= 0.0) {
        return c;
    }
    let u_raw = vec3<f32>(0.0, 1.0, 0.0) - m * m.y;
    let moon_up = select(
        normalize(vec3<f32>(0.0, 0.0, 1.0) - m * m.z),
        normalize(u_raw),
        length(u_raw) > 0.001,
    );
    let moon_right = cross(m, moon_up);
    let p = dir / cos_a - m;
    let q = vec2<f32>(dot(p, moon_right), dot(p, moon_up)) / g.moon_disc.w;
    if (abs(q.x) > 1.0 || abs(q.y) > 1.0) {
        return c;
    }

    var tex_rgb = vec3<f32>(1.0);
    var tex_a = 0.0;
    if (g.moon_disc_color.w > 0.5) {
        let uv = vec2<f32>(q.x * 0.5 + 0.5, 0.5 - q.y * 0.5);
        let t = textureSampleLevel(emissive_tex, tex_sampler, uv, 0.0);
        tex_rgb = t.rgb;
        tex_a = t.a;
    } else {
        // Offline procedural fallback matching Roblox's default moon texture.
        let r = length(q);
        let edge = 1.0 - smoothstep(0.76, 0.92, r);
        let halo = 0.14 * pow(max(1.0 - smoothstep(0.72, 1.0, r), 0.0), 1.8);
        let maria = 0.5 + 0.5 * sin(q.x * 5.2 + 0.8) * cos(q.y * 4.7 - 0.5)
            * sin((q.x - q.y) * 3.1 + 1.2);
        tex_rgb = vec3<f32>(0.93, 0.95, 1.0) * (0.84 + 0.16 * maria);
        tex_a = clamp(edge + halo, 0.0, 1.0);
    }

    if (tex_a <= 0.0) {
        return c;
    }

    let atmos_atten = select(1.0, exp2(g.atmos_sky.x), g.atmos.w > 0.5);
    let moon_lin = (tex_rgb * tex_rgb) * g.moon_disc_color.rgb * atmos_atten;
    let k = 0.25 * max(g.params.y, 1e-4);
    let e_sky = sqrt(clamp(max(c, vec3<f32>(0.0)) * k, vec3<f32>(0.0), vec3<f32>(1.0)));
    let e_moon = sqrt(clamp(max(moon_lin, vec3<f32>(0.0)) * k, vec3<f32>(0.0), vec3<f32>(1.0))) * tex_a;
    let e_out = min(e_sky + e_moon, vec3<f32>(1.0));
    return e_out * e_out / k;
}

/// Night starfield (Sky.StarCount in g.sky_rot.x): jittered cube-face grid
/// weighted by exact cube-to-sphere solid angle so density is uniform across
/// the sky, with resolution-independent ~1 px anti-aliased points and natural
/// stellar brightness/color variation, attenuated by horizon haze.
fn night_stars(dir: vec3<f32>, px_ang: f32) -> vec3<f32> {
    if (g.sky_rot.x <= 0.5 || dir.y <= 0.0 || g.fog.w >= 0.999) {
        return vec3<f32>(0.0);
    }
    let a = abs(dir);
    var face = 0.0;
    var uv = vec2<f32>(0.0);
    if (a.x >= a.y && a.x >= a.z) {
        face = select(1.0, 0.0, dir.x >= 0.0);
        uv = dir.zy / a.x;
    } else if (a.y >= a.z) {
        face = select(3.0, 2.0, dir.y >= 0.0);
        uv = dir.xz / a.y;
    } else {
        face = select(5.0, 4.0, dir.z >= 0.0);
        uv = dir.xy / a.z;
    }
    let grid_n = 48.0;
    let cell = floor((uv * 0.5 + vec2<f32>(0.5)) * grid_n);
    let cell_uv = ((cell + vec2<f32>(0.5)) / grid_n) * 2.0 - vec2<f32>(1.0);
    // Exact solid angle of this cube-face cell: (2 / N)^2 * (1 + u^2 + v^2)^(-3/2).
    let cell_sr = (4.0 / (grid_n * grid_n)) * pow(1.0 + dot(cell_uv, cell_uv), -1.5);
    let seed = vec3<f32>(cell, face * 19.37 + 1.0);
    let prob = clamp(g.sky_rot.x * cell_sr * (1.0 / 12.5663706), 0.0, 0.95);
    if (hash3(seed) >= prob) {
        return vec3<f32>(0.0);
    }
    let jitter = vec2<f32>(
        hash3(seed + vec3<f32>(11.7, 3.1, 5.9)),
        hash3(seed + vec3<f32>(2.3, 17.3, 9.7)),
    ) * 0.70 + vec2<f32>(0.15);
    let star_uv = ((cell + jitter) / grid_n) * 2.0 - vec2<f32>(1.0);
    var star_raw: vec3<f32>;
    if (face < 0.5) {
        star_raw = vec3<f32>(1.0, star_uv.y, star_uv.x);
    } else if (face < 1.5) {
        star_raw = vec3<f32>(-1.0, star_uv.y, star_uv.x);
    } else if (face < 2.5) {
        star_raw = vec3<f32>(star_uv.x, 1.0, star_uv.y);
    } else if (face < 3.5) {
        star_raw = vec3<f32>(star_uv.x, -1.0, star_uv.y);
    } else if (face < 4.5) {
        star_raw = vec3<f32>(star_uv.x, star_uv.y, 1.0);
    } else {
        star_raw = vec3<f32>(star_uv.x, star_uv.y, -1.0);
    }
    let star_dir = normalize(star_raw);
    let dist_px = length(dir - star_dir) / max(px_ang, 1e-5);
    let falloff = clamp(1.0 - dist_px / 1.05, 0.0, 1.0);
    let shape = pow(falloff, 1.6);
    if (shape <= 0.0) {
        return vec3<f32>(0.0);
    }
    let h_mag = hash3(seed + vec3<f32>(7.31, 1.7, 3.9));
    let mag = 0.015 + 0.175 * pow(h_mag, 3.4);
    let h_col = hash3(seed + vec3<f32>(23.1, 13.7, 7.1));
    var tint = vec3<f32>(1.0, 0.99, 0.97);
    if (h_col < 0.30) {
        tint = vec3<f32>(1.0, 0.78, 0.62);
    } else if (h_col > 0.65) {
        tint = vec3<f32>(0.68, 0.82, 1.0);
    }
    let horizon = smoothstep(0.0, 0.06, dir.y);
    // AdvStarsFS attenuates stars by zenith transmittance exp2(fogOffset.x).
    let star_atmos = select(1.0, exp2(g.atmos_sky.x), g.atmos.w > 0.5);
    return tint * (mag * shape * horizon * (1.0 - g.fog.w) * star_atmos);
}

@fragment
fn fs_sky(in: SkyOut) -> @location(0) vec4<f32> {
    // inv_view_proj is camera-relative, so the far point is the direction
    // (subtracting a far-out cam_pos here made the sky wobble as it moved).
    let far = g.inv_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let dir = normalize(far.xyz / far.w);
    let px_ang = max(length(dpdx(dir)), length(dpdy(dir)));
    var c = sky_color_lod_k(dir, 0.0, sky_level(dir));
    if (under_water()) {
        let uw = fog_rgb();
//#if PIXEL_PROBE
        pixel_probe_push(in.pos, 5.0, 128u, 1.0, uw, 0.0, dir, 0.0, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0), uw);
//#endif
        return vec4<f32>(scene_enc(uw), 1.0);
    }
    c += night_stars(dir, px_ang);
    c = add_sun_disc(c, dir);
    c = add_moon_disc(c, dir);
//#if PIXEL_PROBE
    pixel_probe_push(in.pos, 5.0, 0u, 1.0, c, 0.0, dir, 0.0, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), 0.0, vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0), c);
//#endif
    return vec4<f32>(scene_enc(c), 1.0);
}

// ---------------------------------------------------------------- parts

struct PartIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) r0: vec4<f32>,   // right axis, pos.x
    @location(3) r1: vec4<f32>,   // up axis, pos.y
    @location(4) r2: vec4<f32>,   // back axis, pos.z
    @location(5) size: vec4<f32>, // size, w depth bias
    @location(6) color: vec4<f32>,
    @location(7) extra: vec4<f32>, // x material (1 neon, 2 smooth, 3 glass, 4 metal), y placeholder, z Reflectance, w texture mode
    @location(8) uv: vec2<f32>,
    @location(12) projection: vec4<f32>,
    @location(9) uvt: vec4<f32>,   // uv scale (xy) and offset (zw)
    @location(10) emissive: vec4<f32>, // SurfaceAppearance EmissiveTint^2 x EmissiveStrength
    @location(11) vcol: vec4<f32>,     // per-vertex colour (sRGB; a 0 = the part's Color): a 1 union child colours, a in [-2, -1] mesh vertex colours (alpha -a - 1)
    @location(13) tint: vec4<f32>,     // SurfaceAppearance.Color (sRGB, 0..1), w 1 = drawn with a SurfaceAppearance
};

// Pack three 0..1 channels into an exact 24-bit unsigned integer stored as f32.
// Every integer in 0..=16,777,215 (2^24 - 1) is exact in IEEE-754 binary32,
// avoiding Qualcomm Adreno 6xx's 16-bit truncation of `flat uvec4` varyings in
// OpenGL ES 3.0 / WebGL2 as well as `bitcast<f32>` NaN hazards.
fn pack3u8_f(v: vec3<f32>) -> f32 {
    let c = vec3<u32>(clamp(v, vec3<f32>(0.0), vec3<f32>(1.0)) * 255.0 + 0.5);
    return f32((c.x & 255u) | ((c.y & 255u) << 8u) | ((c.z & 255u) << 16u));
}

fn unpack3u8_f(p: f32) -> vec3<f32> {
    let u = u32(round(p));
    return vec3<f32>(
        f32(u & 255u),
        f32((u >> 8u) & 255u),
        f32((u >> 16u) & 255u),
    ) * (1.0 / 255.0);
}

// Packed into 8 vec4<f32> inter-stage locations (0..7) with zero integer
// varyings so WebGL2 contexts with strict MAX_VARYING_VECTORS = 8 (Firefox/
// LibreWolf RFP) link cleanly, and part color/alpha plus emissive_albedo are
// passed as plain floats rather than 24-bit bit-packed `flat` varyings (which
// Qualcomm Adreno 6xx GLES drivers can truncate to 16 bits, zeroing blue).
struct PartOut {
    // (invariant: the depth prepass computes the same position from vs_part
    // in another pipeline)
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) p0: vec4<f32>, // xyz = world, w = uv.x
    @location(1) p1: vec4<f32>, // xyz = normal, w = uv.y
    @location(2) p2: vec4<f32>, // xyz = local + half, w = vcol_a
    @location(3) p3: vec4<f32>, // xyz = objn, w = vcol_r
    @location(4) p4: vec4<f32>, // xy = vcol_gb (or oblique face_studs when oblique!=0), zw = mscale.zw
    @location(5) p5: vec4<f32>, // xyz = linear part color, w = part alpha (plain floats, never bit-packed)
    @location(6) @interpolate(flat) f0: vec4<f32>, // x = emissive_albedo, y = tint(24b), z = flags(7b)|refl(7b) <= 16383, w = code(13b)|decal_clamp(1b) <= 32767
    @location(7) @interpolate(flat) f1: vec4<f32>, // x = packed(19b)|em_exp(5b), y = size.y, z = mscale.x, w = em_rgb(24b)
};

struct PartData {
    rel: vec3<f32>,
    world: vec3<f32>,
    normal: vec3<f32>,
    color: vec4<f32>,
    extra: vec4<f32>,
    corner: vec3<f32>,
    uv: vec2<f32>,
    emissive: vec3<f32>,
    emissive_albedo: f32,
    size_y: f32,
    objn: vec3<f32>,
    mscale: vec4<f32>,
    oblique: u32,
    oblique_uv: vec2<f32>,
    decal_clamp: bool,
    vtint: vec4<f32>,
    tint: vec4<f32>,
};

fn unpack_part(in: PartOut) -> PartData {
    var d: PartData;
    d.rel = in.p0.xyz;
    d.world = in.p0.xyz + g.cam_pos.xyz;
    d.normal = in.p1.xyz;
    d.uv = vec2<f32>(in.p0.w, in.p1.w);
    d.corner = in.p2.xyz;
    d.objn = in.p3.xyz;
    d.color = in.p5;
    let f0z = u32(round(in.f0.z));
    let f0w = u32(round(in.f0.w));
    let f1x = u32(round(in.f1.x));
    let refl = f32(f0z & 127u) * (1.0 / 127.0);
    let flags = f0z >> 7u;
    let mode = flags & 0xFu;
    let has_vtint = (flags >> 4u) & 1u;
    let tint_on = (flags >> 5u) & 1u;
    d.oblique = (flags >> 6u) & 1u;
    let vcol_rgb = vec3<f32>(in.p3.w, in.p4.x, in.p4.y);
    d.vtint = select(vec4<f32>(1.0), vec4<f32>(vcol_rgb, in.p2.w), has_vtint != 0u);
    d.tint = vec4<f32>(unpack3u8_f(in.f0.y), f32(tint_on));
    let code = f0w & 0x1FFFu;
    d.oblique_uv = in.p4.xy;
    d.decal_clamp = ((f0w >> 14u) & 1u) != 0u;
    let packed = f1x & 0x7FFFFu;
    d.extra = vec4<f32>(f32(code), f32(packed), refl, f32(mode));
    d.emissive_albedo = in.f0.x;
    let em_exp = f32((f1x >> 19u) & 31u) - 15.0;
    d.emissive = unpack3u8_f(in.f1.w) * exp2(em_exp);
    d.size_y = in.f1.y;
    d.mscale = vec4<f32>(in.f1.z, in.f1.z, in.p4.zw);
    return d;
}

@group(0) @binding(7) var studs_tex: texture_2d<f32>;
@group(0) @binding(8) var studs_sampler: sampler;
@group(0) @binding(22) var low_material_sampler: sampler;
// Material texture packs (matpack.rs), one layer per pack: colour + height,
// and normal X/Y + roughness + metalness.
@group(0) @binding(9) var mat_albedo: texture_2d_array<f32>;
@group(0) @binding(10) var mat_surface: texture_2d_array<f32>;
@group(0) @binding(19) var mat_emission: texture_2d_array<f32>;
// Studio's PartMaterialConsts per material layer (render.rs MaterialArrays,
// mech.rs PART_MATERIAL_FULL_*): five rows per layer; see render.rs.
// Then the 32² detiling noise and packed 128² Wang indices.
//#if FULL_MAT_PARAMS
const MAT_PARAM_LAYERS: u32 = 256u;
@group(0) @binding(18) var<uniform> mat_params: array<vec4<f32>, 2560>;
//#else
const MAT_PARAM_LAYERS: u32 = 128u;
@group(0) @binding(18) var<uniform> mat_params: array<vec4<f32>, 896>;
//#endif

/// The detiling noise at `uv`, bilinear and wrapping like Studio's sampler.
fn detile_noise(uv: vec2<f32>) -> f32 {
    let p = uv * 32.0 - vec2<f32>(0.5);
    let f = fract(p);
    let i = vec2<i32>(floor(p));
    var v: array<f32, 4>;
    for (var k = 0; k < 4; k++) {
        let c = (i + vec2<i32>(k & 1, k >> 1)) & vec2<i32>(31);
        let n = u32(c.y * 32 + c.x);
        v[k] = mat_params[5u * MAT_PARAM_LAYERS + n / 4u][n % 4u];
    }
    return mix(mix(v[0], v[1], f.x), mix(v[2], v[3], f.x), f.y);
}

// Point/wrap Wang index, DDS channels L and A exposed as RG by Studio.
fn wang_uv(uv: vec2<f32>) -> vec2<f32> {
    let tile = uv * WANG_CELLS;
    let cell = vec2<i32>(floor(tile)) & vec2<i32>(127);
//#if FULL_MAT_PARAMS
    let n = u32(cell.y * 128 + cell.x);
    let packed = u32(mat_params[5u * MAT_PARAM_LAYERS + 256u + n / 16u][(n / 4u) % 4u]);
    let index = (packed >> ((n % 4u) * 4u)) & 15u;
//#else
    let h = u32(cell.x) * 374761393u + u32(cell.y) * 668265263u;
    let index = ((h ^ (h >> 13u)) * 1274126177u) & 15u;
//#endif
    return (vec2<f32>(f32(index & 3u), f32(index >> 2u)) + fract(tile)) / WANG_CELLS;
}

/// A normal map texel (Roblox maps: X right, Y up the image) as (x, y, z).
fn mat_normal(t: vec4<f32>) -> vec3<f32> {
    let xy = t.rg * 2.0 - vec2<f32>(1.0);
    return vec3<f32>(xy, sqrt(clamp(1.0 - dot(xy, xy), 0.0, 1.0)));
}

@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var tex_sampler: sampler;
@group(1) @binding(2) var emissive_tex: texture_2d<f32>;
@group(1) @binding(3) var surface_tex: texture_2d<f32>;

fn part_world(v: PartIn) -> vec3<f32> {
    let l = v.pos * v.size.xyz;
    let origin = vec3<f32>(v.r0.w, v.r1.w, v.r2.w);
    return v.r0.xyz * l.x + v.r1.xyz * l.y + v.r2.xyz * l.z + origin;
}

/// Vertex offset relative to `ref_pos`, subtracting instance origin before
/// adding local scaled coordinates to prevent `f32` cancellation far from origin.
fn part_rel(v: PartIn, ref_pos: vec3<f32>) -> vec3<f32> {
    let l = v.pos * v.size.xyz;
    let origin = vec3<f32>(v.r0.w, v.r1.w, v.r2.w);
    return (origin - ref_pos) + (v.r0.xyz * l.x + v.r1.xyz * l.y + v.r2.xyz * l.z);
}

fn part_out(v: PartIn) -> PartOut {
    let rel = part_rel(v, g.cam_pos.xyz);
    let s = max(v.size.xyz, vec3<f32>(1e-4));
    let n = v.r0.xyz * (v.normal.x / s.x) + v.r1.xyz * (v.normal.y / s.y) + v.r2.xyz * (v.normal.z / s.z);
    var o: PartOut;
    o.clip = g.view_proj * vec4<f32>(rel, 1.0);
    // Reverse-Z: a tiny stable nudge per part (size.w) so coplanar faces of
    // two parts don't flicker.
    o.clip.z = o.clip.z * (1.0 + v.size.w);
    var part_color = v.color;
    var has_vtint = 0u;
    var vcol_rgb = vec3<f32>(1.0);
    var vcol_a = 1.0;
    if (v.vcol.a > 0.5) {
        part_color = vec4<f32>(sq(v.vcol.rgb), v.color.a);
    } else if (v.vcol.a < -0.5) {
        // Mesh vertex colours (mesh.rs gpu_colors): Studio's part VS takes
        // VARYING2 = COLOR0 × the instance colour, alpha included; fs_part
        // multiplies it into Color or the texture (texture × VARYING2)².
        // Squared in fs_part, after interpolation, as Studio's FS does: a
        // 0.2 → 0.8 gradient is 0.5² at its midpoint (DefaultUnified*FS).
        has_vtint = 1u;
        vcol_rgb = v.vcol.rgb;
        vcol_a = -v.vcol.a - 1.0;
    }
    let local = v.pos * v.size.xyz;
    var uv_out = v.uv * v.uvt.xy + select(v.uvt.zw, vec2<f32>(0.0), v.uvt.w < 0.0);
    if (v.uvt.w < 0.0 && v.uvt.w > -2.5) {
        // CSGMDL plane IDs: Studio. Tag zero preserves UVs.
        // MeshParts without TextureID share the normal-selected stud projection below.
        // Loaded positions are centered and divided by decoded extent.
        // local restores studs (normalized position * current Size).
        // This branch is for resized unions and MeshParts. Unchanged
        // unions use the -3 sentinel above to preserve authored UVs.
        let p = local;
        let modern = v.projection.w >= 9.0;
        let tag = u32(v.projection.w) - select(0u, 8u, modern);
        var uv = v.uv;
        if (tag == 1u) { uv = vec2<f32>(-p.z, -p.y); }
        else if (tag == 2u) { uv = vec2<f32>(-p.x, -p.z); }
        else if (tag == 3u) { uv = vec2<f32>(p.x, -p.y); }
        else if (tag == 4u) { uv = vec2<f32>(p.z, -p.y); }
        else if (tag == 5u) { uv = vec2<f32>(p.x, -p.z); }
        else if (tag == 6u) { uv = vec2<f32>(-p.x, -p.y); }
        if (v.uvt.w < -1.5 || all(v.projection.xyz == vec3<f32>(0.0))) {
            // Uploaded mesh normals include the normalization extent.
            let source_normal = select(v.normal, v.normal / max(v.projection.xyz, vec3<f32>(1e-4)), v.uvt.w < -1.5);
            let a = abs(source_normal);
            uv = vec2<f32>(p.x, -p.y);
            if (a.x >= a.y && a.x >= a.z) {
                uv = vec2<f32>(select(p.z, -p.z, v.normal.x > 0.0), -p.y);
            } else if (a.y >= a.z) {
                uv = vec2<f32>(select(p.x, -p.x, v.normal.y > 0.0), -p.z);
            } else if (v.normal.z < 0.0) { uv = vec2<f32>(-p.x, -p.y); }
        }
        uv_out = uv * v.uvt.xy;
    }

    let half = v.size.xyz * 0.5;
    let corner = local + half;
    let code = u32(v.extra.x + 0.5) & 0x1FFFu;
    let packed = u32(v.extra.y + 0.5) & 0x7FFFFu;
    let refl = clamp(v.extra.z, 0.0, 1.0);
    let refl_u7 = u32(refl * 127.0 + 0.5) & 127u;
    let mode = u32(v.extra.w + 0.5) & 0xFu;
    let oblique = select(0u, 1u, v.projection.x == -99.0);
    let tint_on = select(0u, 1u, v.tint.w > 0.5);
    let decal_clamp = select(0u, 1u, mode == 2u && all(abs(v.uvt - vec4<f32>(1.0, 1.0, 0.0, 0.0)) < vec4<f32>(1e-4)));
    let flags_u7 = mode | (has_vtint << 4u) | (tint_on << 5u) | (oblique << 6u);
    let em = max(v.emissive.xyz, vec3<f32>(0.0));
    let em_max = max(em.x, max(em.y, em.z));
    let em_exp_i = select(-15, clamp(i32(ceil(log2(max(em_max, 1e-10)))), -15, 16), em_max > 0.0);
    let em_exp_u = u32(em_exp_i + 15) & 31u;
    let em_inv_scale = exp2(-f32(em_exp_i));
    var p4_xy = vec2<f32>(vcol_rgb.g, vcol_rgb.b);
    if (oblique != 0u) {
        let n_ob = normalize(v.normal / max(half, vec3<f32>(0.0001)));
        let u_ob = normalize(cross(n_ob, vec3<f32>(0.0, 1.0, 0.0)));
        let v_ob = cross(u_ob, n_ob);
        p4_xy = vec2<f32>(dot(corner, u_ob), dot(corner, v_ob));
    }
    o.p0 = vec4<f32>(rel, uv_out.x);
    o.p1 = vec4<f32>(normalize(n), uv_out.y);
    o.p2 = vec4<f32>(corner, vcol_a);
    o.p3 = vec4<f32>(v.normal, vcol_rgb.r);
    o.p4 = vec4<f32>(p4_xy, v.uvt.z, v.uvt.w);
    o.p5 = part_color;
    o.f0 = vec4<f32>(
        v.emissive.w,
        pack3u8_f(v.tint.rgb),
        f32(refl_u7 | (flags_u7 << 7u)),
        f32(code | (decal_clamp << 14u)),
    );
    o.f1 = vec4<f32>(
        f32(packed | (em_exp_u << 19u)),
        v.size.y,
        v.uvt.x,
        pack3u8_f(em * em_inv_scale),
    );
    return o;
}

@vertex
fn vs_part(v: PartIn) -> PartOut {
    return part_out(v);
}

/// Sun shadow: 1 lit, 0 shadowed. As Studio's part FS
/// (DefaultUnifiedFlatOpaqueFS 8): the cascades' visibility, handed to the voxel sun over
/// SUN_DIST .. SUN_DIST + 1 / HYBRID_LERP_SLOPE studs from the camera.
fn sun_shadow(world: vec3<f32>, n: vec3<f32>) -> f32 {
    return sun_visibility(world, n) * sun_cover();
}

/// Terrain.Clouds' sun cover (clouds.rs; 1 = clear), Studio's SkyAmbient.w:
/// its surface shaders scale direct sunlight by cover and SkyAmbientNoIBL
/// by skylight × (2 − cover). `sun_shadow` carries this first cover factor.
/// The Realistic part and terrain highlights apply two more factors.
fn sun_cover() -> f32 {
    return g.outdoor.w;
}

/// The outdoor ambient's gain under the clouds (2 − cover).
fn sky_gain() -> f32 {
    return 2.0 - g.outdoor.w;
}

fn sun_visibility(world: vec3<f32>, n: vec3<f32>) -> f32 {
    return sun_visibility_at(world, n, world);
}

fn sun_visibility_with_voxel(world: vec3<f32>, receiver: vec3<f32>, voxel: f32) -> f32 {
    if (g.bloom.z < 0.5) { return 1.0; }
    if (g.sun_color.w > 0.5 && g.env_spec.z <= 0.5) { return voxel; }
    let mapped = sun_shadow_map(receiver);
    if (mapped < 0.0) { return voxel; }
    // Captured Soft/ShadowMap grass FS4438 _645..740 uses the same
    // distance hand-off when the map gate is enabled (cb0[53].x > 0).
    return mix(mapped, voxel, clamp((length(world - g.cam_pos.xyz) - SUN_DIST) * HYBRID_LERP_SLOPE, 0.0, 1.0));
}

fn sun_visibility_at(world: vec3<f32>, n: vec3<f32>, receiver: vec3<f32>) -> f32 {
    if (g.bloom.z < 0.5) { return 1.0; }
    let voxel = light_grid_sun(world, n);
    return sun_visibility_with_voxel(world, receiver, voxel);
}

/// The cascades alone (sun_shadow.rs): the first whose sphere holds the
/// point, else the last; its EVSM moments at the point. −1 outside its tile.
fn sun_shadow_map(world: vec3<f32>) -> f32 {
    let d0 = world - g.sun_sphere[0].xyz;
    let d1 = world - g.sun_sphere[1].xyz;
    let d2 = world - g.sun_sphere[2].xyz;
    var i = 3;
    if (dot(d0, d0) < g.sun_sphere[0].w) {
        i = 0;
    } else if (dot(d1, d1) < g.sun_sphere[1].w) {
        i = 1;
    } else if (dot(d2, d2) < g.sun_sphere[2].w) {
        i = 2;
    }
    let p = g.sun_casc[i] * vec4<f32>(world - g.sun_sphere[i].xyz, 1.0);
    if (any(p.xy <= vec2<f32>(0.0)) || any(p.xy >= vec2<f32>(1.0))) {
        return -1.0;
    }
    let r = g.sun_rect[i];
    let m = textureSampleLevel(sun_evsm_tex, lshadow_sampler, r.xy + p.xy * r.zw, 0.0);
    return evsm_visibility(m, 2.0 * p.z - 1.0);
}

/// Studio's EVSM test (the sun's cascades and the local lights' cube faces
/// alike): Chebyshev on the positive and the negative warp of depth `z`
/// (−1..1) with the bias as minimum variance, light-bleed cut
/// (p − 0.2) × 1.25, the lesser of the two.
fn evsm_visibility(m: vec4<f32>, z: f32) -> f32 {
    let ep = exp(EVSM_POS_EXP * z);
    let en = -exp(-EVSM_NEG_EXP * z);
    let mv = vec2<f32>(EVSM_POS_EXP, EVSM_NEG_EXP) * EVSM_SHADOW_BIAS * vec2<f32>(ep, en);
    let mv2 = mv * mv;
    let vp = max(m.y - m.x * m.x, mv2.x);
    let dp = ep - m.x;
    let vn = max(m.w - m.z * m.z, mv2.y);
    let dn = en - m.z;
    let pp = select(clamp((vp / (vp + dp * dp) - EVSM_BLEED_CUT) / (1.0 - EVSM_BLEED_CUT), 0.0, 1.0), 1.0, ep <= m.x);
    let pn = select(clamp((vn / (vn + dn * dn) - EVSM_BLEED_CUT) / (1.0 - EVSM_BLEED_CUT), 0.0, 1.0), 1.0, en <= m.z);
    return min(pp, pn);
}

/// Studio's light grid skylight (lightgrid.rs; Studio measurements "Light grid
/// (skylight)"): LightGridSkylight .x, read trilinearly at the point moved
/// LIGHTGRID_NORMAL_OFFSET studs out along `n` (DefaultUnified*VS,
/// SmoothClusterVS: pos + normal × 6). As Studio's FS, open sky (1) beyond
/// LIGHTGRID_BORDER of the grid's size from its centre on any axis (CB0
/// LightConfig2 / 3). Open air inside the grid reads 252 / 255. The texture
/// is (X, Z, Y).
fn light_grid(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if (g.lightgrid.w <= 0.0) {
        return 1.0;
    }
    let p = (world + n * g.lightgrid.w) * 0.25 - g.lightgrid.xyz;
    let t = vec3<f32>(p.x, p.z, p.y) / vec3<f32>(textureDimensions(lightgrid_tex));
    if (any(abs(t - vec3<f32>(0.5)) >= vec3<f32>(LIGHTGRID_BORDER))) {
        return 1.0;
    }
    return textureSampleLevel(lightgrid_tex, sky_sampler, t, 0.0).r;
}

// Automatic's lower shading tiers read sky ambient and coarse sun
// visibility together from the voxel field.
fn light_grid_channels(world: vec3<f32>, n: vec3<f32>) -> vec2<f32> {
    if (g.lightgrid.w <= 0.0) { return vec2<f32>(1.0); }
    let p = (world + n * g.lightgrid.w) * 0.25 - g.lightgrid.xyz;
    let t = p.xzy / vec3<f32>(textureDimensions(lightgrid_tex));
    if (any(abs(t - vec3<f32>(0.5)) >= vec3<f32>(LIGHTGRID_BORDER))) { return vec2<f32>(1.0); }
    return textureSampleLevel(lightgrid_tex, sky_sampler, t, 0.0).rg;
}

/// The light grid's sun channel (.y), read as the skylight; 1 outside it.
fn light_grid_sun(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if (g.lightgrid.w <= 0.0) {
        return 1.0;
    }
    let p = (world + n * g.lightgrid.w) * 0.25 - g.lightgrid.xyz;
    let t = vec3<f32>(p.x, p.z, p.y) / vec3<f32>(textureDimensions(lightgrid_tex));
    if (any(abs(t - vec3<f32>(0.5)) >= vec3<f32>(LIGHTGRID_BORDER))) {
        return 1.0;
    }
    return textureSampleLevel(lightgrid_tex, sky_sampler, t, 0.0).g;
}

/// Environment diffuse light (EnvironmentDiffuseScale): Studio's two ambient
/// cubes, AmbientCube[0..5] (the sky's irradiance x the time-of-day sky
/// level) blended with AmbientCube[6..11] (the indoor environment) by the
/// skylight, each weighted by the normal's positive / negative parts squared
/// (DefaultUnified*FS HQ, Studio measurements "Environment light and AO").
fn env_cube(n: vec3<f32>, sky: f32) -> vec3<f32> {
    let w = n * n;
    let x = select(1, 0, n.x > 0.0);
    let y = select(3, 2, n.y > 0.0);
    let z = select(5, 4, n.z > 0.0);
    let outside = g.env[x].rgb * w.x + g.env[y].rgb * w.y + g.env[z].rgb * w.z;
    let inside = g.env_indoor[x].rgb * w.x + g.env_indoor[y].rgb * w.y + g.env_indoor[z].rgb * w.z;
    return mix(inside, outside, sky);
}

/// Studio's PrecomputedBRDFTexture (brdfLUT.dds) at (roughness, N·V): the
/// split-sum (A, B).
fn brdf_ab(rough: f32, nv: f32) -> vec2<f32> {
//#if FULL_BINDINGS
    return textureSampleLevel(brdf_lut, sky_sampler, vec2<f32>(rough, max(nv, 1e-4)), 0.0).rg;
//#else
    // Reduced bindings: Karis's analytic fit of the same split-sum table.
    let r = rough * vec4<f32>(-1.0, -0.0275, -0.572, 0.022) + vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let a004 = min(r.x * r.x, exp2(-9.28 * max(nv, 1e-4))) * r.x + r.y;
    return vec2<f32>(-1.04, 1.04) * a004 + r.zw;
//#endif
}

/// The prefiltered environment a part reflects along `r` at roughness
/// `rough` (mip roughness x 5 of Studio's cube; rustudio's cubes have more
/// mips, so their top levels are skipped): indoors the indoor cube, outdoors
/// the sky tinted by SkyGradientBottom..Top by the ray's height, blended by
/// the skylight (HQ part FS).
fn env_reflect(r: vec3<f32>, rough: f32, sky: f32, sharp: bool) -> vec3<f32> {
    let m = select(rough * ENV_SPEC_MIP_PER_ROUGHNESS, 0.0, sharp);
    // When Atmosphere is active (`atmos_glare.w > 0.5`), `render.rs` already
    // bakes `sky_grad` (`c0`/`c1`) into the prefiltered Atmosphere cubemap
    // mips, so don't multiply by `tint` a second time.
    let tint = select(
        mix(g.sky_grad[1].rgb, g.sky_grad[0].rgb, clamp(r.y * ENV_REFLECT_UP_GAIN, 0.0, 1.0)),
        vec3<f32>(1.0),
        g.atmos_glare.w > 0.5,
    );
    let outside = env_sky_lod(r, m) * tint;
//#if STANDARD_BINDINGS
    let top_i = f32(textureNumLevels(indoor_tex)) - 1.0;
    let lod_i = min(max(top_i - (ATMOS_ENV_CUBE_LEVELS - 1.0), 0.0) + m, top_i);
    // Captured Future FS (Laser Tag door view, event 562): t14 at the
    // reflection's lod, mixed toward t2 by CB0[32].w when that's non-zero.
    var inside = textureSampleLevel(indoor_tex, sky_sampler, r, lod_i).rgb;
//#else
    let lod_i = 0.0;
    var inside = outside;
//#endif
//#if FULL_BINDINGS
    if (g.env_spec.w != 0.0) {
        inside = mix(inside, textureSampleLevel(indoor_next, sky_sampler, r, lod_i).rgb, g.env_spec.w);
    }
//#endif
    return mix(inside, outside, sky);
}

// Studio's clustered light record (Laser Tag RenderDoc capture, door view,
// Future FS event 562 cb6): position m[0], face axes with half extents
// m[3] / m[4] (zero for point and spot lights). Surfaces are lit from the
// closest point of a SurfaceLight's rectangle, not its centre.
fn light_point(l: Light, world: vec3<f32>) -> vec3<f32> {
    var source = l.pos_range.xyz;
    if (l.color.w > 1.5) {
        let rel = world - source;
        source += l.surface_u.xyz * clamp(dot(rel, l.surface_u.xyz), -l.surface_u.w, l.surface_u.w)
            + l.surface_v.xyz * clamp(dot(rel, l.surface_v.xyz), -l.surface_v.w, l.surface_v.w);
    }
    return source;
}

fn local_light(l: Light, world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let to = light_point(l, world) - world;
    let d = length(to);
    let range = l.pos_range.w;
    if (d >= range || range <= 0.0) {
        return vec3<f32>(0.0);
    }
    let dir = to / max(d, 1e-4);
    var k = light_falloff(d, range);
    let kind = l.color.w;
    var ndl = max(dot(n, dir), 0.0);
    if (kind > 0.5) {
        // Spot / surface: inside the cone (Angle is the full cone), fading
        // as the square of the way from its edge to its axis.
        // A SurfaceLight with Angle == 0 (cos_cut == 1) emits a collimated
        // rectangular beam straight out of its emitting face: points inside
        // the rectangle's forward projection have c == 1 and get full light.
        let c = dot(-dir, l.dir.xyz);
        var cone: f32;
        if (kind > 1.5 && l.dir.w >= 0.9999) {
            cone = smoothstep(0.998, 0.9999, c);
        } else {
            cone = clamp((c - l.dir.w) / max(1.0 - l.dir.w, 1e-3), 0.0, 1.0);
        }
        k *= cone * cone;
        if (kind > 1.5) {
            // Surface lights shine from the whole face: wrapped by its size.
            k *= step(0.0, c);
            ndl = clamp(dot(n, dir) + sqrt(l.extra.x * l.extra.y) / max(d, 1e-3), 0.0, 1.0);
        }
    }
    return l.color.rgb * k * ndl;
}

/// How much of its voxel in the parts' grid (lightocc.rs) is filled; 0
/// outside it. Nearest, not trilinear: a blurred wall would also block the
/// way along it.
fn occ_at(p: vec3<f32>) -> f32 {
//#if STANDARD_BINDINGS
    let v = vec3<i32>(floor(p / g.lightocc.w - g.lightocc.xyz));
    if (any(v < vec3<i32>(0)) || any(v >= vec3<i32>(textureDimensions(lightocc_tex)))) {
        return 0.0;
    }
    return textureLoad(lightocc_tex, v, 0).r;
//#else
    return 0.0;
//#endif
}

/// The share of light let through on the way from a to b: one sample per
/// voxel (at most LIGHTOCC_MAX_STEPS), exp(-density × studs of solid).
fn occ_transmit(a: vec3<f32>, b: vec3<f32>) -> f32 {
    let d = b - a;
    let len = length(d);
    if (len < 1e-3) {
        return 1.0;
    }
    let steps = clamp(ceil(len / g.lightocc.w), 1.0, LIGHTOCC_MAX_STEPS);
    var tau = 0.0;
    for (var i = 0.0; i < steps; i += 1.0) {
        tau += occ_at(a + d * ((i + 0.5) / steps));
    }
    return exp(-tau * (len / steps) * LIGHTOCC_DENSITY);
}

/// A shadowed local light (Shadows on) blocked by the parts between it and
/// a surface (round 26, docs/MECHANICS.md): marched from a voxel out along the
/// normal (past the surface's own part) to half a voxel short of the light.
fn light_occlusion(world: vec3<f32>, n: vec3<f32>, lpos: vec3<f32>) -> f32 {
    let v = g.lightocc.w;
    if (v <= 0.0) {
        return 1.0;
    }
    let start = world + n * (v * LIGHTOCC_START_VOXELS);
    let to = lpos - start;
    let d = length(to);
    let skip = v * LIGHTOCC_LIGHT_SKIP_VOXELS;
    if (d <= skip) {
        return 1.0;
    }
    return occ_transmit(start, lpos - to / d * skip);
}

// Baked local lights reduce both light and shadow evaluation to one grid
// lookup, as in the Studio shader pack's non-HQ variants.
fn local_grid_light(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    if (g.lightgrid.w <= 0.0) { return vec3<f32>(0.0); }
    let p = (world + n * 6.0) * 0.25 - g.lightgrid.xyz;
    let t = p.xzy / vec3<f32>(textureDimensions(localgrid_tex));
    if (any(abs(t - vec3<f32>(0.5)) >= vec3<f32>(LIGHTGRID_BORDER))) { return vec3<f32>(0.0); }
    let v = textureSampleLevel(localgrid_tex, sky_sampler, t, 0.0);
    return v.rgb * (v.a * 120.0);
}

/// Light from the local lights on a surface, the shadowed ones blocked by parts.
fn local_lights(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    if (g.sun_color.w > 0.5) {
        return local_grid_light(world, n);
    }
    var sum = vec3<f32>(0.0);
    let span = light_span(world);
    for (var j = span.start; j < span.end; j++) {
        if (light_culled(span, j, world, n)) {
            continue;
        }
        let i = light_index(span, j);
        let l = lights[i];
        var c = local_light(l, world, n);
        if (!any(c > vec3<f32>(0.0))) {
            continue;
        }
        if (l.extra.w >= 0.0) {
            // Realistic: the light's own cube shadow map.
            c *= light_shadow(i32(l.extra.w), world);
        } else if (l.extra.z > 0.5) {
            c *= light_occlusion(world, n, light_point(l, world));
        }
        sum += c;
    }
    return sum;
}

// DefaultUnifiedTiledFS.8 clustered local-light BRDF: each light has the
// same GGX and Schlick terms as Lamp0, and removes reflected diffuse energy.
struct LocalPbr { diffuse: vec3<f32>, specular: vec3<f32> };
// SPEC_GLOBALS: the frame-wide conditions part_shade branches on, fixed
// per pipeline (render.rs spec_mask): bit 1 perf.x < 0.5 (low tier), 2
// perf.x < 1.5, 4 perf.w > 0.5 (Automatic), 8 lamp1.w > 1.5 (flat), 16
// sun_color.w > 0.5 (voxel sun), 32 env_spec.z > 0.5. A pipeline is only
// used in frames whose globals give the same mask, so each test answers as
// the uniform would.
const SPEC_GLOBALS: bool = false;
const SPEC_MASK: u32 = 0u;
fn spec_pred(bit: u32, dynamic: bool) -> bool {
    return select(dynamic, (SPEC_MASK & bit) != 0u, SPEC_GLOBALS);
}

fn local_pbr(world: vec3<f32>, n: vec3<f32>, v: vec3<f32>, rough: f32,
             f0: vec3<f32>, kd: f32, ss: f32) -> LocalPbr {
    var result: LocalPbr;
    result.diffuse = vec3<f32>(0.0);
    result.specular = vec3<f32>(0.0);
    if (spec_pred(16u, g.sun_color.w > 0.5) || !spec_pred(32u, g.env_spec.z > 0.5)) {
        result.diffuse = local_lights(world, n);
        return result;
    }
    let r2 = rough * rough;
    let a = r2 * r2;
    let a_num = a + a * a;
    let ss_kd = ss * kd;
    let span = light_span(world);
    for (var j = span.start; j < span.end; j++) {
        if (light_culled(span, j, world, n)) { continue; }
        let li = light_index(span, j);
        let light = lights[li];
        let range = light.pos_range.w;
        if (range <= 0.0) { continue; }
        let lp = light_point(light, world);
        let to = lp - world;
        let d2 = dot(to, to);
        if (d2 >= range * range) { continue; }
        let d = sqrt(d2);
        let direction = to / max(d, 1e-4);
        var k = light_falloff(d, range);
        let kind = light.color.w;
        var ndl = max(dot(n, direction), 0.0);
        if (kind > 0.5) {
            let c = dot(-direction, light.dir.xyz);
            var cone: f32;
            if (kind > 1.5 && light.dir.w >= 0.9999) {
                cone = smoothstep(0.998, 0.9999, c);
            } else {
                cone = clamp((c - light.dir.w) / max(1.0 - light.dir.w, 1e-3), 0.0, 1.0);
            }
            k *= cone * cone;
            if (kind > 1.5) {
                k *= step(0.0, c);
                ndl = clamp(dot(n, direction) + sqrt(light.extra.x * light.extra.y) / max(d, 1e-3), 0.0, 1.0);
            }
        }
        var atten = k * ndl;
        if (atten <= 0.0) { continue; }
        if (light.extra.w >= 0.0) { atten *= light_shadow(i32(light.extra.w), world); }
        else if (light.extra.z > 0.5) { atten *= light_occlusion(world, n, lp); }
        if (atten <= 0.0) { continue; }
        let radiance = light.color.rgb * atten;
        let vh = v + direction;
        let h = vh * inverseSqrt(max(dot(vh, vh), 0.0001));
        let nh = max(dot(n, h), 0.001);
        let lh = dot(direction, h);
        let e = 1.0 - lh;
        let e2 = e * e;
        let edge = e2 * e2 * e;
        let fresnel = vec3<f32>(edge) + f0 * (1.0 - edge);
        let denominator = (nh * a - nh) * nh + 1.0;
        let distribution = a_num / (denominator * denominator * (lh * 3.0 + 0.5) * (nh * 0.75 + 0.25));
        result.diffuse += (vec3<f32>(kd) - fresnel * ss_kd) * radiance;
        result.specular += fresnel * distribution * radiance;
    }
    return result;
}

/// Studio samples EVSM moments from the projected SurfaceLight shadow or
/// the cube face along the light-to-point direction's largest axis.
fn light_shadow(slot: i32, world: vec3<f32>) -> f32 {
//#if FULL_BINDINGS
    // (the slot's fields read where used: a copy of its six matrices,
    // indexed by face, spilled out of registers per light per pixel)
    let pos = lshadow_slots[slot].pos;
    let v = world - pos.xyz;
    let a = abs(v);
    var f = 0u;
    // A negative inverse far distance selects the single projected face.
    if (pos.w > 0.0) {
        if (a.x >= a.y && a.x >= a.z) {
            f = select(1u, 0u, v.x > 0.0);
        } else if (a.y >= a.z) {
            f = select(3u, 2u, v.y > 0.0);
        } else {
            f = select(5u, 4u, v.z > 0.0);
        }
    }
    let clip = lshadow_slots[slot].vp[f] * vec4<f32>(world, 1.0);
    let w = max(clip.w, 1e-4);
    let ndc = clamp(clip.xy / w, vec2<f32>(-1.0), vec2<f32>(1.0));
    // (tile: x the shadow's fade-in, 0 while nothing of this light is drawn;
    // yz its block of 3 × 2 faces in the atlas, w a face's side: lshadow.rs)
    let t = lshadow_slots[slot].tile;
    let cell = vec2<f32>(f32(f % 3u), f32(f / 3u));
    let uv = t.yz + (cell + ndc * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5)) * t.w;
    let m = textureSampleLevel(lshadow_tex, lshadow_sampler, uv, 0.0);
    return mix(1.0, evsm_visibility(m, 2.0 * (w * abs(pos.w)) - 1.0), t.x);
//#else
    // Reduced bindings: no light shadow atlas (render.rs skips its pass).
    return 1.0;
//#endif
}

// The light shadow pass: one cube face at a time (render.rs), writing EVSM
// moments of the depth along the face axis ÷ Range, warped to [−1, 1].
struct LFace {
    vp: mat4x4<f32>,
    pos: vec4<f32>,  // light position, w 1 / Range
    axis: vec4<f32>, // the face's direction
};
@group(1) @binding(0) var<uniform> lface: LFace;
struct LShadowOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) lin: f32,
};

@group(2) @binding(0) var shadow_tex: texture_2d<f32>;
@group(2) @binding(1) var shadow_tex_sampler: sampler;

struct LShadowCutoutOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) lin: f32,
    @location(1) uv: vec2<f32>,
    @location(2) alpha: f32,
};

@vertex
fn vs_light_shadow(v: PartIn) -> LShadowOut {
    var o: LShadowOut;
    let world = part_world(v);
    o.clip = lface.vp * vec4<f32>(world, 1.0);
    o.lin = dot(part_rel(v, lface.pos.xyz), lface.axis.xyz) * lface.pos.w;
    if (((u32(v.extra.y + 0.5) >> 19u) & 1u) == 1u) {
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

@vertex
fn vs_light_shadow_cutout(v: PartIn) -> LShadowCutoutOut {
    var o: LShadowCutoutOut;
    let world = part_world(v);
    o.clip = lface.vp * vec4<f32>(world, 1.0);
    o.lin = dot(part_rel(v, lface.pos.xyz), lface.axis.xyz) * lface.pos.w;
    o.uv = v.uv * v.uvt.xy + select(v.uvt.zw, vec2<f32>(0.0), v.uvt.w < 0.0);
    o.alpha = select(1.0, -v.vcol.a - 1.0, v.vcol.a < -0.5);
    if (((u32(v.extra.y + 0.5) >> 19u) & 1u) == 1u) {
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

@fragment
fn fs_light_shadow(i: LShadowOut) -> @location(0) vec4<f32> {
    let z = 2.0 * clamp(i.lin, 0.0, 1.0) - 1.0;
    let ep = exp(EVSM_POS_EXP * z);
    let en = -exp(-EVSM_NEG_EXP * z);
    return vec4<f32>(ep, ep * ep, en, en * en);
}

@fragment
fn fs_light_shadow_cutout(i: LShadowCutoutOut) -> @location(0) vec4<f32> {
    if (textureSample(shadow_tex, shadow_tex_sampler, i.uv).a * i.alpha < 0.5) {
        discard;
    }
    let z = 2.0 * clamp(i.lin, 0.0, 1.0) - 1.0;
    let ep = exp(EVSM_POS_EXP * z);
    let en = -exp(-EVSM_NEG_EXP * z);
    return vec4<f32>(ep, ep * ep, en, en * en);
}

struct SurfaceSample {
    albedo: vec3<f32>,
    legacy_albedo: vec3<f32>,
    normal_xy: vec2<f32>,
    gx: vec2<f32>,
    gy: vec2<f32>,
    has_surface: bool,
};

/// Legacy surfaces (Studs, Weld / Glue, Inlet, Universal) from the packed
/// surface atlas (four 512 px bands in a 128 px wide atlas, 2 × 8 studs each):
/// R = subtle plastic diffuse AO, G/B = bevel normal xy, A = legacy baked
/// diffuse for low-detail paths without normal mapping. Neutral grey 0.5 leaves
/// colour and normal unchanged. `packed`: 3 bits per face, Enum.NormalId order.
fn surface_sample(packed: u32, objn: vec3<f32>, c: vec3<f32>, ddx: vec3<f32>, ddy: vec3<f32>) -> SurfaceSample {
    let a = abs(objn);
    var face = 0u;
    var uv = vec2<f32>(0.0);
    var gx = vec2<f32>(0.0);
    var gy = vec2<f32>(0.0);
    if (a.x >= a.y && a.x >= a.z) {
        face = select(3u, 0u, objn.x > 0.0);
        uv = c.zy;
        gx = ddx.zy;
        gy = ddy.zy;
    } else if (a.y >= a.z) {
        face = select(4u, 1u, objn.y > 0.0);
        uv = c.xz;
        gx = ddx.xz;
        gy = ddy.xz;
    } else {
        face = select(5u, 2u, objn.z > 0.0);
        uv = c.xy;
        gx = ddx.xy;
        gy = ddy.xy;
    }
    let band = (packed >> (3u * face)) & 7u;
    if (band == 0u) {
        return SurfaceSample(
            vec3<f32>(1.0),
            vec3<f32>(1.0),
            vec2<f32>(0.0),
            vec2<f32>(0.0),
            vec2<f32>(0.0),
            false,
        );
    }
    // Continuous coordinates for the gradients, the band picked by fract.
    let k = vec2<f32>(0.5, 1.0 / 32.0);
    let at = vec2<f32>(uv.x * 0.5, (f32(band - 1u) + fract(uv.y / 8.0)) * 0.25);
    let t = textureSampleGrad(studs_tex, studs_sampler, at, gx * k, gy * k);
    let nxy = t.gb * 2.0 - vec2<f32>(1.0);
    return SurfaceSample(sq(vec3<f32>(t.r * 2.0)), sq(vec3<f32>(t.a * 2.0)), nxy, gx, gy, true);
}

fn surface_shade(packed: u32, objn: vec3<f32>, c: vec3<f32>, ddx: vec3<f32>, ddy: vec3<f32>) -> vec3<f32> {
    return surface_sample(packed, objn, c, ddx, ddy).legacy_albedo;
}

/// A box face's material coordinate in studs from the face's corner
/// (Studio's TEXCOORD0 × 8; v runs down the side faces so maps stand
/// upright), the same faces as `surface_shade`.
fn face_studs(objn: vec3<f32>, c: vec3<f32>, size_y: f32, oblique: u32, oblique_uv: vec2<f32>) -> vec2<f32> {
    // Oblique primitive faces carry their pre-projected stud coordinates in oblique_uv.
    if (oblique != 0u) {
        return oblique_uv;
    }
    let a = abs(objn);
    if (a.x >= a.y && a.x >= a.z) {
        return vec2<f32>(c.z, size_y - c.y);
    } else if (a.y >= a.z) {
        return c.xz;
    }
    return vec2<f32>(c.x, size_y - c.y);
}

// The opaque depth prepass (render.rs): depth only, no colour written.
@fragment
fn fs_depth_prepass() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}

// Scene depth coverage for decals on any host (opaque texels), and for
// opaque parts with SurfaceAppearance AlphaMode=Transparency (Studio's
// DefaultSurfaceAppearanceDitheredDepthFS: writes depth for covered texels
// so coplanar cutout layers and overlapping foliage depth-sort properly while
// fractional edges blend in Studio's encoded see-through pass).
@fragment
fn fs_decal_depth(in: PartOut) -> @location(0) vec4<f32> {
    let pd = unpack_part(in);
    let in_uv = pd.uv;
    let mode = u32(pd.extra.w + 0.5);
    let decal_clamp = pd.decal_clamp;
    let edge_px = 0.5 / vec2<f32>(textureDimensions(tex));
    let suv = select(in_uv, clamp(in_uv, edge_px, vec2<f32>(1.0) - edge_px), decal_clamp);
    let ta = textureSample(tex, tex_sampler, suv).a;
    if (mode == 2u) {
        if (ta * pd.color.a < 1.0) { discard; }
    } else if (mode == 4u && pd.color.a >= 0.999) {
        if (ta * pd.vtint.a < 0.5) { discard; }
    } else {
        discard;
    }
    return vec4<f32>(0.0);
}

// Studio's scene buffer holds e = sqrt(clamp(L x 0.25 x exposure)) in
// R10G10B10A2_UNORM (the composite decodes 4 e^2), so opaque draws, decals,
// and see-through parts render directly into one MSAA scene target and blend
// in Studio's square-root encoding without separate encode/decode passes.
// Linear callers (env probes, ViewportFrames) use fs_part with ENC_OUT = false.
var<private> ENC_OUT: bool = false;
// 0 = ordinary premultiplied/encoded output, 1 = alpha-to-coverage opaque cutout
// (MSAA: un-premultiplied RGB + raw alpha), 2 = hard alpha-test (1x MSAA / probe).
var<private> CUTOUT_OUT: u32 = 0u;

fn see_k() -> f32 {
    return 0.25 * max(g.params.y, 1e-4);
}

/// Linear light -> Studio's R10G10B10A2 sqrt scene encoding.
fn scene_enc(c: vec3<f32>) -> vec3<f32> {
    return sqrt(clamp(max(c, vec3<f32>(0.0)) * see_k(), vec3<f32>(0.0), vec3<f32>(1.0)));
}

/// Studio's R10G10B10A2 sqrt scene encoding -> linear light.
fn scene_dec(e: vec3<f32>) -> vec3<f32> {
    return (e * e) / see_k();
}

/// A part fragment: colour c (linear, not premultiplied) weighted by w,
/// alpha a; premultiplied, linear or (fs_part_enc) sqrt-encoded.
fn see_out(c: vec3<f32>, w: f32, a: f32) -> vec4<f32> {
    if (CUTOUT_OUT == 1u) {
        if (a <= 0.004) {
            discard;
        }
        return vec4<f32>(c, a);
    }
    if (CUTOUT_OUT == 2u) {
        if (a < 0.5) {
            discard;
        }
        return vec4<f32>(c, 1.0);
    }
    if (ENC_OUT) {
        return vec4<f32>(scene_enc(c) * w, a);
    }
    return vec4<f32>(c * w, a);
}

@fragment
fn fs_part(in: PartOut) -> @location(0) vec4<f32> {
    return part_shade(in);
}

@fragment
fn fs_part_enc(in: PartOut) -> @location(0) vec4<f32> {
    ENC_OUT = true;
    return part_shade(in);
}

@fragment
fn fs_part_cutout(in: PartOut) -> @location(0) vec4<f32> {
    CUTOUT_OUT = 1u;
    return part_shade(in);
}

@fragment
fn fs_part_cutout_test(in: PartOut) -> @location(0) vec4<f32> {
    CUTOUT_OUT = 2u;
    return part_shade(in);
}

/// Studio's 4×4-stud checkerboard placeholder for empty/unloaded MeshParts.
fn placeholder_checker(base: vec3<f32>, objn: vec3<f32>, c: vec3<f32>, size_y: f32, oblique: u32, oblique_uv: vec2<f32>) -> vec3<f32> {
    let cell = floor(face_studs(objn, c, size_y, oblique, oblique_uv) * 0.25);
    let odd = abs(fract(cell.x * 0.5) - fract(cell.y * 0.5)) > 0.25;
    return base * select(0.55, 0.95, odd);
}

/// Performance > Shading detail "Low": the sun (one shadow-map tap), its
/// ambient and the fog. No material maps, sky reflection, light grid, local
/// lights or specular. Called from part_shade after the box faces' surfaces.
fn part_shade_low(in: PartOut, base: vec3<f32>, alpha: f32, kind: f32) -> vec4<f32> {
    let pd = unpack_part(in);
    let in_world = pd.world;
    let in_normal = pd.normal;
    var c: vec3<f32>;
    if (kind > 0.5 && kind < 1.5) {
        // Neon: its own colour, unlit (cheap and the same as the full path).
        c = base * base * NEON_GLOW;
    } else {
        let n = normalize(in_normal);
        let l = normalize(g.sun_dir.xyz);
        let ndl = max(dot(n, l), 0.0);
        var light = g.ambient.rgb + g.outdoor.rgb * sky_gain();
        var coarse_shadow = 1.0;
        if (g.perf.w > 0.5) {
            let grid = light_grid_channels(in_world, n);
            light = g.ambient.rgb + g.outdoor.rgb * grid.x * sky_gain() + local_grid_light(in_world, n);
            coarse_shadow = grid.y;
        }
        if (ndl > 0.0) {
            var shadow = coarse_shadow;
            if (g.bloom.z > 0.5) {
                let m = sun_shadow_map(in_world);
                if (m >= 0.0) { shadow = m; }
            }
            light += g.sun_color.rgb * g.sun_dir.w * ndl * shadow * sun_cover();
        }
        c = base * light;
    }
    let see_through_neon = kind > 0.5 && kind < 1.5 && alpha < 0.999;
    var visibility = 1.0;
    if (g.fog.z > 0.5) {
        let f = fog_amount(length(in_world - g.cam_pos.xyz));
        visibility = 1.0 - f;
        c = mix(c, fog_rgb_at(in_world), f);
    }
    if (see_through_neon) {
        // DefaultUnifiedNeonFS transparent variant (#460): _1033 = vis * alpha.
        let a = visibility * alpha;
        if (ENC_OUT) { return see_out(c, a, a); }
        return neon_over_scene(c, a, in.clip.xy);
    }
    return see_out(c, alpha, alpha);
}

// The low Studio material programs share the compact 8-varying PartOut layout.
@vertex
fn vs_part_opaque_low(v: PartIn) -> PartOut {
    return part_out(v);
}

/// The lowest solid-part pipelines' lamp cosine (x) and Blinn lobe (y).
/// Studio's low material VS puts the lobe in VARYING5.w; here both are
/// worked out per fragment (the packed PartOut has no varying to spare).
/// The flat-material gloss is computed once with the ambient constants.
fn low_lobe(world: vec3<f32>, n: vec3<f32>) -> vec2<f32> {
    let nl = dot(n, g.sun_dir.xyz);
    let gloss = g.low_ambient.w;
    let h = normalize(g.sun_dir.xyz + normalize(g.cam_pos.xyz - world));
    return vec2<f32>(nl, max(nl, 0.0) * (gloss * 0.055556) * exp2(gloss * 0.50359976 * (dot(n, h) - 1.0)));
}

/// The lowest solid-part pipelines' light on a surface: what multiplies its
/// colour, and the sun's highlight added to it. `nl` is the lamp cosine,
/// `lobe` the Blinn lobe (low_lobe).
struct LowLight {
    light: vec3<f32>,
    highlight: vec3<f32>,
}

fn low_light(world: vec3<f32>, n: vec3<f32>, nl: f32, lobe: f32, use_shadow_map: bool) -> LowLight {
    let grid = light_grid_channels(world, n);
    let ndl = max(nl, 0.0);
    let back_light = max(-nl, 0.0);
    var shadow = grid.y;
    if (use_shadow_map && (ndl > 0.0 || back_light > 0.0) && g.bloom.z > 0.5) {
        let mapped = sun_shadow_map(world);
        shadow = select(shadow, mapped, mapped >= 0.0);
    }
    let lamp = g.sun_color.rgb * g.sun_dir.w;
    let direct = lamp * ndl + g.lamp1.rgb * back_light;
    var out: LowLight;
    out.light = g.low_ambient.rgb + g.low_outdoor.rgb * grid.x * sky_gain()
        + local_grid_light(world, n) + direct * shadow * sun_cover();
    out.highlight = lamp * (0.1 * lobe * shadow * sun_cover());
    return out;
}

// The lowest solid-part pipeline has no transparent branches, normal maps
// or per-pixel light lists. Opaque fragments can keep early depth testing.
fn shade_opaque_low(in: PartOut, use_shadow_map: bool) -> vec4<f32> {
    if (g.perf.y > 0.5) { return vec4<f32>(scene_enc(vec3<f32>(0.02, 0.03, 0.02)), 1.0); }
    let pd = unpack_part(in);
    let in_world = pd.world;
    let in_normal = pd.normal;
    let in_uv = pd.uv;
    let in_corner = pd.corner;
    let in_emissive_albedo = pd.emissive_albedo;
    let code = u32(pd.extra.x + 0.5);
    let kind = f32(code & 7u);
    let layer = i32(code >> 4u) - 1;
    let mode = u32(pd.extra.w + 0.5);
    let mapped = (code & 8u) != 0u;
    let projected = face_studs(pd.objn, in_corner, pd.size_y, pd.oblique, pd.oblique_uv) * pd.mscale.xy + pd.mscale.zw;
    let mat_uv = select(projected, in_uv, mapped);
    let uv_dx = dpdx(in_uv);
    let uv_dy = dpdy(in_uv);
    let mat_dx = dpdx(mat_uv);
    let mat_dy = dpdy(mat_uv);
    let local_dx = dpdx(in_corner);
    let local_dy = dpdy(in_corner);
    let vertex_tint = sq(pd.vtint.rgb);
    var base = pd.color.rgb * vertex_tint;
    if (mode != 0u) {
        let sample = textureSampleGrad(tex, tex_sampler, in_uv, uv_dx, uv_dy);
        let raw = select(1.055 * pow(sample.rgb, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055),
            12.92 * sample.rgb, sample.rgb <= vec3<f32>(0.0031308));
        let squared = raw * raw;
        if (mode == 1u && pd.tint.w > 0.5) {
            let under = sqrt(max(pd.color.rgb, vec3<f32>(0.0))) * pd.vtint.rgb;
            base = sq(mix(under, raw * pd.tint.rgb * sqrt(max(in_emissive_albedo, 0.0)), sample.a));
        } else if (mode == 1u) {
            base = mix(base, squared * in_emissive_albedo * vertex_tint, sample.a);
        } else if (mode == 5u) {
            base *= squared;
        } else if (mode == 6u) {
            base = sq(raw * mix(vec3<f32>(1.0), pd.tint.rgb, sample.a)) * max(in_emissive_albedo, 0.0);
        } else {
            base = squared * in_emissive_albedo * vertex_tint;
        }
    } else if (layer >= 0 && u32(layer) < MAT_PARAM_LAYERS) {
        let kind_params = mat_params[5u * u32(layer) + 1u];
        let tiling = mat_params[5u * u32(layer)].w;
        let a = textureSampleGrad(mat_albedo, low_material_sampler,
            mat_uv * tiling, layer, mat_dx * tiling, mat_dy * tiling);
        let shader_type = u32(kind_params.z + 0.5);
        let tint = select(1.0, a.a, kind_params.w > 0.5 && shader_type != 10u && shader_type != 11u);
        base = sq(mix(vec3<f32>(1.0), sqrt(max(base, vec3<f32>(0.0))), vec3<f32>(tint)) * a.rgb);
    }
    let packed = u32(pd.extra.y + 0.5);
    let faces = (packed >> 1u) & 0x3FFFFu;
    if (faces != 0u) {
        base *= surface_shade(faces, pd.objn, in_corner, local_dx, local_dy);
    }
    if ((packed & 1u) != 0u) {
        base = placeholder_checker(base, pd.objn, in_corner, pd.size_y, pd.oblique, pd.oblique_uv);
    }
    let n = normalize(in_normal);
    let lobe = low_lobe(in_world, n);
    let ll = low_light(in_world, n, lobe.x, lobe.y, use_shadow_map);
    var color = select(base * ll.light + ll.highlight, base * base * NEON_GLOW, kind > 0.5 && kind < 1.5);
    var pp_fog = 0.0;
    if (g.fog.z > 0.5) {
        pp_fog = fog_amount(length(in_world - g.cam_pos.xyz));
        color = mix(color, fog_rgb_at(in_world), pp_fog);
    }
//#if PIXEL_PROBE
    let pp_flags = 2u | select(0u, 32u, kind > 0.5 && kind < 1.5) | select(0u, 64u, mode != 0u) | select(0u, 128u, pp_fog > 0.001) | select(0u, 256u, use_shadow_map);
    pixel_probe_push(in.clip, 2.0, pp_flags, 1.0, base, 0.5, n, 0.04, g.low_ambient.rgb, lobe.x, g.low_outdoor.rgb * lobe.x, lobe.y, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), pp_fog, ll.light, ll.highlight, vec3<f32>(0.0), vec3<f32>(0.0), color);
//#endif
    return vec4<f32>(scene_enc(color), 1.0);
}

@fragment
fn fs_part_opaque_low(in: PartOut) -> @location(0) vec4<f32> {
    return shade_opaque_low(in, false);
}

@fragment
fn fs_part_opaque_shadowed(in: PartOut) -> @location(0) vec4<f32> {
    return shade_opaque_low(in, true);
}

// A Decal / Texture on a part the lowest solid-part pipelines draw: lit by
// exactly the light of the face under it (low_light, the same lamp terms),
// so it shows the face's shadow and nothing else. Studio's decal material
// is a technique of the host's own shader group
// (MaterialGenerator::createDecalMaterial → setupTechniquesWithShaderGroup,
// with the shadow-map and SSAO stages bound).
@vertex
fn vs_decal_low(v: PartIn) -> PartOut {
    return part_out(v);
}

fn shade_decal_low(in: PartOut, use_shadow_map: bool) -> vec4<f32> {
    if (g.perf.y > 0.5) { return see_out(vec3<f32>(0.02, 0.03, 0.02), 1.0, 1.0); }
    let pd = unpack_part(in);
    // (as part_shade: an untiled Decal clamps at the image's edges)
    let edge_px = 0.5 / vec2<f32>(textureDimensions(tex));
    let suv = select(pd.uv, clamp(pd.uv, edge_px, vec2<f32>(1.0) - edge_px), pd.decal_clamp);
    let t_s = textureSample(tex, tex_sampler, suv);
    let t_raw = select(1.055 * pow(max(t_s.rgb, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), 12.92 * t_s.rgb, t_s.rgb <= vec3<f32>(0.0031308));
    let base = t_raw * t_raw * pd.color.rgb * sq(pd.vtint.rgb);
    let alpha = pd.color.a * t_s.a;
    let n = normalize(pd.normal);
    let lobe = low_lobe(pd.world, n);
    let ll = low_light(pd.world, n, lobe.x, lobe.y, use_shadow_map);
    var color = base * ll.light + ll.highlight;
    var pp_fog = 0.0;
    if (g.fog.z > 0.5) {
        pp_fog = fog_amount(length(pd.world - g.cam_pos.xyz));
        color = mix(color, fog_rgb_at(pd.world), pp_fog);
    }
//#if PIXEL_PROBE
    let pp_flags = 2u | 64u | select(0u, 128u, pp_fog > 0.001) | select(0u, 256u, use_shadow_map) | select(0u, 512u, alpha < 0.999);
    pixel_probe_push(in.clip, 3.0, pp_flags, alpha, base, 0.5, n, 0.04, g.low_ambient.rgb, lobe.x, g.low_outdoor.rgb * lobe.x, lobe.y, vec3<f32>(0.0), 1.0, vec3<f32>(0.0), pp_fog, ll.light, ll.highlight, vec3<f32>(0.0), vec3<f32>(0.0), color);
//#endif
    return see_out(color, alpha, alpha);
}

@fragment
fn fs_decal_low(in: PartOut) -> @location(0) vec4<f32> {
    return shade_decal_low(in, false);
}

@fragment
fn fs_decal_low_shadowed(in: PartOut) -> @location(0) vec4<f32> {
    return shade_decal_low(in, true);
}

@fragment
fn fs_decal_low_enc(in: PartOut) -> @location(0) vec4<f32> {
    ENC_OUT = true;
    return shade_decal_low(in, false);
}

@fragment
fn fs_decal_low_shadowed_enc(in: PartOut) -> @location(0) vec4<f32> {
    ENC_OUT = true;
    return shade_decal_low(in, true);
}

// Specialisations of part_shade (render.rs spec_source substitutes these
// constants in a separate module; plain consts here, not overrides: a module
// with overrides is translated again for every pipeline made from it): each
// is true by default (the paths taken at run time, as always); a pipeline that
// sets one false is only used for draws the CPU has checked never take that
// path, so the paths left compile to the same maths with fewer registers.
// SPEC_TEXTURED false: every instance has texture mode 0 (extra.w).
const SPEC_TEXTURED: bool = true;
// SPEC_SPECIAL_KINDS false: no glass (3), water (5) or ForceField (6) kind.
const SPEC_SPECIAL_KINDS: bool = true;
// SPEC_DEBUG_VIEWS false: the frame has no debug view (sky_rot.z <= 0.5).
const SPEC_DEBUG_VIEWS: bool = true;

fn part_shade(in: PartOut) -> vec4<f32> {
    // RUSTUDIO_PROBE_FLAT: the raster alone (overdraw, depth, MSAA), with no
    // shading: a measurement switch, not a quality level.
    if (g.perf.y > 0.5) {
        let flat_c = vec3<f32>(0.02, 0.03, 0.02);
        return vec4<f32>(select(flat_c, scene_enc(flat_c), ENC_OUT), 1.0);
    }
    let pd = unpack_part(in);
    let in_world = pd.world;
    let in_normal = pd.normal;
    let in_uv = pd.uv;
    let in_corner = pd.corner;
    let in_oblique = pd.oblique;
    let in_emissive_albedo = pd.emissive_albedo;
    // extra.x: shading kind (0..7), + 8 mesh-UV mapping, + 16 × (layer + 1).
    let code = u32(pd.extra.x + 0.5);
    let kind = f32(code & 7u);
    let layer = i32(code >> 4u) - 1;
    // Modern Realistic lighting uses the HQ material variant even when
    // an old Technology property is absent (env_spec.z is legacy state).
    let material_lq = layer >= 0 && !spec_pred(32u, g.env_spec.z > 0.5) && spec_pred(16u, g.sun_color.w > 0.5);
    // Material map coordinate and its screen gradients (taken here, in
    // uniform control flow): the mesh's UVs, or the box face in studs.
    var muv = face_studs(pd.objn, in_corner, pd.size_y, in_oblique, pd.oblique_uv) * pd.mscale.xy + pd.mscale.zw;
    if ((code & 8u) != 0u) {
        muv = in_uv;
    }
    let mdx = dpdx(muv);
    let mdy = dpdy(muv);
    let wdx = dpdx(pd.rel);
    let wdy = dpdy(pd.rel);
    let udx = dpdx(in_uv);
    let udy = dpdy(in_uv);
    let ddx = dpdx(in_corner);
    let ddy = dpdy(in_corner);
    var geo_n = normalize(in_normal);
    // Two-sided meshes: light the side that faces the camera, whatever the
    // triangle winding (imported meshes wind either way).
    if (dot(geo_n, -pd.rel) < 0.0) { geo_n = -geo_n; }
    var n = geo_n;
    let vtint = sq(pd.vtint.rgb);
    var base = pd.color.rgb * vtint;
    var alpha = pd.color.a;
    // Studio's opaque pass ignores VARYING2.w and texel alpha (MeshPart
    // TextureID, SpecialMesh TextureId: transparent texels draw their RGB);
    // once the part is translucent (Transparency > 0) both multiply alpha
    // (2026-11-13 Studio quads, docs/MECHANICS.md "Lighting model").
    let translucent = alpha < 0.999;
    if (translucent) {
        alpha = alpha * pd.vtint.a;
    }
    // Textures: 1 = over the part colour (mesh textures, clothing), 2 =
    // decal (its own alpha, tinted by Color3). Studio squares the raw texel
    // (× Color3) like every colour (DefaultUnifiedFlatOpaqueFS,
    // SurfaceAppearanceFS: (texture × VARYING2)²); the texture is stored
    // sRGB here (shared with GUI pipelines), so the sample is re-encoded to
    // its byte value, then squared. The part colour is squared already.
    // An untiled Decal clamps at the image's edges (a skinned mesh's
    // projection reaches past them: skin.rs decal_base); tiled Textures repeat.
    let mode = select(0u, u32(pd.extra.w + 0.5), SPEC_TEXTURED);
    var t_raw = vec3<f32>(1.0);
    var t = vec4<f32>(1.0);
    if (mode != 0u) {
        let decal_clamp = SPEC_TEXTURED && pd.decal_clamp;
        let edge_px = 0.5 / vec2<f32>(textureDimensions(tex));
        let suv = select(in_uv, clamp(in_uv, edge_px, vec2<f32>(1.0) - edge_px), decal_clamp);
        let t_s = textureSampleGrad(tex, tex_sampler, suv, udx, udy);
        t_raw = select(1.055 * pow(max(t_s.rgb, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055), 12.92 * t_s.rgb, t_s.rgb <= vec3<f32>(0.0031308));
        t = vec4<f32>(t_raw * t_raw, t_s.a);
    }
    if (SPEC_SPECIAL_KINDS && kind == 6.0) {
        // DefaultUnifiedForcefieldFS: the texture encodes pulse phase in
        // red (not albedo), with a minimum 5% rim coverage. No lighting.
        let view = normalize(g.cam_pos.xyz - in_world);
        let rim = 1.0 - clamp(2.0 * abs(dot(n, view)), 0.0, 1.0);
        let phase = abs(cos(0.3 * g.cam_pos.w) * cos(g.cam_pos.w));
        // Texture samplers decode sRGB; the pulse uses the original byte.
        let red = t_raw.r;
        let pulse = select(0.0, (1.0 - clamp(13.0 * abs(red - phase), 0.0, 1.0)) * t.a, mode != 0u && red > 0.0);
        let edge = max(rim, pulse);
        let cover = alpha * max(mix(pulse, 1.0, edge) * edge, 0.05);
        let fog = fog_amount(length(in_world - g.cam_pos.xyz));
        return see_out(mix(base, fog_rgb_at(in_world), fog), cover, cover * (1.0 - fog));
    }
    // A SurfaceAppearance (Studio's SurfaceAppearanceFS): its Color
    // multiplies the raw texel (VARYING7, a per-instance constant), the
    // vertex colour only the part colour (VARYING2); every AlphaMode mixes
    // before squaring. Overlay: mix(VARYING2, texel x Color, a); Transparency:
    // texel x Color, alpha x a; TintMask: mix(texel, texel x Color, a).
    let surface = pd.tint.w > 0.5;
    let sa_raw = t_raw * pd.tint.rgb * sqrt(max(in_emissive_albedo, 0.0));
    if (mode == 1u && surface) {
        let under = sqrt(max(pd.color.rgb, vec3<f32>(0.0))) * pd.vtint.rgb;
        let raw = mix(under, sa_raw, t.a);
        base = raw * raw;
    } else if (mode == 1u) {
        base = mix(base, t.rgb * in_emissive_albedo * vtint, t.a);
    } else if (mode == 6u) {
        let raw = t_raw * mix(vec3<f32>(1.0), pd.tint.rgb, t.a) * sqrt(max(in_emissive_albedo, 0.0));
        base = raw * raw;
    } else if (mode == 2u) {
        base = t.rgb * base;
        alpha = alpha * t.a;
    } else if (mode == 3u) {
        base = t.rgb * in_emissive_albedo * vtint;
        if (translucent) { alpha = alpha * t.a; }
    } else if (mode == 5u) {
        base = t.rgb * pd.color.rgb * vtint;
        if (translucent) { alpha = alpha * t.a; }
    } else if (mode == 4u) {
        // SurfaceAppearance AlphaMode Transparency: texel x Color, blended
        // by VARYING2.w x texel alpha at any Transparency (render.rs pass_of).
        base = select(t.rgb * in_emissive_albedo * vtint, sa_raw * sa_raw, surface);
        alpha = pd.color.a * pd.vtint.a * t.a;
    }
    // Performance > Shading detail: Low skips the material atlas below and
    // takes part_shade_low after the box faces' surfaces. Glass, water and
    // ViewportFrames keep their own paths.
    let low_part = spec_pred(1u, g.perf.x < 0.5) && kind < 2.5 && !spec_pred(8u, g.lamp1.w > 1.5);
    let cheap_material = low_part || (spec_pred(4u, g.perf.w > 0.5) && spec_pred(2u, g.perf.x < 1.5) && kind < 2.5 && !spec_pred(8u, g.lamp1.w > 1.5));
    // extra.y: placeholder (bit 0) and the six surfaces above it.
    // Material maps (Studio's part shader): colour × part colour, squared;
    // the normal map (OpenGL convention, X right, Y up the image) bends the
    // normal in the face's tangent frame.
    // The material's roughness / metalness (SpecularMap .y / .x in Studio's
    // Tiled FS); -1 = the flat parts' per-material value (env_spec.y).
    var mat_rough = -1.0;
    var mat_metal = 0.0;
    if (!(spec_pred(4u, g.perf.w > 0.5) && cheap_material) && (mode == 1u || mode >= 3u) && textureDimensions(surface_tex).x > 1u) {
        let sa = textureSampleGrad(surface_tex, tex_sampler, in_uv, udx, udy);
        mat_rough = sa.b;
        mat_metal = sa.a;
        let det = udx.x * udy.y - udx.y * udy.x;
        if (abs(det) > 1e-10) {
            let tangent = (wdx * udy.y - wdy * udx.y) / det;
            let bitangent = (wdy * udx.x - wdx * udy.x) / det;
            // The HQ SurfaceAppearance pass fades the tangent-space normal
            // toward the geometric normal with the environment specular distance.
            let distance = length(g.cam_pos.xyz - in_world);
            let normal_weight = clamp(1.0 - distance * ENV_SPEC_FADE, 0.0, 1.0);
            let tn = mix(vec3<f32>(0.0, 0.0, 1.0), mat_normal(sa), normal_weight);
            let tt = normalize(tangent - n * dot(n, tangent));
            let bb = normalize(bitangent - n * dot(n, bitangent));
            n = normalize(tt * tn.x - bb * tn.y + n * tn.z);
        }
    }
    var material_emission = vec3<f32>(0.0);
    var glass_alpha = alpha;
    var glass_scene_alpha = -1.0;
    if (mode == 0u && layer >= 0) {
        // Studio's part shaders (Studio measurements "Part materials").
        var mp0 = vec4<f32>(-1.0, 0.0, 0.0, 1.0);
        var mp1 = vec4<f32>(0.0);
        var mf = vec4<f32>(1.0, 1.0, 1.0, 0.0);
        var mc = vec4<f32>(0.0);
        var ms = vec4<f32>(1.0, 1.0, 1.0, 0.0);
        if (u32(layer) < MAT_PARAM_LAYERS) {
            mp0 = mat_params[5u * u32(layer)];
            mp1 = mat_params[5u * u32(layer) + 1u];
            mf = mat_params[5u * u32(layer) + 2u];
            mc = mat_params[5u * u32(layer) + 3u];
            ms = mat_params[5u * u32(layer) + 4u];
        }
        if (cheap_material) {
            let st = u32(mp1.z + 0.5);
            if (st != 0u) {
                // Cheaper material tiers read the colour map only (the pattern
                // that makes a wall read as brick or wood). No normal map, surface
                // map, emission or detail layer: those are the extra taps and the
                // tangent-frame maths the full path pays for.
                let a = textureSampleGrad(mat_albedo, studs_sampler, muv * mp0.w, layer, mdx, mdy);
                let tint = select(1.0, a.a, mp1.w > 0.5 && st != 10u && st != 11u);
                base = sq(mix(vec3<f32>(1.0), sqrt(max(base, vec3<f32>(0.0))), vec3<f32>(tint)) * a.rgb);
            }
        } else if (u32(mp1.z + 0.5) == 0u) {
            // Detail-only material (Plastic): keep base colour and flat plastic
            // roughness, perturbing only the surface normal by normalDetailScale.
            // Studio fades the detail normal to 0 as Transparency or Reflectance
            // reaches 0.5: clamp(alpha - 0.5, 0, 1) * clamp(1 - 2 * refl, 0, 1).
            let lq = material_lq;
            let depth = 1.0 / in.clip.w;
            let relief_fade = clamp(1.0 - depth * ENV_SPEC_FADE, 0.0, 1.0);
            let plastic_fade = clamp(2.0 * alpha - 1.0, 0.0, 1.0) * clamp(1.0 - 2.0 * pd.extra.z, 0.0, 1.0);
            if (!lq && mp0.z != 0.0 && relief_fade > 0.0 && plastic_fade > 0.0) {
                let dk = mp0.w * mp0.y;
                let dn = textureSampleGrad(mat_surface, studs_sampler, muv * dk, layer, mdx * dk, mdy * dk);
                let xy = (dn.rg * 2.0 - vec2<f32>(1.0)) * (mp0.z * relief_fade * plastic_fade);
                let det = mdx.x * mdy.y - mdx.y * mdy.x;
                if (abs(det) > 1e-20) {
                    let t = (wdx * mdy.y - wdy * mdx.y) / det;
                    let b = (wdy * mdx.x - wdx * mdy.x) / det;
                    let tt = normalize(t - n * dot(n, t));
                    let bb = normalize(b - n * dot(n, b));
                    n = normalize(tt * xy.x - bb * xy.y + n);
                }
            }
        } else {
        let shader_type = u32(mp1.z + 0.5);
        let lq = material_lq;
        let depth = 1.0 / in.clip.w;
        let fades = clamp(vec2<f32>(1.0) - depth * vec2<f32>(1.0 / MATERIAL_DIFFUSE_FADE_DEPTH, ENV_SPEC_FADE), vec2<f32>(0.0), vec2<f32>(1.0));
        var a: vec4<f32>;
        var su: vec4<f32>;
        var nm: vec3<f32>;
        var duv = muv;
        var dk = 1.0;
        if (mp1.y > 0.5) {
            // DefaultUnifiedDetiledFS: two copies of the maps, moved by
            // sin((3, 7) × i) for the noise level i and i + 1, mixed by its
            // fraction (the uv's own gradients for both).
            let k = detile_noise(muv * mp1.x) * DETILE_LEVELS;
            let f = fract(k);
            let i = floor(k);
            let ua = muv + sin(vec2<f32>(3.0, 7.0) * i);
            let ub = muv + sin(vec2<f32>(3.0, 7.0) * (i + 1.0));
            a = mix(textureSampleGrad(mat_albedo, studs_sampler, ua, layer, mdx, mdy),
                textureSampleGrad(mat_albedo, studs_sampler, ub, layer, mdx, mdy), f);
            let sa = textureSampleGrad(mat_surface, studs_sampler, ua, layer, mdx, mdy);
            let sb = textureSampleGrad(mat_surface, studs_sampler, ub, layer, mdx, mdy);
            su = mix(sa, sb, f);
            nm = mix(mat_normal(sa), mat_normal(sb), f);
        } else if (shader_type == 6u) {
            // DefaultUnifiedWangFS: atlas coordinates, gradients of the
            // unsplit uv. Detail normal still uses the original tiled uv.
            duv = muv * mp0.w;
            dk = mp0.w;
            let atlas = wang_uv(duv);
            a = textureSampleGrad(mat_albedo, studs_sampler, atlas, layer, mdx * dk, mdy * dk);
            su = textureSampleGrad(mat_surface, studs_sampler, atlas, layer, mdx * dk, mdy * dk);
            nm = mat_normal(su);
        } else {
            // DefaultUnifiedTiledFS: uv × textureTiling.
            duv = muv * mp0.w;
            dk = mp0.w;
            a = textureSampleGrad(mat_albedo, studs_sampler, duv, layer, mdx * dk, mdy * dk);
            su = textureSampleGrad(mat_surface, studs_sampler, duv, layer, mdx * dk, mdy * dk);
            // LQ's diffuse switch uses unscaled VARYING0 and fixed cutoff
            // 0.6. HQ HideDiffuse/HideAll use the material's cutoff.
            if (lq || shader_type == 7u || shader_type == 8u) {
                let cutoff = select(mc.x, MATERIAL_LQ_DIFFUSE_CUTOFF, lq);
                let uv = select(duv, muv, lq);
                let dx = select(mdx * dk, mdx, lq);
                let dy = select(mdy * dk, mdy, lq);
                let far = textureSampleGrad(mat_albedo, studs_sampler, uv * mf.x, layer, dx * mf.x, dy * mf.x);
                let near = textureSampleGrad(mat_albedo, studs_sampler, uv, layer, dx, dy);
                a = mix(far, near, clamp((fades.x - cutoff) * ms.x, 0.0, 1.0));
            }
            if ((!lq && shader_type == 8u) || shader_type == 10u || shader_type == 11u) {
                let sn = textureSampleGrad(mat_surface, studs_sampler, duv * mf.y, layer, mdx * dk * mf.y, mdy * dk * mf.y);
                let ss = textureSampleGrad(mat_surface, studs_sampler, duv * mf.z, layer, mdx * dk * mf.z, mdy * dk * mf.z);
                su = vec4<f32>(mix(sn.rg, su.rg, clamp((fades.y - mc.y) * ms.y, 0.0, 1.0)), mix(ss.ba, su.ba, clamp((fades.y - mc.z) * ms.z, 0.0, 1.0)));
            }
            nm = mat_normal(su);
        }
        mat_rough = su.b;
        mat_metal = su.a;
        if (shader_type == 10u || shader_type == 11u) {
            glass_alpha = clamp(2.0 * alpha - 1.0 + a.a, 0.0, 1.0);
        }
        // Built-in repetition-suppression shaders use diffuse alpha as a
        // Color3 mask, in Studio's pre-square colour space.
        // GlassFS multiplies Color3 directly; diffuse alpha only controls coverage.
        let tint = select(1.0, a.a, mp1.w > 0.5 && shader_type != 10u && shader_type != 11u);
        base = sq(mix(vec3<f32>(1.0), sqrt(max(base, vec3<f32>(0.0))), vec3<f32>(tint)) * a.rgb);
        if (shader_type == 9u) {
            let mask = textureSampleGrad(mat_emission, studs_sampler, duv, layer, mdx * dk, mdy * dk).r;
            material_emission = vec3<f32>(mf.w, mc.w, ms.w) * mask;
        }
        var xy = nm.xy;
        let z = nm.z * select(1.0, 10.0, shader_type == 10u || shader_type == 11u);
        // The detail normal (the material's second pack) at normalDetailTiling
        // × the main repeat: its xy × normalDetailScale added (z kept).
        if (mp0.x >= 0.0 && mp0.z != 0.0) {
            let t = mp0.y * dk;
            let dn = textureSampleGrad(mat_surface, studs_sampler, duv * mp0.y, i32(mp0.x), mdx * t, mdy * t);
            xy += (dn.rg * 2.0 - vec2<f32>(1.0)) * mp0.z;
        }
        // Relief fades out with distance (CB0[28].y, as the reflections).
        xy *= fades.y;
        // Invert the UV derivatives to recover the authored tangent frame.
        // The cross-product cotangent shortcut changes handedness with the
        // screen-space derivatives (WebGPU Y points down), reversing relief.
        // Studio WangVS supplies a rotated object tangent; WangFS uses
        // T * normal.x + cross(N, T) * normal.y + N * normal.z.
        let det = mdx.x * mdy.y - mdx.y * mdy.x;
        if (!lq && abs(det) > 1e-20) {
            let t = (wdx * mdy.y - wdy * mdx.y) / det;
            let b = (wdy * mdx.x - wdx * mdy.x) / det;
            let tt = normalize(t - n * dot(n, t));
            let bb = normalize(b - n * dot(n, b));
            n = normalize(tt * xy.x - bb * xy.y + n * z);
        }
        }
    }
    let packed = u32(pd.extra.y + 0.5);
    // The six faces' surfaces (18 bits; bit 19 is CastShadow, vs_shadow's).
    let faces = (packed >> 1u) & 0x3FFFFu;
    if (faces != 0u) {
        let ss = surface_sample(faces, pd.objn, in_corner, ddx, ddy);
        if (ss.has_surface) {
            if (low_part || cheap_material) {
                base *= ss.legacy_albedo;
            } else {
                base *= ss.albedo;
                let stud_depth = 1.0 / in.clip.w;
                let stud_fade = clamp(1.0 - stud_depth * ENV_SPEC_FADE, 0.0, 1.0);
                let sdet = ss.gx.x * ss.gy.y - ss.gx.y * ss.gy.x;
                if (stud_fade > 0.0 && abs(sdet) > 1e-20) {
                    let st = (wdx * ss.gy.y - wdy * ss.gx.y) / sdet;
                    let sb = (wdy * ss.gx.x - wdx * ss.gy.x) / sdet;
                    let stt = normalize(st - n * dot(n, st));
                    let sbb = normalize(sb - n * dot(n, sb));
                    let sxy = ss.normal_xy * stud_fade;
                    let sz = sqrt(max(1.0 - dot(sxy, sxy), 0.0001));
                    n = normalize(stt * sxy.x - sbb * sxy.y + n * sz);
                }
            }
        }
    }
    // Mesh placeholder: Studio's 4×4-stud checkerboard box.
    if ((packed & 1u) == 1u) {
        base = placeholder_checker(base, pd.objn, in_corner, pd.size_y, in_oblique, pd.oblique_uv);
    }
    // Performance > Shading detail Low: the box faces' surfaces above still
    // draw (one texel); the lighting below is what costs.
    if (low_part) {
        return part_shade_low(in, base, alpha, kind);
    }
    if (spec_pred(8u, g.lamp1.w > 1.5)) {
        // A ViewportFrame (vf_render.rs): Ambient² + LightColor² × N·L
        // toward -LightDirection (ambient, sun_color, sun_dir here, squared
        // already), clamped to 1, times the surface colour² (Studio 0.747,
        // checks/viewport-frame-render/studio); no shadows, sky, fog or
        // local lights. The blit takes the square root.
        let lit = min(g.ambient.rgb + g.sun_color.rgb * max(dot(n, normalize(g.sun_dir.xyz)), 0.0), vec3<f32>(1.0));
        return see_out(lit * base, alpha, alpha);
    }
    var c: vec3<f32>;
//#if PIXEL_PROBE
    var pp_flags: u32 = select(0u, 64u, mode != 0u) | select(0u, 512u, alpha < 0.999);
    var pp_albedo = base;
    var pp_rough = 0.5;
    var pp_f0 = 0.04;
    var pp_ambient = vec3<f32>(0.0);
    var pp_sv = 1.0;
    var pp_outdoor = vec3<f32>(0.0);
    var pp_lgy = 1.0;
    var pp_env_diff = vec3<f32>(0.0);
    var pp_shadow = 1.0;
    var pp_env_spec = vec3<f32>(0.0);
    var pp_sun_diff = vec3<f32>(0.0);
    var pp_sun_spec = vec3<f32>(0.0);
    var pp_local_diff = vec3<f32>(0.0);
    var pp_local_spec = vec3<f32>(0.0);
    var pp_fog = 0.0;
//#endif
    if (SPEC_SPECIAL_KINDS && kind > 4.5 && kind < 5.5) {
        // Terrain water (round 21, Studio's SmoothWater FS LQ): WaterColor
        // lit by ambient and the shadowed sun (no N·L), mixed with the sky's
        // reflection by (clamp(0.78 − 2.5|N·V|) + 0.3) × WaterReflectance;
        // WaterTransparency is how much of what's behind shows (the HQ
        // shader's depth blend). From below, the surface is the lit colour.
        // emissive.x = WaterReflectance, emissive.y = WaterTransparency.
        let up = normalize(in_normal);
        let below = dot(up, g.cam_pos.xyz - in_world) < 0.0;
        if (under_water() && (!below || up.y < WATER_INSIDE_MIN_UP)) {
            discard;
        }
        let vd = normalize(in_world - g.cam_pos.xyz);
        let shadow = sun_shadow(in_world, up);
        let lit = base * (g.ambient.rgb + g.outdoor.rgb * light_grid(in_world, up) * sky_gain()
            + g.sun_color.rgb * g.sun_dir.w * shadow * WATER_SUN);
        let fres = clamp((clamp(0.78 - 2.5 * abs(dot(n, vd)), 0.0, 1.0) + 0.3) * pd.emissive.x, 0.0, 1.0);
        if (below) {
            c = lit;
            alpha = WATER_BELOW_ALPHA;
        } else {
            c = mix(lit, sky_color(reflect(vd, n)), fres);
            alpha = clamp(1.0 - pd.emissive.y * (1.0 - fres), 0.0, 1.0);
        }
        if (g.fog.z > 0.5) {
            let d = length(in_world - g.cam_pos.xyz);
            let f = fog_amount(d);
            c = mix(c, fog_rgb_at(in_world), f);
        }
        return see_out(c, alpha, alpha);
    } else if (kind > 0.5 && kind < 1.5) {
        // Neon glows at its own colour, unlit (and blooms). See-through
        // Neon blends the same radiance (neon_over_scene below).
        c = base * base * NEON_GLOW;
//#if PIXEL_PROBE
        pp_flags |= 32u | 1024u;
//#endif
    } else if (spec_pred(2u, g.perf.x < 1.5) && kind < 2.5) {
        // Performance > Shading detail "Medium": the same diffuse light as
        // High (sun shadow, sky light grid, ambient), without the
        // environment BRDF, sky reflections, sun highlight or local lights.
        // Glass (kind == 3) stays on the refraction/composite branch below
        // because the glass pipeline uses blend: None.
        let l = normalize(g.sun_dir.xyz);
        let ndl = max(dot(n, l), 0.0);
        let lg = light_grid_channels(in_world, geo_n);
        let sv = lg.x;
        let shadow = select(1.0, sun_visibility_with_voxel(in_world, in_world, lg.y) * sun_cover(), ndl > 0.0);
        let med_env = select(vec3<f32>(0.0), env_cube(n, sv), spec_pred(32u, g.env_spec.z > 0.5));
        let med_sun = g.sun_color.rgb * g.sun_dir.w * ndl * shadow * sun_cover();
        let med_out = g.outdoor.rgb * sv * sky_gain();
        var med_loc = vec3<f32>(0.0);
        c = base * (g.ambient.rgb + med_out + med_env + med_sun);
        if (spec_pred(4u, g.perf.w > 0.5)) {
            med_loc = local_grid_light(in_world, geo_n);
            c += base * med_loc;
        }
//#if PIXEL_PROBE
        pp_flags |= 2u | select(0u, 256u, g.bloom.z > 0.5);
        pp_ambient = g.ambient.rgb;
        pp_sv = sv;
        pp_outdoor = med_out;
        pp_lgy = lg.y;
        pp_env_diff = med_env;
        pp_shadow = shadow;
        pp_sun_diff = med_sun;
        pp_local_diff = med_loc;
//#endif
    } else {
        let l = normalize(g.sun_dir.xyz);
        let ndl = max(dot(n, l), 0.0);
        // Studio's skylight scales OutdoorAmbient and the sky's diffuse
        // light (SkyAmbient, AmbientCube[0..5] in the FS): the light grid,
        // parts and terrain alike. Fetch skylight (.x) and coarse sun (.y) once.
        let lg = light_grid_channels(in_world, geo_n);
        let sv = lg.x;
        let shadow = select(1.0, sun_visibility_with_voxel(in_world, in_world, lg.y) * sun_cover(), ndl > 0.0);
        let is_glass = SPEC_SPECIAL_KINDS && kind > 2.5 && kind < 3.5;
        // Studio's HQ part FS (DefaultUnifiedFlatOpaqueFS / TiledFS /
        // PlasticReflectionFS variant 3, Studio measurements "Environment light
        // and AO"). s = EnvironmentSpecularScale, fading out with distance;
        // ShadowMap / Future only (env_spec.z).
        let v = normalize(g.cam_pos.xyz - in_world);
        let nv = max(dot(n, v), 1e-4);
        let fade = clamp(1.0 - length(g.cam_pos.xyz - in_world) * ENV_SPEC_FADE, 0.0, 1.0);
        let sS = select(0.0, g.sky_grad[1].w * fade, spec_pred(32u, g.env_spec.z > 0.5));
        // DefaultUnifiedFlatOpaqueVS decodes the flat material's gloss
        // byte to perceptual roughness. SmoothPlastic's highlight matches
        // byte 36 in the controlled panel captures.
        let smooth_plastic_rough = ENV_ROUGH_BASE + ENV_ROUGH_SCALE * inverseSqrt(36.0 * 0.17453);
        let flat_rough = select(g.env_spec.y, smooth_plastic_rough, kind == 2.0);
        let rough = select(flat_rough, ENV_ROUGH_BASE + ENV_ROUGH_SCALE * mat_rough, mat_rough >= 0.0);
        // Reflectance: Studio draws such parts with PlasticReflectionFS: the
        // albedo becomes the sharp sky reflection by Reflectance, no metal.
        let refl = pd.extra.z;
        let reflective = refl > 0.0 && !is_glass;
        let metal = select(mat_metal * sS, 0.0, reflective || is_glass);
        let f0 = mix(vec3<f32>(0.04), base, metal);
        let ab = brdf_ab(rough, nv);
        let fe = (f0 * ab.x + vec3<f32>(ab.y)) / max(ab.x + ab.y, 1e-4);
        let kd = 1.0 - metal;
        // The sun: GGX (a = roughness⁴), Schlick Fresnel at L·H.
        var sun_spec = vec3<f32>(0.0);
        var fs = vec3<f32>(0.0);
        // Q21's SmoothPlastic panels use GGX in Soft lighting even
        // when the selected shadow technique is the voxel grid.
        if (spec_pred(32u, g.env_spec.z > 0.5) || kind == 2.0) {
            let h = normalize(v + l);
            let nh = max(dot(n, h), 0.001);
            let lh = dot(l, h);
            let e = pow(1.0 - lh, 5.0);
            fs = vec3<f32>(e) + f0 * (1.0 - e);
            let a = pow(rough, 4.0);
            let d = (nh * a - nh) * nh + 1.0;
            let dterm = (a + a * a) / (d * d * (lh * 3.0 + 0.5) * (nh * 0.75 + 0.25));
            // The Realistic pass applies cover² to the highlight after
            // N·L has already been scaled by cover.
            let cover = sun_cover();
            let spec_cover = cover * select(cover, 1.0, spec_pred(16u, g.sun_color.w > 0.5));
            sun_spec = fs * dterm * ndl * shadow * g.sun_color.rgb * g.sun_dir.w * spec_cover;
        }
        let sun_light = g.sun_color.rgb * g.sun_dir.w * ndl * shadow;
        // Lamp1 lights what faces away from Lamp0, through the same shadow
        // term (HQ part FS: CB0[17] × (1 − metal) × clamp(−N·L × shadow)):
        // with the sun's shadow map on, a face turned from the light is in
        // its own object's shadow, so only without it does Lamp1 show.
        let nl = dot(n, l);
        // Voxel / Soft-LQ (DefaultUnifiedFlatOpaqueVS 0: VARYING5 = Lamp0 ×
        // sat(N·L) + Lamp1 × sat(−N·L), all × the grid's sun channel).
        let voxel_sun = spec_pred(16u, g.sun_color.w > 0.5) && !spec_pred(32u, g.env_spec.z > 0.5);
        var back = select(0.0, -nl, nl < 0.0 && g.bloom.z < 0.5);
        if (voxel_sun && nl < 0.0) {
            back = -nl * select(1.0, lg.y, g.bloom.z >= 0.5) * sun_cover();
        }
        // LQ TiledFS.0 uses AmbientColorNoIBL / SkyAmbientNoIBL and
        // geometric (vertex) normals, with no environment BRDF contribution.
        var light = select((kd - fe * sS * kd) * env_cube(n, sv), vec3<f32>(0.0), material_lq)
            + g.ambient.rgb + g.outdoor.rgb * sv * sky_gain()
            + (kd - fs * sS * kd) * sun_light
            + g.lamp1.rgb * kd * back;
        let local = local_pbr(in_world, select(n, geo_n, spec_pred(16u, g.sun_color.w > 0.5)), v, rough, f0, kd, sS);
        light += local.diffuse;
        sun_spec += local.specular;
        // RUSTUDIO_SHADE_DEBUG light / local / sun / ambient: that light alone, no albedo.
        if (SPEC_DEBUG_VIEWS && g.sky_rot.z > 4.5) {
            let dm = g.sky_rot.z;
            var dl = light;
            if (dm > 5.5 && dm < 6.5) { dl = local.diffuse; }
            else if (dm > 6.5 && dm < 7.5) { dl = (kd - fs * sS * kd) * sun_light; }
            else if (dm > 10.5) { dl = vec3<f32>(sv); }
            else if (dm > 9.5) { dl = vec3<f32>(light_grid_sun(in_world, n)); }
            else if (dm > 8.5) { dl = vec3<f32>(max(sun_shadow_map(in_world), 0.0)); }
            else if (dm > 7.5) { dl = light - local.diffuse - (kd - fs * sS * kd) * sun_light; }
            let dbg = dl * 0.25;
            return vec4<f32>(select(dbg, scene_enc(dbg), ENC_OUT), 1.0);
        }
        var albedo = base;
        if (reflective) {
            // PlasticReflectionFS.3 _2293: outdoor cube, independent of skylight.
            albedo = mix(base, env_reflect(reflect(-v, n), rough, 1.0, true), refl);
        }
        c = light * albedo;
        var env_spec_term = vec3<f32>(0.0);
        if (!is_glass) {
            env_spec_term = env_reflect(reflect(-v, n), rough, sv, reflective) * fe * sS;
            c += env_spec_term + sun_spec;
        }
//#if PIXEL_PROBE
        pp_flags |= 1u
            | select(0u, 2u, material_lq)
            | select(0u, 4u, voxel_sun)
            | select(0u, 8u, reflective)
            | select(0u, 16u, is_glass)
            | select(0u, 256u, g.bloom.z > 0.5);
        pp_albedo = albedo;
        pp_rough = rough;
        pp_f0 = (f0.r + f0.g + f0.b) / 3.0;
        pp_ambient = g.ambient.rgb;
        pp_sv = sv;
        pp_outdoor = g.outdoor.rgb * sv * sky_gain();
        pp_lgy = lg.y;
        pp_env_diff = select((kd - fe * sS * kd) * env_cube(n, sv), vec3<f32>(0.0), material_lq);
        pp_shadow = shadow;
        pp_env_spec = env_spec_term;
        pp_sun_diff = (kd - fs * sS * kd) * sun_light + g.lamp1.rgb * kd * back;
        pp_sun_spec = sun_spec - local.specular;
        pp_local_diff = local.diffuse;
        pp_local_spec = local.specular;
//#endif
        if (is_glass) {
            // GlassFS.3: premultiplied base plus tinted outdoor reflection
            // at grazing angles. Environment BRDF and sun are additive;
            // Reflectance mixes the base with that same tinted reflection.
            let a = glass_alpha;
            let reflection = env_reflect(reflect(-v, n), rough, sv, false)
                * mix(vec3<f32>(1.0), base, 0.5);
            let grazing = 0.8 * (1.0 - nv) * (1.0 - nv) * clamp(2.0 * alpha, 0.0, 1.0);
//#if STANDARD_BINDINGS
            var scene = vec4<f32>(0.0);
            if (alpha < 0.999) { scene = glass_scene_at(pd.rel, n, alpha); }
            let tinted = scene.rgb * mix(vec3<f32>(1.0), sqrt(max(pd.color.rgb, vec3<f32>(0.0))), clamp(2.0 * alpha, 0.0, 1.0));
            // GlassTransparentFS.8 _1111 includes alpha once here and
            // once in the scene composite below (the shader's intentional a²).
            let lit = mix(light * base * a, reflection, refl);
            c = mix(mix(tinted, lit, a), reflection, grazing)
                + env_reflect(reflect(-v, n), rough, sv, false) * fe * sS * a + sun_spec;
            // GlassTransparentFS.8 _1094/_1128: preserve scene alpha by
            // the ratio of tinted to untinted scene energy (linear HDR here).
            let energy = dot(tinted, vec3<f32>(1.0)) / (dot(scene.rgb, vec3<f32>(1.0)) + 0.01);
            glass_scene_alpha = mix(mix(mix(1.0, scene.a, energy), 1.0, a), 1.0, grazing);
            // Scene is already composited; replace the pixel before applying fog.
            alpha = 1.0;
//#else
            let lit = mix(light * base, reflection, refl);
            let spec = env_reflect(reflect(-v, n), rough, sv, false) * fe * sS + sun_spec;
            c = mix(lit, reflection, grazing) + spec;
            alpha = clamp(a + grazing * (1.0 - a), 0.0, 1.0);
//#endif
        }
    }
    c += material_emission * base;
    // SurfaceAppearance emission: ColorMap x EmissiveMask x EmissiveTint x
    // EmissiveStrength, unlit.
    if ((mode == 1u || mode >= 3u) && any(pd.emissive > vec3<f32>(0.0))) {
        let emask = textureSampleGrad(emissive_tex, tex_sampler, in_uv, udx, udy).r;
        c += t.rgb * emask * pd.emissive;
    }
    // Debug views (RUSTUDIO_SHADE_DEBUG): world normal, or surface colour.
    if (!SPEC_DEBUG_VIEWS) {
    } else if (g.sky_rot.z > 0.5 && g.sky_rot.z < 1.5) {
        c = sq(n * 0.5 + vec3<f32>(0.5));
    } else if (g.sky_rot.z > 1.5 && g.sky_rot.z < 2.5) {
        c = base;
    } else if (g.sky_rot.z > 2.5 && g.sky_rot.z < 3.5) {
        c = sq(vec3<f32>(fract(in_uv), 0.0));
    } else if (g.sky_rot.z > 3.5 && g.sky_rot.z < 4.5) {
        c = vec3<f32>(light_grid(in_world, n));
    }
    // Premultiplied (see-through parts blend One, OneMinusSrcAlpha).
    let see_through_neon = kind > 0.5 && kind < 1.5 && alpha < 0.999;
    // Fog (FogStart..FogEnd, FogColor); DefaultUnifiedNeonFS mixes Neon
    // toward the fog colour by the same visibility.
    var visibility = 1.0;
    if (g.fog.z > 0.5) {
        let d = length(in_world - g.cam_pos.xyz);
        let f = fog_amount(d);
        visibility = 1.0 - f;
        c = mix(c, fog_rgb_at(in_world), f);
//#if PIXEL_PROBE
        pp_fog = f;
        if (f > 0.001) { pp_flags |= 128u; }
//#endif
    }
//#if PIXEL_PROBE
    if (any(material_emission > vec3<f32>(0.0))) { pp_flags |= 1024u; }
    pixel_probe_push(in.clip, 1.0, pp_flags, alpha, pp_albedo, pp_rough, n, pp_f0, pp_ambient, pp_sv, pp_outdoor, pp_lgy, pp_env_diff, pp_shadow, pp_env_spec, pp_fog, pp_sun_diff, pp_sun_spec, pp_local_diff, pp_local_spec, c);
//#endif
    if (see_through_neon) {
        // DefaultUnifiedNeonFS transparent variant (#460): _1033 = vis * alpha.
        let a = visibility * alpha;
        // Drawn into the encoded scene: Studio's blend itself.
        if (ENC_OUT) { return see_out(c, a, a); }
        return neon_over_scene(c, a, in.clip.xy);
    }
    if (glass_scene_alpha >= 0.0) {
        let visibility = select(1.0, 1.0 - fog_amount(length(in_world - g.cam_pos.xyz)), g.fog.z > 0.5);
        // (No blending: the composite replaces the pixel.)
        return see_out(c, 1.0, glass_scene_alpha * visibility);
    }
    return see_out(c, alpha, alpha);
}

// --------------------------------------------------------------- water
// Terrain water after Studio's SmoothWater FS / VS (the HQ variant with
// GBufferColor / GBufferDepth; water.rs): the opaque
// scene shows through, bent by the ripples and fading to the lit
// WaterColor with depth; the sky reflects by the same Fresnel term as the
// LQ shader; GGX sun glint (F0 0.02) off the animated normal maps.

struct WaterParams {
    wave: vec4<f32>,   // x wave number, y phase, z amplitude, w frame blend
    frames: vec4<f32>, // x frame a, y frame b, z depth scale, w depth offset
    view: vec4<f32>,   // xy target size, z wave fade, w near plane
};

@group(2) @binding(0) var<uniform> wp: WaterParams;
@group(2) @binding(1) var water_normals: texture_2d_array<f32>;
@group(2) @binding(2) var water_sampler: sampler;
@group(2) @binding(3) var scene_color: texture_2d<f32>;
@group(2) @binding(4) var scene_depth: texture_depth_multisampled_2d;

@vertex
fn vs_water(v: PartIn) -> PartOut {
    var o = part_out(v);
    let rel = o.p0.xyz;
    let p = rel + g.cam_pos.xyz;
    // Two crossing sine waves (SmoothWater VS), fading with view depth.
    let fade = clamp(1.0 - length(rel) * wp.view.z, 0.0, 1.0);
    let k = wp.wave.x;
    let dy = (sin((p.z - p.x) * k - wp.wave.y) + sin((p.z + p.x) * k + wp.wave.y)) * wp.wave.z * fade;
    let rel_w = vec3<f32>(rel.x, rel.y + dy, rel.z);
    o.p0 = vec4<f32>(rel_w, o.p0.w);
    o.clip = g.view_proj * vec4<f32>(rel_w, 1.0);
    return o;
}

/// A view ray's direction through NDC `ndc` (inv_view_proj is the
/// ordinary projection's inverse, camera-relative).
fn ray_dir(ndc: vec2<f32>) -> vec3<f32> {
    let a = g.inv_view_proj * vec4<f32>(ndc, 0.0, 1.0);
    let b = g.inv_view_proj * vec4<f32>(ndc, 1.0, 1.0);
    return normalize(b.xyz / b.w - a.xyz / a.w);
}

/// The opaque scene's camera-relative position behind pixel `px`: the infinite
/// reverse-Z depth is NEAR / view depth (wp.view.w = NEAR).
fn scene_rel(px: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(scene_depth));
    let c = clamp(vec2<i32>(px), vec2<i32>(0), size - vec2<i32>(1));
    let d = textureLoad(scene_depth, c, 0);
    let uv = (vec2<f32>(c) + 0.5) / vec2<f32>(size);
    let dir = ray_dir(vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0));
    if (d <= 1e-7) {
        return dir * 1e6;
    }
    let fwd = ray_dir(vec2<f32>(0.0, 0.0));
    return dir * ((wp.view.w / d) / max(dot(dir, fwd), 1e-3));
}

fn scene_rgb(px: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(scene_color));
    let c = clamp(vec2<i32>(px), vec2<i32>(0), size - vec2<i32>(1));
    return scene_dec(textureLoad(scene_color, c, 0).rgb);
}

// SmoothWaterFSUnified.7: eight bounded screen-space reflection steps.
// Depth and ray travel use clip W (view depth), matching GBufferDepth.
fn water_reflection(rel: vec3<f32>, ray: vec3<f32>, env: vec3<f32>) -> vec3<f32> {
    let origin = g.view_proj * vec4<f32>(rel, 1.0);
    let direction = g.view_proj * vec4<f32>(ray, 0.0);
    let bound = origin.w * 0.2;
    var travel = 1.0;
    for (var i = 0u; i < 8u; i++) {
        let probe = origin + direction * travel;
        let uv = probe.xy / probe.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
        let hit = scene_rel(uv * wp.view.xy);
        let depth = min((g.view_proj * vec4<f32>(hit, 1.0)).w, 500.0);
        travel += clamp(depth - probe.w, -bound, bound);
    }
    let probe = origin + direction * travel;
    let uv = probe.xy / probe.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    let depth = min((g.view_proj * vec4<f32>(scene_rel(uv * wp.view.xy), 1.0)).w, 500.0);
    let valid = abs(uv.x - 0.5) < 0.55 && abs(uv.y - 0.5) < 0.5
        && abs(depth - probe.w) < 10.0 && direction.w > 0.0;
    let weight = select(0.0, clamp(3.9 - max(origin.w, probe.w) * 0.008, 0.0, 1.0), valid);
    return mix(env, scene_rgb(uv * wp.view.xy), weight);
}

@fragment
fn fs_water(in: PartOut) -> @location(0) vec4<f32> {
    let pd = unpack_part(in);
    let in_world = pd.world;
    let in_normal = pd.normal;
    let in_uv = pd.uv;
    let px = in.clip.xy;
    let water_d = length(pd.rel);
    // Its own depth test against the opaque scene (no depth attachment).
    let behind = scene_rel(px);
    let scene_d0 = (g.view_proj * vec4<f32>(behind, 1.0)).w;
    let view_d = (g.view_proj * vec4<f32>(pd.rel, 1.0)).w;
    if (scene_d0 < view_d - 0.05) {
        discard;
    }
    // Native captured water uses cull-none and shades every interface.
    // Keep exit walls/bottoms; reverse-Z and scene depth resolve coverage.
    let up = normalize(in_normal);
    let v = normalize(-pd.rel);
    // Ripples: the normal maps projected along the face's main axis every
    // 20 studs (× 0.05), two frames blended; normal X / Y in .w / .y.
    let a = abs(up);
    var uv = in_world.xz;
    var s = 1.0;
    if (a.x > a.y && a.x >= a.z) {
        uv = in_world.zy;
        s = 0.0;
    } else if (a.z > a.y && a.z > a.x) {
        uv = in_world.xy;
        s = 0.0;
    }
    uv = uv * 0.05;
    // SmoothWaterVS / FS: each triangle corner shifts the map by its cell's
    // random byte r, (r, floor(r × 2.6651442)) × 0.1, and the three corner
    // samples are blended by barycentric weight, so the 20-stud tile never
    // repeats visibly. The bytes and weights come packed in the UVs (water
    // mesh, viewport.rs).
    let packed_x = floor(in_uv.x * 0.25 + 1e-3);
    let packed_y = floor(in_uv.y * 0.25 + 1e-3);
    let r0 = packed_x - floor(packed_x / 256.0) * 256.0;
    let r1 = floor(packed_x / 256.0);
    let r2 = packed_y;
    let b0 = clamp(in_uv.x - packed_x * 4.0, 0.0, 1.0);
    let b1 = clamp(in_uv.y - packed_y * 4.0, 0.0, 1.0);
    let bw = vec3<f32>(b0, b1, max(1.0 - b0 - b1, 0.0)) / max(b0 + b1 + max(1.0 - b0 - b1, 0.0), 1e-4);
    let o0 = vec2<f32>(r0, floor(r0 * 2.6651442)) * 0.1;
    let o1 = vec2<f32>(r1, floor(r1 * 2.6651442)) * 0.1;
    let o2 = vec2<f32>(r2, floor(r2 * 2.6651442)) * 0.1;
    // One derivative set for all three (the offsets are constant per triangle).
    let ddx_uv = dpdx(uv);
    let ddy_uv = dpdy(uv);
    let fa = i32(wp.frames.x);
    let fb = i32(wp.frames.y);
    let t = mix(
        textureSampleGrad(water_normals, water_sampler, uv + o0, fa, ddx_uv, ddy_uv) * bw.x
            + textureSampleGrad(water_normals, water_sampler, uv + o1, fa, ddx_uv, ddy_uv) * bw.y
            + textureSampleGrad(water_normals, water_sampler, uv + o2, fa, ddx_uv, ddy_uv) * bw.z,
        textureSampleGrad(water_normals, water_sampler, uv + o0, fb, ddx_uv, ddy_uv) * bw.x
            + textureSampleGrad(water_normals, water_sampler, uv + o1, fb, ddx_uv, ddy_uv) * bw.y
            + textureSampleGrad(water_normals, water_sampler, uv + o2, fb, ddx_uv, ddy_uv) * bw.z,
        wp.wave.w);
    let xy = t.wy * 2.0 - vec2<f32>(1.0);
    let tz = sqrt(clamp(1.0 - dot(xy, xy), 0.0, 1.0));
    let tan_ = mix(vec3<f32>(up.z, 0.0, -up.x), vec3<f32>(-up.y, up.x, 0.0), s);
    let bit = mix(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, -up.z, up.y), s);
    var nm = normalize(tan_ * xy.x + bit * xy.y + up * tz);
    if (dot(nm, nm) < 0.5) { nm = up; }
    // SmoothWaterFSUnified: the reflection blend deliberately stays unnormalized.
    let nr = mix(up, nm, 0.25);
    // The lit water colour (as the LQ shader: no N·L).
    let lg = light_grid_channels(in_world, up);
    let water_sky = lg.x;
    let shadow = sun_visibility_with_voxel(in_world, in_world, lg.y) * sun_cover();
    let lit = pd.color.rgb * (g.ambient.rgb + g.outdoor.rgb * water_sky * sky_gain()
        + env_cube(nm, water_sky)
        + g.sun_color.rgb * g.sun_dir.w * shadow * WATER_SUN);
    // Refraction: the scene behind, offset by the ripples (0.05 of the
    // view), unless what's there is in front of the water.
    let size = wp.view.xy;
    let px1 = px + nm.xz * 0.05 * size;
    let scene_d1 = (g.view_proj * vec4<f32>(scene_rel(px1), 1.0)).w;
    let k1 = clamp(scene_d1 - view_d, 0.0, 1.0);
    let refr = mix(scene_rgb(px), scene_rgb(px1), k1);
    // Studio's GBufferDepth holds view depth to 500 studs (× 500).
    let depth = min(mix(scene_d0, scene_d1, k1), 500.0) - view_d;
    // How much water colour covers it: by the depth of water looked
    // through, and all of it far away (view depth × 0.004 − 1).
    let cover = clamp(clamp(depth * wp.frames.z + wp.frames.w, 0.0, 1.0)
        + clamp(view_d * 0.004 - 1.0, 0.0, 1.0), 0.0, 1.0);
    // Captured native underwater draw459 (FS_8e27f425): the same depth
    // blend and Fresnel run on both sides. No exit-interface transmission
    // specialization was present in the executed shader.
    var c: vec3<f32>;
    {
        let under = mix(refr, lit, cover);
        let reflected = reflect(-v, nr);
        let tint = mix(g.sky_grad[1].rgb, g.sky_grad[0].rgb, clamp(reflected.y * 1.5882353, 0.0, 1.0));
        let env = sky_color(reflected) * tint * water_sky;
        let fres = clamp((clamp(0.78 - 2.5 * abs(dot(nr, v)), 0.0, 1.0) + 0.3) * pd.emissive.x, 0.0, 1.0);
        c = mix(under, water_reflection(pd.rel, reflected, env), fres);
        // Sun glint: GGX, roughness 0.089 + 0.911 × the map's .x, F0 0.02.
        let l = normalize(g.sun_dir.xyz);
        let hv = normalize(v + l);
        let r = 0.089 + 0.911 * t.x;
        let a2 = (r * r) * (r * r);
        let ndh = max(0.001, dot(nm, hv));
        let ldh = dot(l, hv);
        let f5 = pow(1.0 - ldh, 5.0);
        let fr = f5 + 0.02 * (1.0 - f5);
        let den = (ndh * a2 - ndh) * ndh + 1.0;
        let dterm = (a2 + a2 * a2) / ((den * den) * (ldh * 3.0 + 0.5) * (ndh * 0.75 + 0.25));
        let spec_fade = clamp(1.0 - view_d * wp.view.z, 0.0, 1.0);
        c += fr * dterm * clamp(dot(nm, l) * shadow, 0.0, 1.0) * g.sun_color.rgb * g.sun_dir.w * spec_fade * sun_cover();
    }
    var pp_w_fog = 0.0;
    if (g.fog.z > 0.5) {
        pp_w_fog = fog_amount(water_d);
        c = mix(c, fog_rgb_at(in_world), pp_w_fog);
    }
//#if PIXEL_PROBE
    let pp_w_flags = 1u | 8u | select(0u, 128u, pp_w_fog > 0.001) | select(0u, 256u, g.bloom.z > 0.5);
    pixel_probe_push(in.clip, 6.0, pp_w_flags, 1.0, pd.color.rgb, 0.1, nm, 0.02, g.ambient.rgb, water_sky, g.outdoor.rgb * water_sky * sky_gain(), lg.y, env_cube(nm, water_sky), shadow, vec3<f32>(0.0), pp_w_fog, g.sun_color.rgb * g.sun_dir.w * shadow * WATER_SUN, vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0), c);
//#endif
    return vec4<f32>(scene_enc(c), 1.0);
}

// ------------------------------------------------------------- terrain
// Studio's smooth terrain shader (SmoothCluster VS / FS HQ;
// terrain.rs TerrainVertex, terrain_mat.rs): three corner
// materials per triangle, each projected on its own axis with its own random
// turn and offset, blended by barycentric weight sharpened by the textures'
// heights, recoloured in luma / chroma, lit with GGX (F0 0.04).

struct TerrainIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec4<f32>,  // snorm8: xyz, w = corner / 127
    @location(2) palette: vec4<u32>, // the corners' palette entries
    @location(3) axis: vec4<u32>,    // the corners' projection axes
    @location(5) wind_local: vec4<f32>,
    @location(4) rnd: vec4<u32>,     // the corners' random bytes
};

// MSAA can cover a blade sliver without covering the pixel center. Use a
// covered interpolation point so thin triangles cannot extrapolate root/tip
// lighting and world positions far outside their vertex ranges.
// Packed into 7 inter-stage f32 locations (0..6) with zero integer varyings
// and zero 24-bit bit-packing (every flat value is in 0..255, exact even in
// 16-bit precision on Adreno 6xx).
struct TerrainOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(perspective, centroid) t0: vec4<f32>, // xyz = world, w = uv2.x
    @location(1) @interpolate(perspective, centroid) t1: vec4<f32>, // xyz = normal, w = uv2.y
    @location(2) @interpolate(perspective, centroid) bary: vec2<f32>, // xy = bary.xy
    @location(3) @interpolate(perspective, centroid) uv01: vec4<f32>,
    @location(4) @interpolate(flat) palette: vec3<f32>,
    @location(5) @interpolate(flat) axis: vec3<f32>,
    @location(6) @interpolate(flat) rnd: vec3<f32>,
};

struct GrassOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(perspective, centroid) world: vec3<f32>,
    @location(1) @interpolate(perspective, centroid) normal_ao: vec4<f32>,
    @location(2) @interpolate(flat) palette_x: f32,
    @location(3) @interpolate(perspective, centroid) grass_direct: vec3<f32>,
    @location(4) @interpolate(perspective, centroid) grass_view: vec4<f32>,
};

// Per palette entry (material × 3 + face), four vec4s:
// [tiling, detiling, rotation, layer (−1 = none)], [height remap scale,
// offset, sharpness, 0], [luma scale, chroma cos, chroma sin, 0],
// [colour (linear) when the pack isn't loaded, 0].
struct TerrainParams {
    p: array<vec4<f32>, 276>,
};
@group(1) @binding(0) var<uniform> tp: TerrainParams;

// Studio's 18 projection axes (terrain.rs AXIS_U / AXIS_V: its CB2 axisU /
// axisV, 0.7 on the diagonals): 0–7 the XZ plane, 8–12 up, 13–17 down.
const TERRAIN_U = array<vec3<f32>, 18>(
    vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0),
    vec3<f32>(0.7, 0.0, -0.7), vec3<f32>(-0.7, 0.0, -0.7), vec3<f32>(0.7, 0.0, 0.7), vec3<f32>(-0.7, 0.0, 0.7),
    vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-0.7, 0.7, 0.0), vec3<f32>(-0.7, -0.7, 0.0), vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0),
    vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-0.7, -0.7, 0.0), vec3<f32>(-0.7, 0.7, 0.0), vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0),
);
const TERRAIN_V = array<vec3<f32>, 18>(
    vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0),
    vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0),
    vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.7, -0.7), vec3<f32>(0.0, -0.7, -0.7),
    vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.7, 0.7), vec3<f32>(0.0, -0.7, 0.7),
);

/// A corner's texture coordinate at `p` (SmoothCluster VS): (P·U, P·V) ×
/// tiling, turned by (r/128 − 1) × rotation and moved by
/// (r, ⌊2.6651442 r⌋) × 1/detiling, r the corner's cell byte.
fn terrain_uv(p: vec3<f32>, pal: u32, axis: u32, rnd: u32) -> vec2<f32> {
    let a = tp.p[pal * 4u];
    let i = min(axis, 17u);
    let uv = vec2<f32>(dot(p, TERRAIN_U[i]), dot(p, TERRAIN_V[i])) * a.x;
    let r = (f32(rnd) / 128.0 - 1.0) * a.z;
    let turned = uv * sqrt(max(1.0 - r * r, 0.0)) + uv.yx * vec2<f32>(r, -r);
    let k = f32(rnd);
    let offset = vec2<f32>(k, floor(k * 2.6651442)) * a.y;
    return turned + offset;
}

// Decoration grass (terrain.rs grass_blades): a blade's tip sinks into the
// ground with distance (Studio's Grass VS: smoothstep over the fade range
// times the blade's height), so far grass shrinks instead of popping.
// Grass bounds are supplied by the shared Rust configuration.
// Studio blades have an untextured olive albedo, independent of ground texels.
const GRASS_BLADE_COLOR: vec3<f32> = vec3<f32>(106.0, 127.0, 63.0) / 255.0;

// Native Grass VS value noise, validated against retained post-VS capture.
fn grass_hash(cell: vec2<f32>) -> f32 {
    // Clamp preserves the finite coordinate range and prevents multiply-add
    // contraction across the native hash rounding boundary.
    let scaled = clamp(cell * 0.3183099031448364, vec2<f32>(-1e20), vec2<f32>(1e20));
    let a = fract(scaled + vec2<f32>(0.7099999785423279, 0.11299999803304672)) * 50.0;
    return -1.0 + 2.0 * fract((a.x * a.y) * (a.x + a.y));
}
fn grass_noise(q: vec2<f32>) -> f32 {
    let cell = floor(q);
    let f = fract(q);
    let u = (f * f) * (vec2<f32>(3.0) - 2.0 * f);
    let a = grass_hash(cell) * (1.0-u.x) + grass_hash(cell+vec2<f32>(1.0,0.0)) * u.x;
    let b = grass_hash(cell+vec2<f32>(0.0,1.0)) * (1.0-u.x) + grass_hash(cell+vec2<f32>(1.0,1.0)) * u.x;
    return a * (1.0-u.y) + b * u.y;
}
fn grass_wind(local: vec2<f32>, phase: f32, direction: vec2<f32>, offset: vec2<f32>, bias: f32, amplitude: f32) -> vec2<f32> {
    return (direction * 0.4 * amplitude) * (grass_noise(local + vec2<f32>(phase) + 2.0 * offset) + bias);
}
// Color pass: wind, then sinking (Studio GrassVSUnified).
fn terrain_position(v: TerrainIn) -> vec3<f32> {
    return grass_position(v, true);
}
// Sun caster pass: Studio's GrassShadowVS_ (the sun cascades' grass caster,
// VS4426 in checks/grass-full-re/sweep) has no wind term, only the distance
// sink, so blade shadows hold still while the blades sway. Drawing swaying
// blades into the 0.07-stud cascade-0 texels made every frame's shadow
// differ (checks/grass-shadow-stability).
fn grass_position(v: TerrainIn, wind: bool) -> vec3<f32> {
    return grass_position_from(v, wind, g.cam_pos.xyz);
}
// `eye`: where the distance sink is measured from. The colour pass uses the
// camera; Studio's sun caster pass has its Globals CameraPosition set to the
// cascade's sphere centre, so blades far from that centre are cast sunk.
fn grass_position_from(v: TerrainIn, wind: bool, eye: vec3<f32>) -> vec3<f32> {
    var p = v.pos;
    if (v.palette.w > 0u) {
        // cam_pos.w is elapsed seconds. Phase is in noise-cell units;
        // one cell/second is the explicit compatibility rate (epoch is local).
        let phase = g.cam_pos.w * 1.0;
        if (wind && v.palette.w == 2u) {
            let w = grass_wind(v.wind_local.xy, phase, vec2<f32>(0.5), vec2<f32>(0.0), 0.0, v.wind_local.z);
            p.x += w.x;
            p.z += w.y;
        }
        let d = length(eye - p);
        let height = v.wind_local.w;
        let fade_end = select(GRASS_RADIUS, GRASS_NEAR_RADIUS, v.axis.w == 1u);
        let fade_len = select(GRASS_FADE_LEN, GRASS_NEAR_FADE_LEN, v.axis.w == 1u);
        let visibility = 1.0 - smoothstep(fade_end - fade_len, fade_end, d);
        p.y -= (1.0 - visibility) * height;
    }
    return p;
}

@vertex
fn vs_terrain(v: TerrainIn) -> TerrainOut {
    var o: TerrainOut;
    let p = v.pos;
    o.clip = g.view_proj * vec4<f32>(p - g.cam_pos.xyz, 1.0);
    let corner = u32(round(v.normal.w * 127.0));
    o.bary = vec2<f32>(f32(corner == 0u), f32(corner == 1u));
    o.uv01 = vec4<f32>(
        terrain_uv(v.pos, v.palette.x, v.axis.x, v.rnd.x),
        terrain_uv(v.pos, v.palette.y, v.axis.y, v.rnd.y),
    );
    let uv2 = terrain_uv(v.pos, v.palette.z, v.axis.z, v.rnd.z);
    o.t0 = vec4<f32>(p, uv2.x);
    o.t1 = vec4<f32>(v.normal.xyz, uv2.y);
    o.palette = vec3<f32>(v.palette.xyz);
    o.axis = vec3<f32>(v.axis.xyz);
    o.rnd = vec3<f32>(v.rnd.xyz);
    return o;
}

@vertex
fn vs_grass(v: TerrainIn) -> GrassOut {
    var o: GrassOut;
    let p = grass_position(v, true);
    o.clip = g.view_proj * vec4<f32>(p - g.cam_pos.xyz, 1.0);
    o.world = p;
    o.normal_ao = vec4<f32>(v.normal.xyz, select(1.0, 0.0, v.palette.w == 2u));
    o.palette_x = f32(v.palette.x);
    // Grass frame data.x = 2.2 + 1.7 * Lamp0Dir.y. Lamp0Dir points
    // away from the sun; our sun_dir points toward it.
    // Actual capture draw248 cb2[3]=(1.2,.6) on the tint path.
    // Legacy recolor uses (1,0); attenuation is interpolated after VS.
    let grass_tint = tp.p[v.palette.x * 4u + 2u].w > 0.5;
    let grass_height = select(vec2<f32>(1.0, 0.0), vec2<f32>(1.2, 0.6), grass_tint);
    let grass_ao = exp2((-select(1.0, 0.0, v.palette.w == 2u) * grass_height.x + grass_height.y) * (2.2 - 1.7 * g.sun_dir.y));
    let grass_l = normalize(g.sun_dir.xyz);
    let grass_nl = abs(dot(v.normal.xyz, grass_l));
    o.grass_direct = g.sun_color.rgb * g.sun_dir.w * clamp((grass_nl + 0.9) / 1.9, 0.0, 1.0) * grass_ao;
    if (!TERRAIN_LOW) {
        let grass_v = normalize(g.cam_pos.xyz - p);
        let grass_h = normalize(grass_l + grass_v);
        let grass_fade = 1.0 - clamp((length(g.cam_pos.xyz - p) - (GRASS_RADIUS) + 40.0) * 0.025, 0.0, 1.0);
        o.grass_view = vec4<f32>(grass_nl * 0.5 + 0.5, abs(dot(grass_h, v.normal.xyz)),
            dot(grass_v, -grass_l) * grass_fade * grass_ao,
            pow(clamp(grass_h.y, 0.0, 1.0), 8.0) * grass_fade * grass_ao);
    }
    return o;
}

/// Local lighting on HQ grass blades: 1-tap LightGrid lookup in Soft/ShadowMap
/// mode (GrassFSUnified LQ/SM) and clustered subsurface + blade-specular
/// evaluation in Realistic/Future mode (GrassFSUnified Future). Zero loop
/// iterations when no local light overlaps the blade's cell.
fn local_grass_lights(world: vec3<f32>, n: vec3<f32>, v: vec3<f32>, tip_ao: f32) -> LocalPbr {
    var result: LocalPbr;
    result.diffuse = vec3<f32>(0.0);
    result.specular = vec3<f32>(0.0);
    if (g.sun_color.w > 0.5 || !(g.env_spec.z > 0.5)) {
        result.diffuse = local_grid_light(world, vec3<f32>(0.0, 1.0, 0.0));
        return result;
    }
    let span = light_span(world);
    for (var j = span.start; j < span.end; j++) {
        let li = light_index(span, j);
        let light = lights[li];
        let lp = light_point(light, world);
        let to = lp - world;
        let range = light.pos_range.w;
        if (range <= 0.0) { continue; }
        let d2 = max(dot(to, to), 1e-6);
        if (d2 >= range * range) { continue; }
        let d = sqrt(d2);
        let dir = to / d;
        var atten = light_falloff(d, range);
        let kind = light.color.w;
        if (kind > 0.5) {
            let c = dot(-dir, light.dir.xyz);
            var cone: f32;
            if (kind > 1.5 && light.dir.w >= 0.9999) {
                cone = smoothstep(0.998, 0.9999, c);
            } else {
                cone = clamp((c - light.dir.w) / max(1.0 - light.dir.w, 1e-3), 0.0, 1.0);
            }
            atten *= cone * cone;
            if (kind > 1.5) {
                atten *= step(0.0, c);
            }
        }
        if (atten <= 0.0) { continue; }
        if (light.extra.w >= 0.0) {
            atten *= light_shadow(i32(light.extra.w), world);
        } else if (light.extra.z > 0.5) {
            atten *= light_occlusion(world, vec3<f32>(0.0, 1.0, 0.0), lp);
        }
        if (atten <= 0.0) { continue; }
        let surf_boost = select(0.0, sqrt(light.extra.x * light.extra.y) / max(d, 1e-3), kind > 1.5);
        let ndl = clamp(abs(dot(dir, n) + surf_boost), 0.0, 1.0);
        let blade_trans = exp2(-clamp(tip_ao, 0.0, 1.0) * mix(2.2, 0.5, abs(dir.y)));
        let lcol = light.color.rgb * blade_trans * atten;
        let vh = dir + v;
        let h = vh * inverseSqrt(max(dot(vh, vh), 1e-4));
        let half_ndl = ndl * 0.5 + 0.5;
        let back = clamp(dot(v, -dir) * (half_ndl * half_ndl * half_ndl), 0.0, 1.0);
        let nh2 = dot(n, h) * dot(n, h);
        let nh4 = nh2 * nh2;
        let hy = clamp(h.y, 0.0, 1.0);
        let hy2 = hy * hy;
        let hy4 = hy2 * hy2;
        let hy12 = hy4 * hy4 * hy4;
        result.diffuse += (vec3<f32>(back) + vec3<f32>((ndl + 0.9) * 0.5263158)) * lcol;
        result.specular += vec3<f32>((nh4 * nh4) * hy12) * lcol;
    }
    return result;
}

fn grass_blade_albedo(pal: u32) -> vec3<f32> {
    let rc = tp.p[pal * 4u + 2u];
    if (rc.w > 0.5) {
        let mean = tp.p[pal * 4u + 3u];
        let blade_base = select(vec3<f32>(194.0, 196.0, 188.0) / 255.0, mean.rgb, mean.w > 0.5);
        return blade_base * rc.rgb;
    }
    let y = ycocg(GRASS_BLADE_COLOR);
    let yc = vec3<f32>(y.x * rc.x, rc.y * y.y - rc.z * y.z, rc.z * y.y + rc.y * y.z);
    return vec3<f32>(yc.x - yc.z + yc.y, yc.x + yc.z, yc.x - yc.z - yc.y);
}

@fragment
fn fs_grass(in: GrassOut) -> @location(0) vec4<f32> {
    if (TERRAIN_CAPTURE_ID) {
        return vec4<f32>(0.0, 1.0, 0.0, 1.0);
    }
    if (g.perf.z > 0.5) { return vec4<f32>(scene_enc(vec3<f32>(0.02, 0.03, 0.02)), 1.0); }
    let albedo = grass_blade_albedo(u32(round(in.palette_x)));
    let cheap = TERRAIN_LOW || (g.perf.w > 0.5 && g.perf.x < 1.5);
    if (cheap) {
        let grid_n = vec3<f32>(0.0, 1.0, 0.0);
        let grid = light_grid_channels(in.world, grid_n);
        var shadow = grid.y;
        if (g.bloom.z > 0.5) {
            let visibility = sun_shadow_map(in.world);
            shadow = select(shadow, visibility, visibility >= 0.0);
        }
        let light = g.low_ambient.rgb + g.low_outdoor.rgb * grid.x * sky_gain()
            + local_grid_light(in.world, grid_n) + in.grass_direct * shadow * sun_cover();
        var c = albedo * albedo * light;
        var pp_g_fog = 0.0;
        if (g.fog.z > 0.5) {
            pp_g_fog = fog_amount(length(in.world - g.cam_pos.xyz));
            c = mix(c, fog_rgb_at(in.world), pp_g_fog);
        }
//#if PIXEL_PROBE
        pixel_probe_push(in.clip, 7.0, 2u | select(0u, 128u, pp_g_fog > 0.001), 1.0, albedo * albedo, 0.8, grid_n, 0.04, g.low_ambient.rgb, grid.x, g.low_outdoor.rgb * grid.x * sky_gain(), grid.y, vec3<f32>(0.0), shadow, vec3<f32>(0.0), pp_g_fog, in.grass_direct * shadow * sun_cover(), vec3<f32>(0.0), local_grid_light(in.world, grid_n), vec3<f32>(0.0), c);
//#endif
        return vec4<f32>(scene_enc(c), 1.0);
    }
    // HQ grass: light_grid + sun_shadow + local lights (LightGrid in Soft/SM,
    // clustered subsurface + blade specular in Realistic/Future).
    let grid_n = vec3<f32>(0.0, 1.0, 0.0);
    let lg = light_grid_channels(in.world, grid_n);
    let sv = lg.x;
    let grass_shadow = select(1.0, sun_visibility_with_voxel(in.world, in.world, lg.y) * sun_cover(), g.env_spec.z > 0.5);
    var grass_indoor = vec3<f32>(0.0);
    var grass_sky = vec3<f32>(0.0);
    for (var i = 0u; i < 6u; i += 1u) {
        grass_indoor += g.env_indoor[i].rgb / 6.0;
        grass_sky += g.env[i].rgb / 6.0;
    }
    let grass_ambient = g.ambient.rgb + grass_indoor;
    let grass_outdoor = g.outdoor.rgb + grass_sky - grass_indoor;
    let grass_v = normalize(g.cam_pos.xyz - in.world);
    let grass_local = local_grass_lights(in.world, in.normal_ao.xyz, grass_v, in.normal_ao.w);
    let blade_base = albedo * albedo;
    var grass_c = blade_base * (grass_ambient + grass_outdoor * sv + grass_local.diffuse + in.grass_direct * grass_shadow) + grass_local.specular;
    if (g.env_spec.z > 0.5) {
        let transmission = clamp(in.grass_view.z * pow(in.grass_view.x, 3.0), 0.0, 1.0);
        let highlight = pow(clamp(in.grass_view.y, 0.0, 1.0), 12.0) * in.grass_view.w;
        grass_c += (blade_base * transmission + vec3<f32>(highlight * sun_cover())) * g.sun_color.rgb * g.sun_dir.w * grass_shadow;
    }
    var pp_g_fog = 0.0;
    if (g.fog.z > 0.5) {
        pp_g_fog = fog_amount(length(in.world - g.cam_pos.xyz));
        grass_c = mix(grass_c, fog_rgb_at(in.world), pp_g_fog);
    }
//#if PIXEL_PROBE
    pixel_probe_push(in.clip, 7.0, 1u | select(0u, 128u, pp_g_fog > 0.001) | select(0u, 256u, g.bloom.z > 0.5), 1.0, blade_base, 0.8, in.normal_ao.xyz, 0.04, grass_ambient, sv, grass_outdoor * sv, lg.y, vec3<f32>(0.0), grass_shadow, vec3<f32>(0.0), pp_g_fog, in.grass_direct * grass_shadow, vec3<f32>(0.0), grass_local.diffuse, grass_local.specular, grass_c);
//#endif
    return vec4<f32>(scene_enc(grass_c), 1.0);
}

fn ycocg(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>((c.r + 2.0 * c.g + c.b) * 0.25, (c.r - c.b) * 0.5, (2.0 * c.g - c.r - c.b) * 0.25);
}

/// One corner's texels (SmoothCluster FS HQ reads three arrays at the
/// corner's coordinate): recoloured albedo as YCoCg, height, the normal
/// map's X / Y, roughness, metalness and the emissive mask.
struct TerrainSample {
    ycocg: vec3<f32>,
    height: f32,
    nxy: vec2<f32>,
    rough: f32,
    metal: f32,
    glow: f32,
};

fn terrain_sample(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, pal: u32, cheap: bool) -> TerrainSample {
    var s: TerrainSample;
    let a = tp.p[pal * 4u];
    let layer = i32(a.w);
    let rc = tp.p[pal * 4u + 2u];
    // Without its pack (not loaded, or packs off) a material shows its
    // average albedo (the colour table's avgAlbedo), recoloured like a texel:
    // what Studio draws before its texture arrays fill.
    var t = vec4<f32>(tp.p[pal * 4u + 3u].rgb, 0.5);
    var su = vec4<f32>(0.5, 0.5, 1.0, 0.0);
    var aux = vec2<f32>(0.0);
    if (layer >= 0) {
        // Studio's terrain arrays are 512² (a 1024² pack drops its top
        // level), which is level 1 of the 1024² layer: never finer than that
        // (magnified, Studio filters its 512² level).
        let fp = max(length(dx), length(dy)) * 1024.0;
        let k = select(1.0, 2.0 / max(fp, 1e-6), fp < 2.0);
        if (cheap) {
            t = textureSampleGrad(mat_albedo, low_material_sampler, uv, layer, dx * k, dy * k);
            if (rc.w > 0.5) {
                aux = textureSampleGrad(mat_emission, low_material_sampler, uv, layer, dx * k, dy * k).rg;
            }
        } else {
            t = textureSampleGrad(mat_albedo, studs_sampler, uv, layer, dx * k, dy * k);
            su = textureSampleGrad(mat_surface, studs_sampler, uv, layer, dx * k, dy * k);
            aux = textureSampleGrad(mat_emission, studs_sampler, uv, layer, dx * k, dy * k).rg;
        }
    }
    // MaterialColors recolour (luma scale, chroma turn): Studio bakes it
    // into the array texels, so it blends as YCoCg.
    // A 2022 or MaterialService override layer takes CB4's tint form instead:
    // albedo × mix(1, MaterialColor, tint mask) (row 2 = colour, .w = 1; the
    // mask rides in the emission texture's green channel).
    var y = ycocg(t.rgb);
    if (rc.w > 0.5) {
        let ty = ycocg(t.rgb * mix(vec3<f32>(1.0), rc.rgb, aux.y));
        s.ycocg = ty;
        s.height = t.a;
        s.nxy = su.rg;
        s.rough = su.b;
        s.metal = su.a;
        s.glow = aux.x;
        return s;
    }
    s.ycocg = vec3<f32>(y.x * rc.x, rc.y * y.y - rc.z * y.z, rc.z * y.y + rc.y * y.z);
    s.height = t.a;
    s.nxy = su.rg;
    s.rough = su.b;
    s.metal = su.a;
    s.glow = aux.x;
    return s;
}

override TERRAIN_LOW: bool = false;

fn terrain_shade(in: TerrainOut) -> vec4<f32> {
    let in_world = in.t0.xyz;
    let in_normal = in.t1.xyz;
    let in_uv2 = vec2<f32>(in.t0.w, in.t1.w);
    let in_bary = vec3<f32>(in.bary.x, in.bary.y, max(1.0 - in.bary.x - in.bary.y, 0.0));
    let in_palette = vec3<u32>(round(in.palette));
    let in_axis = vec3<u32>(round(in.axis));
    let in_rnd = vec3<u32>(round(in.rnd));
    // Opt-in capture: same animated geometry, rasterizer and depth writes.
    // Red = exposed terrain, green = decoration blade. No lighting inference.
    if (TERRAIN_CAPTURE_ID) {
        return vec4<f32>(1.0, 0.0, 0.0, 1.0);
    }
    // RUSTUDIO_PROBE_FLAT (see part_shade).
    if (g.perf.z > 0.5) { return vec4<f32>(0.02, 0.03, 0.02, 1.0); }
    let n0 = normalize(in_normal);
    // Keep derivatives in uniform control flow before the single-sample branch.
    let d0x = dpdx(in.uv01.xy);
    let d0y = dpdy(in.uv01.xy);
    let d1x = dpdx(in.uv01.zw);
    let d1y = dpdy(in.uv01.zw);
    let d2x = dpdx(in_uv2);
    let d2y = dpdy(in_uv2);
    let cheap = TERRAIN_LOW || (g.perf.w > 0.5 && g.perf.x < 1.5);
    let a0 = tp.p[in_palette.x * 4u];
    let same_mat = in_palette.x == in_palette.y && in_palette.y == in_palette.z
        && in_axis.x == in_axis.y && in_axis.y == in_axis.z;
    let far = clamp(sqrt(max(dot(d0x, d0x), dot(d0y, d0y))) * 7.0, 0.0, 1.0);
    let single_sample = same_mat && (
        (in_rnd.x == in_rnd.y && in_rnd.y == in_rnd.z)
        || (a0.y == 0.0 && a0.z == 0.0)
        || i32(a0.w) < 0
        || far >= 1.0
    );
    let s0 = terrain_sample(in.uv01.xy, d0x, d0y, in_palette.x, cheap);
    var s1 = s0;
    var s2 = s0;
    if (!single_sample) {
        s1 = terrain_sample(in.uv01.zw, d1x, d1y, in_palette.y, cheap);
        s2 = terrain_sample(in_uv2, d2x, d2y, in_palette.z, cheap);
    }
    // The low terrain variant blends authored albedo using the triangulated
    // weights, and lights the geometric normal with the same grids as parts.
    if (cheap) {
        let yc = select(s0.ycocg * in_bary.x + s1.ycocg * in_bary.y + s2.ycocg * in_bary.z, s0.ycocg, single_sample);
        let albedo = vec3<f32>(yc.x - yc.z + yc.y, yc.x + yc.z, yc.x - yc.z - yc.y);
        let grid = light_grid_channels(in_world, n0);
        let direct = max(dot(n0, normalize(g.sun_dir.xyz)), 0.0);
        var shadow = grid.y;
        if (g.bloom.z > 0.5 && direct > 0.0) {
            let visibility = sun_shadow_map(in_world);
            shadow = select(shadow, visibility, visibility >= 0.0);
        }
        let sun = g.sun_color.rgb * g.sun_dir.w * direct * shadow;
        let light = g.ambient.rgb + g.outdoor.rgb * grid.x * sky_gain()
            + local_grid_light(in_world, n0) + sun * sun_cover();
        var c = albedo * albedo * light;
        if (g.fog.z > 0.5) {
            c = mix(c, fog_rgb_at(in_world), fog_amount(length(in_world - g.cam_pos.xyz)));
        }
        return vec4<f32>(c, 1.0);
    }
    // Height blend (FS HQ): each corner's height remapped and weighted by its
    // barycentric; the highest wins over a softness of bary · sharpness; back
    // to plain barycentrics as the texture gets small on screen.
    let b0 = tp.p[in_palette.x * 4u + 1u];
    var w = in_bary;
    var yc = s0.ycocg;
    var nxy = s0.nxy;
    var rough_tex = s0.rough;
    var glow_tex = s0.glow;
    var glow_k = b0.w;
    var metal = s0.metal;
    var edge = f32(in_axis.x > 7u);
    if (!single_sample) {
        let b1 = tp.p[in_palette.y * 4u + 1u];
        let b2 = tp.p[in_palette.z * 4u + 1u];
        let h = in_bary * vec3<f32>(
            clamp(s0.height * b0.x + b0.y, 0.0, 1.0),
            clamp(s1.height * b1.x + b1.y, 0.0, 1.0),
            clamp(s2.height * b2.x + b2.y, 0.0, 1.0),
        );
        let soft = max(dot(in_bary, vec3<f32>(b0.z, b1.z, b2.z)), 1e-4);
        w = clamp((h - vec3<f32>(max(h.y, h.z), max(h.x, h.z), max(h.x, h.y)) + 0.5 * soft) / soft,
            vec3<f32>(0.0), vec3<f32>(1.0));
        w = w / max(w.x + w.y + w.z, 1e-4);
        w = mix(w, in_bary, far);
        yc = s0.ycocg * w.x + s1.ycocg * w.y + s2.ycocg * w.z;
        nxy = s0.nxy * w.x + s1.nxy * w.y + s2.nxy * w.z;
        rough_tex = s0.rough * w.x + s1.rough * w.y + s2.rough * w.z;
        glow_tex = s0.glow * w.x + s1.glow * w.y + s2.glow * w.z;
        glow_k = dot(in_bary, vec3<f32>(b0.w, b1.w, b2.w));
        metal = dot(vec3<f32>(s0.metal, s1.metal, s2.metal), w);
        edge = dot(vec3<f32>(vec3<u32>(in_axis.x, in_axis.y, in_axis.z) > vec3<u32>(7u)), w);
    }
    // Albedo: the corners' YCoCg texels blended, then R = Y − Cg + Co,
    // G = Y + Cg, B = Y − Cg − Co, unclamped (squared below).
    var albedo = vec3<f32>(yc.x - yc.z + yc.y, yc.x + yc.z, yc.x - yc.z - yc.y);
    // Normal (FS HQ): the corners' normal texels blended, the bump
    // strengthened by 1/|w| (blending flattens it), in Studio's fixed frame:
    // tangent (N.z, 0, −N.x) and bitangent (0, 1, 0) for corners on axes
    // 0–7 (the XZ plane), (−N.y, N.x, 0) and (0, −N.z, N.y) for axes 8–17
    // (up and down), blended by the weights.
    let nt = nxy * 2.0 - vec2<f32>(1.0);
    let nz = sqrt(clamp(1.0 - dot(nt, nt), 0.0, 1.0));
    let w_gain = select(inverseSqrt(max(dot(w, w), 1e-4)), 1.0, single_sample);
    let nb = normalize((vec3<f32>(nt, nz) - vec3<f32>(0.0, 0.0, 1.0)) * w_gain + vec3<f32>(0.0, 0.0, 1.0));
    let tan = mix(vec3<f32>(n0.z, 0.0, -n0.x), vec3<f32>(-n0.y, n0.x, 0.0), edge);
    let bit = mix(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, -n0.z, n0.y), edge);
    let n = normalize(tan * nb.x + bit * nb.y + n0 * nb.z);
    let rough = 0.089 + 0.911 * rough_tex;
    // Emission (FS HQ: Σ bary × the material's emissive strength (tint
    // white), × the blended mask).
    let glow = vec3<f32>(glow_k * glow_tex);
    let base = albedo * albedo;

    let l = normalize(g.sun_dir.xyz);
    let ndl = max(dot(n, l), 0.0);
    // The light grid's skylight (.x) and coarse sun (.y) in a single 3D lookup.
    // Bound terrain FS event271 _1136: world - Lamp0Dir * bits981668463
    // before both cascade selection and matrix lookup.
    let lg = light_grid_channels(in_world, n0);
    let sv = lg.x;
    let shadow = select(1.0, sun_visibility_with_voxel(in_world,
        in_world + g.sun_dir.xyz * bitcast<f32>(981668463u), lg.y) * sun_cover(), ndl > 0.0);
    // FS HQ blends dielectric F0 with the squared albedo by metalness.
    // Apply the environment BRDF (PrecomputedBRDF at roughness,
    // N·V), the sun's Schlick Fresnel at L·H; both take their share from the
    // diffuse light, scaled by EnvironmentSpecularScale (fading with distance).
    let v = normalize(g.cam_pos.xyz - in_world);
    let nv = max(dot(n, v), 1e-4);
    let fade = clamp(1.0 - length(g.cam_pos.xyz - in_world) * ENV_SPEC_FADE, 0.0, 1.0);
    let sS = select(0.0, g.sky_grad[1].w * fade, g.env_spec.z > 0.5);
    let ab = brdf_ab(rough, nv);
    let f0 = mix(vec3<f32>(0.04), base, metal);
    let fe = (f0 * ab.x + ab.y) / max(ab.x + ab.y, 1e-4);
    let hv = normalize(v + l);
    let vh = dot(l, hv);
    let e5 = pow(1.0 - clamp(vh, 0.0, 1.0), 5.0);
    let fr = e5 + f0 * (1.0 - e5);
    let sky_diffuse = (1.0 - fe * sS) * env_cube(n, sv);
    let sun_diffuse = (1.0 - fr * sS) * g.sun_color.rgb * g.sun_dir.w * ndl * shadow;
    var light = (sky_diffuse + sun_diffuse) * (1.0 - metal)
        + g.ambient.rgb + g.outdoor.rgb * sv * sky_gain() + glow;
    // The legacy terrain path lights back faces with Lamp1. The
    // Realistic SmoothCluster fragment pass only reads Lamp0.
    if (g.sun_color.w > 0.5) {
        light += g.lamp1.rgb * max(-dot(n, l), 0.0);
    }
    let terrain_local = local_pbr(in_world, select(n, n0, g.sun_color.w > 0.5), v, rough, f0, 1.0 - metal, sS);
    light += terrain_local.diffuse;
    var c = base * light;
    // Sun highlight: GGX (a = roughness⁴), and the prefiltered environment
    // along the reflection at mip roughness × 5.
    let a2 = rough * rough * rough * rough;
    let nh = max(dot(n, hv), 0.001);
    let dd = nh * nh * (a2 - 1.0) + 1.0;
    let spec = fr * (a2 + a2 * a2) / (dd * dd * (vh * 3.0 + 0.5) * (nh * 0.75 + 0.25));
    let cover = sun_cover();
    let spec_cover = cover * select(cover, 1.0, g.sun_color.w > 0.5);
    let terrain_sun_spec = g.sun_color.rgb * g.sun_dir.w * spec * ndl * shadow * fade * spec_cover;
    let terrain_local_spec = terrain_local.specular * fade;
    let terrain_env_spec = env_reflect(reflect(-v, n), rough, sv, false) * fe * sS;
    c += terrain_sun_spec;
    c += terrain_local_spec;
    c += terrain_env_spec;
    var pp_t_fog = 0.0;
    if (g.fog.z > 0.5) {
        let d = length(in_world - g.cam_pos.xyz);
        pp_t_fog = fog_amount(d);
        c = mix(c, fog_rgb_at(in_world), pp_t_fog);
    }
//#if PIXEL_PROBE
    let pp_t_flags = 1u | 64u | select(0u, 128u, pp_t_fog > 0.001) | select(0u, 256u, g.bloom.z > 0.5);
    pixel_probe_push(in.clip, 4.0, pp_t_flags, 1.0, base, rough, n, (f0.r + f0.g + f0.b) / 3.0, g.ambient.rgb, sv, g.outdoor.rgb * sv * sky_gain(), lg.y, sky_diffuse * (1.0 - metal), shadow, terrain_env_spec, pp_t_fog, sun_diffuse * (1.0 - metal), terrain_sun_spec, terrain_local.diffuse, terrain_local_spec, c);
//#endif
    if (g.sky_rot.z > 3.5) {
        // RUSTUDIO_SHADE_DEBUG=skylight: the sky a point sees.
        c = vec3<f32>(sv);
    }
    return vec4<f32>(c, 1.0);
}

@fragment
fn fs_terrain(in: TerrainOut) -> @location(0) vec4<f32> {
    return terrain_shade(in);
}

@fragment
fn fs_terrain_enc(in: TerrainOut) -> @location(0) vec4<f32> {
    if (TERRAIN_CAPTURE_ID) {
        return vec4<f32>(1.0, 0.0, 0.0, 1.0);
    }
    return vec4<f32>(scene_enc(terrain_shade(in).rgb), 1.0);
}

struct SunPass {
    vp: mat4x4<f32>,
    rect: vec4<f32>,
    hw: array<vec4<f32>, 3>,
    vw: array<vec4<f32>, 2>,
    vo: vec4<f32>,
    // The cascade's sphere centre (sun_shadow.rs PassRaw.centre).
    centre: vec4<f32>,
};
@group(1) @binding(0) var<uniform> sunp: SunPass;

struct TerrainShadowOut {
    @builtin(position) clip: vec4<f32>,
};

// True when the shadow depth pipeline uses hardware per-fragment depth clamping
// (`unclipped_depth: true`). Per-vertex near clamping warps giant triangles like
// the Baseplate so their interpolated z exceeds 1.0 and gets far-clipped.
override SHADOW_DEPTH_CLAMP: bool = false;

@vertex
fn vs_terrain_shadow(v: TerrainIn) -> TerrainShadowOut {
    var o: TerrainShadowOut;
    o.clip = sunp.vp * vec4<f32>(grass_position_from(v, false, sunp.centre.xyz) - sunp.centre.xyz, 1.0);
    if (!SHADOW_DEPTH_CLAMP) {
        o.clip.z = max(o.clip.z, 0.0);
    }
    return o;
}

// ------------------------------------------------------------- shadows

// One cascade of the sun's shadow (sun_shadow.rs): depth along the light,
// casters nearer the sun than the cascade's box flattened onto its near
// plane (Studio's Pass_CastShadowsPancaked).

struct ShadowOut {
    @builtin(position) clip: vec4<f32>,
};

struct ShadowCutoutOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) alpha: f32,
};

// Whether an instance stays out of the sun's shadow: CastShadow false
// (render.rs NO_SHADOW_BIT), or part alpha below SHADOW_CASTER_MIN_ALPHA.
fn no_sun_cast(v: PartIn) -> bool {
    return ((u32(v.extra.y + 0.5) >> 19u) & 1u) == 1u || v.color.a < SHADOW_CASTER_MIN_ALPHA;
}

@vertex
fn vs_shadow(v: PartIn) -> ShadowOut {
    var o: ShadowOut;
    o.clip = sunp.vp * vec4<f32>(part_rel(v, sunp.centre.xyz), 1.0);
    if (!SHADOW_DEPTH_CLAMP) {
        o.clip.z = max(o.clip.z, 0.0);
    }
    // Not a caster: outside the clip box, so the part casts nothing.
    if (no_sun_cast(v)) {
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

@vertex
fn vs_shadow_cutout(v: PartIn) -> ShadowCutoutOut {
    var o: ShadowCutoutOut;
    o.clip = sunp.vp * vec4<f32>(part_rel(v, sunp.centre.xyz), 1.0);
    if (!SHADOW_DEPTH_CLAMP) {
        o.clip.z = max(o.clip.z, 0.0);
    }
    o.uv = v.uv * v.uvt.xy + select(v.uvt.zw, vec2<f32>(0.0), v.uvt.w < 0.0);
    o.alpha = select(1.0, -v.vcol.a - 1.0, v.vcol.a < -0.5) * v.color.a;
    if (((u32(v.extra.y + 0.5) >> 19u) & 1u) == 1u) {
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

@fragment
fn fs_shadow_cutout(i: ShadowCutoutOut) {
    // Discard where texture alpha * part alpha < SHADOW_CASTER_MIN_ALPHA.
    if (textureSample(shadow_tex, shadow_tex_sampler, i.uv).a * i.alpha < SHADOW_CASTER_MIN_ALPHA) {
        discard;
    }
}

// ---------------------------------------------------------------- lines

struct LineIn {
    @location(0) pos: vec3<f32>,
    @location(1) color: vec4<f32>,
};

struct LineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) world: vec3<f32>,
};

@vertex
fn vs_line(v: LineIn) -> LineOut {
    var o: LineOut;
    o.clip = g.view_proj * vec4<f32>(v.pos - g.cam_pos.xyz, 1.0);
    o.color = v.color;
    o.world = v.pos;
    return o;
}

struct LineFrag {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

// Flags in the vertex alpha (viewport.rs): a ≥ 2 = no distance fade (a
// WireframeHandleAdornment), a ≥ 4 = always on top (drawn at the nearest
// depth, reverse-Z 1.0).
@fragment
fn fs_line(in: LineOut) -> LineFrag {
    var o: LineFrag;
    var a = in.color.a;
    o.depth = in.clip.z;
    var fade = 1.0;
    if (a >= 3.5) {
        a = a - 4.0;
        o.depth = 1.0;
    } else if (a >= 1.5) {
        a = a - 2.0;
    } else {
        let d = length(in.world - g.cam_pos.xyz);
        fade = 1.0 - clamp((d - 80.0) / 260.0, 0.0, 1.0);
    }
    o.color = vec4<f32>(scene_enc(sq(in.color.rgb)), a * fade);
    return o;
}

struct WireOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_part_wireframe(v: PartIn) -> WireOut {
    var o: WireOut;
    let rel = part_rel(v, g.cam_pos.xyz);
    o.clip = g.view_proj * vec4<f32>(rel, 1.0);
    o.clip.z = o.clip.z * (1.0 + v.size.w);
    var col = v.color;
    if (v.vcol.a > 0.5) {
        col = vec4<f32>(sq(v.vcol.rgb), v.color.a);
    } else if (v.vcol.a < -0.5) {
        col = vec4<f32>(col.rgb * sq(v.vcol.rgb), v.color.a * (-v.vcol.a - 1.0));
    }
    o.color = col;
    return o;
}

@vertex
fn vs_terrain_wireframe(v: TerrainIn) -> WireOut {
    var o: WireOut;
    o.clip = g.view_proj * vec4<f32>(v.pos - g.cam_pos.xyz, 1.0);
    let col = tp.p[v.palette.x * 4u + 3u].rgb;
    o.color = vec4<f32>(sq(col), 1.0);
    return o;
}

@fragment
fn fs_wireframe(in: WireOut) -> @location(0) vec4<f32> {
    if (in.color.a <= 0.001) {
        discard;
    }
    return vec4<f32>(scene_enc(in.color.rgb), clamp(in.color.a, 0.2, 1.0));
}

// ------------------------------------------------------- final image

@group(1) @binding(0) var hdr_tex: texture_2d<f32>;
@group(1) @binding(1) var hdr_sampler: sampler;

struct PostOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_post(@builtin(vertex_index) i: u32) -> PostOut {
    let x = f32(i32(i & 1u) * 4 - 1);
    let y = f32(i32(i >> 1u) * 4 - 1);
    var o: PostOut;
    o.pos = vec4<f32>(x, y, 0.0, 1.0);
    o.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
    return o;
}

// Studio DownSampleGjoelLinearFS -> DownSampleGjoelMipFS -> UpSampleTentFS.
// CPU size/resolution level selection: Studio.
@group(1) @binding(2) var bloom_tex: texture_2d<f32>;

fn bloom_source(hdr: vec3<f32>) -> vec3<f32> {
    // Studio's encoded scene target clamps sqrt(linear * 0.25) to
    // [0, 1] (DefaultUnifiedNeonFS.1); bloom decodes it as 4 * rgb².
    // Our floating-point scene target needs the equivalent range limit.
    let c = clamp(hdr, vec3<f32>(0.0), vec3<f32>(4.0));
    let m = max(c.r, max(c.g, c.b));
    if (m <= g.bloom.x) {
        return vec3<f32>(0.0);
    }
    // DownSampleGjoelLinearFS retains the linear channel ratios when
    // extracting the amount over threshold; taking another square root
    // here washed the recovered Neon emission toward white.
    return (c / (m + 0.001)) * (m - g.bloom.x);
}

// Filter the encoded scene, then decode, as Studio's UNORM scene target does.
fn bloom_scene_sample(uv: vec2<f32>) -> vec3<f32> {
    let dim = vec2<i32>(textureDimensions(hdr_tex));
    let p = uv * vec2<f32>(dim) - vec2<f32>(0.5);
    let base = vec2<i32>(floor(p));
    let f = fract(p);
    var taps: array<vec3<f32>,4>;
    for(var i=0;i<4;i++) {
        let q = clamp(base+vec2<i32>(i&1,i>>1),vec2<i32>(0),dim-vec2<i32>(1));
        taps[i] = sqrt(clamp(textureLoad(hdr_tex,q,0).rgb*g.params.y*0.25,vec3<f32>(0.0),vec3<f32>(1.0)));
    }
    let encoded = mix(mix(taps[0],taps[1],f.x),mix(taps[2],taps[3],f.x),f.y);
    return 4.0*encoded*encoded;
}

// DownSampleGjoel8UVVS + DownSampleGjoelLinearFS: nine bilinear
// samples are decoded and averaged BEFORE thresholding. The source is the
// encoded pre-tone scene (4 * rgb²), represented here directly as linear HDR.
@fragment
fn fs_bloom_bright(in: PostOut) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(hdr_tex));
    let offsets = array<vec2<f32>, 9>(
        vec2<f32>(0.0), vec2<f32>(0.75, 0.0), vec2<f32>(-0.75, 0.0),
        vec2<f32>(0.0, 0.75), vec2<f32>(0.0, -0.75),
        vec2<f32>(0.70512277, 0.70512277), vec2<f32>(-0.70512277, -0.70512277),
        vec2<f32>(0.70512277, -0.70512277), vec2<f32>(-0.70512277, 0.70512277));
    var scene = vec3<f32>(0.0);
    for (var k = 0; k < 9; k++) {
        // (offsets in the half-resolution target's texels: CB1[0].zw)
        let uv = clamp(in.uv + offsets[k] * texel * 2.0, texel * 0.5, vec2<f32>(1.0) - texel * 0.5);
        scene += bloom_scene_sample(uv);
    }
    return vec4<f32>(bloom_source(scene / 9.0), 1.0);
}

// Linear pyramid levels use the same nine-tap pattern without decode or threshold.
// Every pyramid pass offsets its taps in its render TARGET's texels
// (CB1[0].zw is the target's 1/size: DownSampleGjoel8UVVS ±0.75, UpSampleTentFS
// ±2), i.e. ±1.5 source texels down and ±1 source texel up. Read as source
// texels the glow came out twice as wide per level; in the target's it matches
// Studio's capture of corpus/bloom.rbxlx (863x675) within 3 levels at every
// distance (4-stud ball +12 px: 73 vs 71, +16: 33 vs 32).

@fragment fn fs_bloom_down(in: PostOut) -> @location(0) vec4<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(hdr_tex));
    var c = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0).rgb;
    if (TERRAIN_CAPTURE_ID) { return vec4<f32>(c, 1.0); }
    let offsets = array<vec2<f32>,8>(vec2<f32>(0.75,0.0),vec2<f32>(-0.75,0.0),vec2<f32>(0.0,0.75),vec2<f32>(0.0,-0.75),vec2<f32>(0.70512277),vec2<f32>(-0.70512277),vec2<f32>(0.70512277,-0.70512277),vec2<f32>(-0.70512277,0.70512277));
    for(var i=0;i<8;i++){ c += textureSampleLevel(hdr_tex,hdr_sampler,clamp(in.uv+offsets[i]*t*2.0,t*0.5,vec2<f32>(1.0)-t*0.5),0.0).rgb; }
    return vec4<f32>(c/9.0,1.0);
}
@fragment fn fs_bloom_up(in: PostOut) -> @location(0) vec4<f32> {
    let full = vec2<f32>(textureDimensions(bloom_tex));
    let dim = vec2<f32>(textureDimensions(hdr_tex));
    let lod = min(5.999,3.0+max(-1.0,log2(sqrt(full.x*full.y/2073600.0))+max(0.0,log2(g.bloom.y/7.0))));
    let level = round(log2(full.x/dim.x));
    let weight = select(1.0,fract(lod),level >= floor(lod)-0.1);
    let t = 1.0 / dim;
    var c = vec3<f32>(0.0);
    for(var y=-1;y<=1;y++){for(var x=-1;x<=1;x++){
        let w = select(1.0,2.0,x==0)*select(1.0,2.0,y==0);
        let uv = clamp(in.uv+vec2<f32>(f32(x),f32(y))*t,0.5/dim,vec2<f32>(1.0)-0.5/dim);
        c += textureSampleLevel(hdr_tex,hdr_sampler,uv,0.0).rgb*w;
    }}
    return vec4<f32>(c*(weight/16.0),1.0);
}

// Studio BokehFarCoCFS: 45 taps on four rings, radius 0.014 *
// intensity * CoC squared, aspect corrected; reject foreground taps.
const DOF_DISK: array<vec2<f32>, 45> = array<vec2<f32>, 45>(
vec2<f32>(0.22490672767162322998046875, 0.16340430080890655517578125),
    vec2<f32>(-0.085906721651554107666015625, 0.2643937170505523681640625),
    vec2<f32>(-0.27799999713897705078125, 3.4044057403885696227487100973264e-17),
    vec2<f32>(-0.085906721651554107666015625, -0.2643937170505523681640625),
    vec2<f32>(0.22490672767162322998046875, -0.16340430080890655517578125),
    vec2<f32>(0.540000021457672119140625, 0.0),
    vec2<f32>(0.436869204044342041015625, 0.3174040615558624267578125),
    vec2<f32>(0.16686917841434478759765625, 0.5135705471038818359375),
    vec2<f32>(-0.16686917841434478759765625, 0.5135705471038818359375),
    vec2<f32>(-0.436869204044342041015625, 0.3174040615558624267578125),
    vec2<f32>(-0.540000021457672119140625, 6.6128748929759884316731399778178e-17),
    vec2<f32>(-0.436869204044342041015625, -0.3174040615558624267578125),
    vec2<f32>(-0.16686917841434478759765625, -0.5135705471038818359375),
    vec2<f32>(0.16686917841434478759765625, -0.5135705471038818359375),
    vec2<f32>(0.436869204044342041015625, -0.3174040615558624267578125),
    vec2<f32>(0.7651021480560302734375, 0.18858073651790618896484375),
    vec2<f32>(0.58982646465301513671875, 0.522540628910064697265625),
    vec2<f32>(0.279428660869598388671875, 0.7367928028106689453125),
    vec2<f32>(-0.094982899725437164306640625, 0.78225457668304443359375),
    vec2<f32>(-0.4476350247859954833984375, 0.64851129055023193359375),
    vec2<f32>(-0.6977393627166748046875, 0.3662018477916717529296875),
    vec2<f32>(-0.78799998760223388671875, 4.4644126152591019802973182351025e-16),
    vec2<f32>(-0.6977393627166748046875, -0.3662018477916717529296875),
    vec2<f32>(-0.4476350247859954833984375, -0.64851129055023193359375),
    vec2<f32>(-0.094982899725437164306640625, -0.78225457668304443359375),
    vec2<f32>(0.279428660869598388671875, -0.7367928028106689453125),
    vec2<f32>(0.58982646465301513671875, -0.522540628910064697265625),
    vec2<f32>(0.7651021480560302734375, -0.18858073651790618896484375),
    vec2<f32>(1.0, 0.0),
    vec2<f32>(0.93247222900390625, 0.3612416684627532958984375),
    vec2<f32>(0.73900890350341796875, 0.673695623874664306640625),
    vec2<f32>(0.4457383453845977783203125, 0.8951632976531982421875),
    vec2<f32>(0.09226836264133453369140625, 0.995734155178070068359375),
    vec2<f32>(-0.273662984371185302734375, 0.961825668811798095703125),
    vec2<f32>(-0.602634608745574951171875, 0.798017203807830810546875),
    vec2<f32>(-0.850217163562774658203125, 0.52643215656280517578125),
    vec2<f32>(-0.9829730987548828125, 0.18374951183795928955078125),
    vec2<f32>(-0.9829730987548828125, -0.18374951183795928955078125),
    vec2<f32>(-0.850217163562774658203125, -0.52643215656280517578125),
    vec2<f32>(-0.602634608745574951171875, -0.798017203807830810546875),
    vec2<f32>(-0.273662984371185302734375, -0.961825668811798095703125),
    vec2<f32>(0.09226836264133453369140625, -0.995734155178070068359375),
    vec2<f32>(0.4457383453845977783203125, -0.8951632976531982421875),
    vec2<f32>(0.73900890350341796875, -0.673695623874664306640625),
    vec2<f32>(0.93247222900390625, -0.3612416684627532958984375));
const DOF_CHEAP_DISK: array<vec2<f32>, 27> = array<vec2<f32>, 27>(
    vec2<f32>(0.5400000215, 0),
    vec2<f32>(0.436869204, 0.3174040616),
    vec2<f32>(0.1668691784, 0.5135705471),
    vec2<f32>(-0.1668691784, 0.5135705471),
    vec2<f32>(-0.436869204, 0.3174040616),
    vec2<f32>(-0.5400000215, 6.612874893e-17),
    vec2<f32>(-0.436869204, -0.3174040616),
    vec2<f32>(-0.1668691784, -0.5135705471),
    vec2<f32>(0.1668691784, -0.5135705471),
    vec2<f32>(0.436869204, -0.3174040616),
    vec2<f32>(1, 0),
    vec2<f32>(0.932472229, 0.3612416685),
    vec2<f32>(0.7390089035, 0.6736956239),
    vec2<f32>(0.4457383454, 0.8951632977),
    vec2<f32>(0.09226836264, 0.9957341552),
    vec2<f32>(-0.2736629844, 0.9618256688),
    vec2<f32>(-0.6026346087, 0.7980172038),
    vec2<f32>(-0.8502171636, 0.5264321566),
    vec2<f32>(-0.9829730988, 0.1837495118),
    vec2<f32>(-0.9829730988, -0.1837495118),
    vec2<f32>(-0.8502171636, -0.5264321566),
    vec2<f32>(-0.6026346087, -0.7980172038),
    vec2<f32>(-0.2736629844, -0.9618256688),
    vec2<f32>(0.09226836264, -0.9957341552),
    vec2<f32>(0.4457383454, -0.8951632977),
    vec2<f32>(0.7390089035, -0.6736956239),
    vec2<f32>(0.932472229, -0.3612416685)
);
fn dof_coc(uv: vec2<f32>) -> f32 {
    let d = fx_distance(uv);
    let far = clamp((d - g.dof.x - g.dof.y - 0.5) / d, 0.0, 1.0);
    let near = clamp((g.dof.x - g.dof.y + 0.5 - d) / d, 0.0, 1.0);
    // Preserve which side of focus produced the CoC through the half-size pass.
    // BokehFarCoCFS uses its far radius parameter, independently of near.
    return select(select(0.0, far, g.dof.w > 0.0), -near, near > 0.0 && g.dof.z > 0.0);
}
@fragment fn fs_dof_h(in: PostOut) -> @location(0) vec4<f32> {
    // DOFFullscreenFarFieldCoCFS decodes scene RGB squared times exposure.
    // The renderer stores that radiance directly in its floating-point target.
    let c = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0).rgb;
    return vec4<f32>(c, dof_coc(in.uv));
}
// Native CPU writer Studio: reduction footprint
// is the fraction removed along each axis, normalized by full viewport width.
fn near_reduction_params() -> vec2<f32> {
    let full = vec2<f32>(textureDimensions(fx_depth_ms));
    let quarter = max(floor((full + (full % 2.0)) / 4.0), vec2<f32>(1.0));
    return vec2<f32>(2.0 * (full.x - quarter.x), full.x - quarter.y) / full.x;
}
// The shared far prepare stores squared color. Undo it at texel centers
// before linear filtering, then square the filtered color as native H4 does.
fn near_color(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(hdr_tex));
    let p = uv * vec2<f32>(size) - 0.5;
    let b = vec2<i32>(floor(p)); let f = fract(p);
    let hi = size - vec2<i32>(1);
    let a = sqrt(max(textureLoad(hdr_tex,clamp(b,vec2<i32>(0),hi),0).rgb,vec3<f32>(0)));
    let c = sqrt(max(textureLoad(hdr_tex,clamp(b+vec2<i32>(1,0),vec2<i32>(0),hi),0).rgb,vec3<f32>(0)));
    let d = sqrt(max(textureLoad(hdr_tex,clamp(b+vec2<i32>(0,1),vec2<i32>(0),hi),0).rgb,vec3<f32>(0)));
    let e = sqrt(max(textureLoad(hdr_tex,clamp(b+vec2<i32>(1,1),vec2<i32>(0),hi),0).rgb,vec3<f32>(0)));
    return mix(mix(a,c,f.x),mix(d,e,f.x),f.y);
}
@fragment fn fs_near_h(in: PostOut) -> @location(0) vec4<f32> {
    let full = vec2<f32>(textureDimensions(fx_depth_ms));
    let quarter_width = max(floor((full.x + (full.x % 2.0)) / 4.0), 1.0);
    let dx = near_reduction_params().x / quarter_width;
    let uv_max = vec2<f32>(1.0) - 0.5 / vec2<f32>(quarter_width, full.y);
    var color = vec3<f32>(0.0); var coc = 0.0;
    for (var i=0; i<4; i++) {
        let uv = min(in.uv + vec2<f32>((f32(i)-1.5)*dx,0.0), uv_max);
        let c = near_color(uv);
        let d = fx_distance(uv);
        color += c*c * 0.25;
        coc = max(coc, clamp((g.dof.x-g.dof.y+0.5-d)/d,0.0,1.0));
    }
    return vec4<f32>(color,coc);
}
@fragment fn fs_near_v(in: PostOut) -> @location(0) vec4<f32> {
    let full = vec2<f32>(textureDimensions(fx_depth_ms));
    let quarter = max(floor((full + (full % 2.0)) / 4.0), vec2<f32>(1.0));
    let dy = near_reduction_params().y / quarter.y;
    let uv_max = vec2<f32>(1.0) - 0.5 / vec2<f32>(quarter.x, full.y);
    let a = textureSampleLevel(hdr_tex,hdr_sampler,min(in.uv+vec2<f32>(0.0,0.5*dy),uv_max),0.0);
    let b = textureSampleLevel(hdr_tex,hdr_sampler,min(in.uv-vec2<f32>(0.0,0.5*dy),uv_max),0.0);
    return vec4<f32>((a.rgb+b.rgb)*0.5,max(a.a,b.a));
}
@fragment fn fs_near_mask0(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(1.0,0.0) / vec2<f32>(textureDimensions(hdr_tex)) * near_reduction_params().x;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).a;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).a;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).a;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).a;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).a;
    return vec4<f32>(max(a,max(max(b,c),max(d,e))));
}
@fragment fn fs_near_mask1(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(0.0,1.0) / vec2<f32>(textureDimensions(hdr_tex)) * near_reduction_params().y;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(max(a,max(max(b,c),max(d,e))));
}
@fragment fn fs_near_mask2(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(1.0,0.0) / vec2<f32>(textureDimensions(hdr_tex)) * g.dof.z;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(max(a,max(max(b,c),max(d,e))));
}
@fragment fn fs_near_mask3(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(0.0,1.0) / vec2<f32>(textureDimensions(hdr_tex)) * g.dof.z;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(max(a,max(max(b,c),max(d,e))));
}
@fragment fn fs_near_mask4(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(1.0,0.0) / vec2<f32>(textureDimensions(hdr_tex)) * g.dof.z;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(min(a,min(max(b,c),min(d,e))));
}
@fragment fn fs_near_mask5(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(0.0,1.0) / vec2<f32>(textureDimensions(hdr_tex)) * g.dof.z;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(min(a,min(max(b,c),min(d,e))));
}
// Executed native event700 (completion-shader-700.spv). Keep the second
// predicate's color red channel: this is the actual register value flow.
@fragment fn fs_near_edge(in: PostOut) -> @location(0) vec4<f32> {
    let step = 1.0 / vec2<f32>(textureDimensions(hdr_tex));
    let center = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0);
    let threshold = textureSampleLevel(bloom_tex,hdr_sampler,in.uv,0.0).r * 1.05;
    let offsets = array<vec2<f32>,4>(vec2<f32>(-1.0,-1.0),vec2<f32>(1.0,-1.0),vec2<f32>(-1.0,1.0),vec2<f32>(1.0,1.0));
    var sum = center.rgb; var count = 1.0;
    for (var i=0;i<4;i++) {
        let uv = in.uv + offsets[i]*step;
        let color = textureSampleLevel(hdr_tex,hdr_sampler,uv,0.0).rgb;
        let mask = textureSampleLevel(bloom_tex,hdr_sampler,uv,0.0).r;
        if (threshold >= select(mask,color.r,i==1)) { sum += color; count += 1.0; }
    }
    return vec4<f32>(sum/count,center.a);
}
@fragment fn fs_near_bokeh(in: PostOut) -> @location(0) vec4<f32> {
    let center = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0);
    let size = vec2<f32>(textureDimensions(hdr_tex));
    let mask = textureSampleLevel(bloom_tex,hdr_sampler,in.uv,0.0).r;
    let radius = mask*mask*g.dof.z;
    let scale = vec2<f32>(size.y/size.x,1.0)*0.014;
    var sum = center; var weight = mask*mask;
    for (var i=0; i<45; i++) {
        let uv = in.uv + DOF_DISK[i]*radius*scale;
        let t = textureSampleLevel(hdr_tex,hdr_sampler,uv,0.0);
        if (all(uv>=vec2<f32>(0.0)) && all(uv<=vec2<f32>(1.0))) {sum += t*t.a; weight += t.a;}
    }
    return sum*clamp(1.0/(weight+0.001),0.0,1.0);
}
@fragment fn fs_near_tent(in: PostOut) -> @location(0) vec4<f32> {
    let step = 0.5/vec2<f32>(textureDimensions(hdr_tex));
    return (textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0)+textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0)+textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step*vec2<f32>(1.0,-1.0),0.0)+textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step*vec2<f32>(-1.0,1.0),0.0))*0.25;
}
// Studio picks each side's DoF path by its intensity (Windows 0.744: far
// Studio reads, near Studio reads; checks/dof-intensity):
// below 0.22 the full-resolution CheapBokehFS pass Studio,
// radius 1.4 × intensity, weight CoC²; from 0.22 the reduced
// chain, radius = intensity, resolve weight (1.5 CoC)² (DOFResolveFar/NearFS).
const DOF_CHEAP_BELOW: f32 = 0.22;
fn dof_radius(coc: f32, intensity: f32) -> f32 {
    return coc * coc * intensity * select(1.0, 1.4, intensity < DOF_CHEAP_BELOW);
}
fn dof_weight(coc: f32, intensity: f32) -> f32 {
    let a = select(min(coc * 1.5, 1.0), coc, intensity < DOF_CHEAP_BELOW);
    return select(0.0, a * a, intensity > 0.0 && coc > 0.0);
}
@fragment fn fs_dof_v(in: PostOut) -> @location(0) vec4<f32> {
    let center = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0);
    // Near pixels (negative CoC) take this pass only on the cheap path; the
    // near chain (fs_near_*, fs_post) covers NearIntensity from 0.22.
    let near = center.a < 0.0 && g.dof.z > 0.0 && g.dof.z < DOF_CHEAP_BELOW;
    let side = select(1.0, -1.0, near);
    let c = max(center.a * side, 0.0);
    let coc2 = c * c;
    let size = vec2<f32>(textureDimensions(hdr_tex));
    let scale = vec2<f32>(size.y / size.x, 1.0) * 0.014;
    let intensity = select(g.dof.w, g.dof.z, near);
    let radius = dof_radius(c, intensity);
    var sum = center * coc2;
    var weight = coc2;
    for (var i = 0; i < 27; i++) {
        let offset = DOF_CHEAP_DISK[i] * radius;
        let uv = in.uv + offset * scale;
        let tap = textureSampleLevel(hdr_tex, hdr_sampler, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
        let coc = max(tap.a * side, 0.0);
        if (all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0))) {
            sum += tap*coc;
            weight += coc;
        }
    }
    let blurred = sum * clamp(1.0 / (weight + 0.001), 0.0, 1.0);
    // The far chain blends in its resolve (fs_post): hand it the bokeh.
    if (!near && intensity >= DOF_CHEAP_BELOW) {
        return vec4<f32>(select(center.rgb, blurred.rgb, c > 0.0), center.a);
    }
    // CheapBokehFS: mix(center*(1+a), blurred*a, a) = mix(center, blurred, a*a).
    return vec4<f32>(mix(center.rgb, blurred.rgb, dof_weight(c, intensity)), center.a);
}

// Studio's BlurEffect (Blur7FS.0.glsl,
// ImageProcessBlurFXCompositionLinearFS.0.glsl): 1/4-res downsample + separable
// 7-pair bilinear Gaussian blur with sigma = clamp(Size * 0.125, 0, 7).
@fragment
fn fs_blur_down(in: PostOut) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(hdr_tex));
    let cap = vec3<f32>(4.0 / max(g.params.y, 1e-4));
    let o = texel;
    let c0 = min(textureSampleLevel(hdr_tex, hdr_sampler, clamp(in.uv + vec2<f32>(-o.x, -o.y), texel * 0.5, vec2<f32>(1.0) - texel * 0.5), 0.0).rgb, cap);
    let c1 = min(textureSampleLevel(hdr_tex, hdr_sampler, clamp(in.uv + vec2<f32>( o.x, -o.y), texel * 0.5, vec2<f32>(1.0) - texel * 0.5), 0.0).rgb, cap);
    let c2 = min(textureSampleLevel(hdr_tex, hdr_sampler, clamp(in.uv + vec2<f32>(-o.x,  o.y), texel * 0.5, vec2<f32>(1.0) - texel * 0.5), 0.0).rgb, cap);
    let c3 = min(textureSampleLevel(hdr_tex, hdr_sampler, clamp(in.uv + vec2<f32>( o.x,  o.y), texel * 0.5, vec2<f32>(1.0) - texel * 0.5), 0.0).rgb, cap);
    return vec4<f32>((c0 + c1 + c2 + c3) * 0.25, 1.0);
}

fn blur_gaussian_1d(uv: vec2<f32>, axis: vec2<f32>) -> vec4<f32> {
    let dim = vec2<f32>(textureDimensions(hdr_tex));
    let texel = 1.0 / dim;
    let step = axis * texel;
    let uv_min = texel * 0.5;
    let uv_max = vec2<f32>(1.0) - uv_min;
    let sigma = max(clamp(g.sky_rot.y * 0.125, 0.0, 7.0), 0.25);
    let denom = 2.0 * sigma * sigma;
    var acc = textureSampleLevel(hdr_tex, hdr_sampler, clamp(uv, uv_min, uv_max), 0.0).rgb;
    var wsum = 1.0;
    for (var k = 0; k < 7; k++) {
        let a = f32(2 * k + 1);
        let b = a + 1.0;
        let wb = exp(-(b * b) / denom);
        let w = exp(-(a * a) / denom) + wb;
        let off = step * (a + wb / max(w, 1e-8));
        let p = textureSampleLevel(hdr_tex, hdr_sampler, clamp(uv + off, uv_min, uv_max), 0.0).rgb;
        let m = textureSampleLevel(hdr_tex, hdr_sampler, clamp(uv - off, uv_min, uv_max), 0.0).rgb;
        acc += (p + m) * w;
        wsum += 2.0 * w;
    }
    return vec4<f32>(acc / wsum, 1.0);
}

@fragment
fn fs_blur_h(in: PostOut) -> @location(0) vec4<f32> {
    return blur_gaussian_1d(in.uv, vec2<f32>(1.0, 0.0));
}

@fragment
fn fs_blur_v(in: PostOut) -> @location(0) vec4<f32> {
    return blur_gaussian_1d(in.uv, vec2<f32>(0.0, 1.0));
}

@group(2) @binding(0) var fx_depth_ms: texture_depth_multisampled_2d;
@group(2) @binding(1) var fx_unused: texture_2d<f32>;
@group(2) @binding(2) var fx_blur: texture_2d<f32>;
fn fx_depth(uv: vec2<f32>) -> f32 {
    let size = vec2<i32>(textureDimensions(fx_depth_ms));
    let p = clamp(vec2<i32>(uv * vec2<f32>(size)), vec2<i32>(0), size - vec2<i32>(1));
    return textureLoad(fx_depth_ms, p, 0);
}
fn fx_distance(uv: vec2<f32>) -> f32 {
    let z = g.ssao.z / max(fx_depth(uv), 1e-8);
    let ray = vec2<f32>((uv.x * 2.0 - 1.0) / (2.0 * g.ssao.x), (1.0 - uv.y * 2.0) / (2.0 * g.ssao.y));
    return min(z * sqrt(1.0 + dot(ray, ray)), 500.0);
}

// This slot also serves unfilterable SSAO textures; explicitly bilinear-filter near RGBA.
fn post_near(uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(fx_unused));
    let p = uv * vec2<f32>(size) - 0.5;
    let b = vec2<i32>(floor(p)); let f = fract(p);
    let hi = size - vec2<i32>(1);
    return mix(mix(textureLoad(fx_unused, clamp(b, vec2<i32>(0), hi), 0),
                   textureLoad(fx_unused, clamp(b + vec2<i32>(1,0), vec2<i32>(0), hi), 0), f.x),
               mix(textureLoad(fx_unused, clamp(b + vec2<i32>(0,1), vec2<i32>(0), hi), 0),
                   textureLoad(fx_unused, clamp(b + vec2<i32>(1,1), vec2<i32>(0), hi), 0), f.x), f.y);
}

fn post_blur(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(fx_blur));
    let p = uv * vec2<f32>(size) - 0.5;
    let b = vec2<i32>(floor(p)); let f = fract(p);
    let hi = size - vec2<i32>(1);
    return mix(mix(textureLoad(fx_blur, clamp(b, vec2<i32>(0), hi), 0).rgb,
                   textureLoad(fx_blur, clamp(b + vec2<i32>(1,0), vec2<i32>(0), hi), 0).rgb, f.x),
               mix(textureLoad(fx_blur, clamp(b + vec2<i32>(0,1), vec2<i32>(0), hi), 0).rgb,
                   textureLoad(fx_blur, clamp(b + vec2<i32>(1,1), vec2<i32>(0), hi), 0).rgb, f.x), f.y);
}

@fragment
fn fs_post(in: PostOut) -> @location(0) vec4<f32> {
    var c = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0).rgb;
    if (TERRAIN_CAPTURE_ID) { return vec4<f32>(c, 1.0); }
    // Native DoF resolves linear radiance before ImageProcessFXCompositionLinearFS.
    if (g.dof.z > 0.0 || g.dof.w > 0.0) {
        let distance = fx_distance(in.uv);
        let far_coc = clamp((distance - (g.dof.x + g.dof.y + 0.5)) / distance, 0.0, 1.0);
        let near_coc = clamp(((g.dof.x - g.dof.y + 0.5) - distance) / distance, 0.0, 1.0);
        // Native stages: full-resolution far resolve (and the cheap near
        // pass, fs_dof_v), then the near chain's coverage over it.
        let scene = c;
        if (g.dof.w > 0.0 || g.dof.z < DOF_CHEAP_BELOW) {
            c = max(textureSampleLevel(surface_tex, hdr_sampler, in.uv, 0.0).rgb, vec3<f32>(0.0));
        }
        if (g.dof.w >= DOF_CHEAP_BELOW && far_coc > 0.0) {
            // DOFResolveFarFS: a 9-tap tent of the bokeh, 2 half-resolution
            // texels (4 px) apart, over the scene by (1.5 CoC)².
            let step = vec2<f32>(4.0) / vec2<f32>(textureDimensions(surface_tex));
            var tent = vec3<f32>(0.0);
            for (var y = -1; y <= 1; y++) {
                for (var x = -1; x <= 1; x++) {
                    let w = select(1.0, 2.0, x == 0) * select(1.0, 2.0, y == 0);
                    let uv = clamp(in.uv + vec2<f32>(f32(x), f32(y)) * step, vec2<f32>(0.0), vec2<f32>(1.0));
                    tent += max(textureSampleLevel(surface_tex, hdr_sampler, uv, 0.0).rgb, vec3<f32>(0.0)) * w * 0.0625;
                }
            }
            c = mix(scene, tent, dof_weight(far_coc, g.dof.w));
        }
        if (g.dof.z >= DOF_CHEAP_BELOW) {
            // Native resolve (event748): tent-filter RGBA, then max the
            // filtered coverage with current near CoC before squaring weight.
            let step = vec2<f32>(4.0) / vec2<f32>(textureDimensions(hdr_tex));
            var blurred = vec4<f32>(0.0);
            for (var y = -1; y <= 1; y++) {
                for (var x = -1; x <= 1; x++) {
                    let weight = select(1.0, 2.0, x == 0) * select(1.0, 2.0, y == 0);
                    blurred += post_near(in.uv + vec2<f32>(f32(x), f32(y)) * step) * weight * 0.0625;
                }
            }
            let amount = min(max(blurred.a, near_coc) * 1.5, 1.0);
            c = mix(c, blurred.rgb, amount * amount);
        }
    }

    // ImageProcessFXCompositionLinearFS reads the scene from Studio's
    // R10G10B10A2_UNORM target (Laser Tag capture: 6014) as 4 e², with e =
    // sqrt(L × 0.25 × exposure) stored clamped to 1: the composited scene
    // never exceeds 4 / exposure (bloom_scene_sample applies the same).
    c = min(c, vec3<f32>(4.0 / max(g.params.y, 1e-4)));
    // ImageProcessFXCompositionLinearFS / ImageProcessBlurFXCompositionLinearFS:
    // add bloom to the resolved scene, blend 1/4-res BlurEffect (
    // weight = clamp(Size / 12, 0, 1)), then apply tone curve and colour correction.
    c += textureSampleLevel(bloom_tex, hdr_sampler, in.uv, 0.0).rgb * g.cc_tint.w / max(g.params.y, 1e-3);
    if (g.sky_rot.y > 0.0) {
        let blur_weight = clamp(g.sky_rot.y * (1.0 / 12.0), 0.0, 1.0);
        c = mix(c, post_blur(in.uv), blur_weight);
    }
    c = tonemap(c * g.params.y);

    // ColorCorrectionEffect (display space).
    if (g.cc.w > 0.5) {
        c = c + vec3<f32>(g.cc.x);
        c = (c - vec3<f32>(0.5)) * (1.0 + g.cc.y) + vec3<f32>(0.5);
        let luma = dot(c, vec3<f32>(0.299, 0.587, 0.114));
        c = mix(vec3<f32>(luma), c, 1.0 + g.cc.z);
        c = c * g.cc_tint.rgb;
    }
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

// ------------------------------------------------------------------ SSAO
// Studio's screen-space ambient occlusion (SSAODepthDownFS, SSAOFS,
// SSAOBlurX/YFS, SSAOCompositFS; Studio measurements "Environment light and
// AO"), at half resolution; the result multiplies the HDR scene
// (SSAOApply). g.ssao: x, y half the projection diagonal, z near plane,
// w on.
@group(1) @binding(0) var ssao_depth_ms: texture_depth_multisampled_2d;
@group(1) @binding(1) var ssao_in: texture_2d<f32>;
@group(1) @binding(2) var ssao_scene: texture_2d<f32>;

/// AO depth from the reverse-Z depth buffer: view depth × 0.002 (sky 1).
fn ssao_lin(d: f32) -> f32 {
    if (d <= 0.0) {
        return 1.0;
    }
    return min(g.ssao.z / d * SSAO_DEPTH_SCALE, SSAO_DEPTH_MAX);
}

fn ssao_load(uv: vec2<f32>) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(ssao_in));
    let p = clamp(vec2<i32>(uv * vec2<f32>(dims)), vec2<i32>(0), dims - vec2<i32>(1));
    return textureLoad(ssao_in, p, 0);
}

struct SsaoDownOut {
    @location(0) depth: vec4<f32>,
    @location(1) scene: vec4<f32>,
};

// Full → half resolution: the nearest depth of each 2×2, plus the half-res
// encoded scene target (Studio event 358 RGBA8_UNORM, hardware linear filter).
@fragment
fn fs_ssao_down(in: PostOut) -> SsaoDownOut {
    let dims = vec2<i32>(textureDimensions(ssao_depth_ms)) - vec2<i32>(1);
    let p = vec2<i32>(in.pos.xy) * 2;
    var m = 1.0;
    for (var j = 0; j < 2; j++) {
        for (var i = 0; i < 2; i++) {
            m = min(m, ssao_lin(textureLoad(ssao_depth_ms, min(p + vec2<i32>(i, j), dims), 0)));
        }
    }
    var out: SsaoDownOut;
    out.depth = vec4<f32>(m, 0.0, 0.0, 1.0);
    out.scene = vec4<f32>(textureSampleLevel(ssao_scene, sky_sampler, in.uv, 0.0).rgb, 1.0);
    return out;
}

// Bound native draw390: view-space hemisphere visibility, four directions
// and seven radial samples, not a depth-only paired kernel.
fn ssao_point(uv: vec2<f32>) -> vec3<f32> {
    let d = ssao_load(uv).x / SSAO_DEPTH_SCALE;
    return vec3<f32>((uv.x - 0.5) * d / g.ssao.x,
        (0.5 - uv.y) * d / g.ssao.y, -d);
}
@fragment
fn fs_ssao(in: PostOut) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(ssao_in));
    let texel = 1.0 / dims;
    let d = ssao_load(in.uv).x;
    if (d > 0.99 || g.ssao.w < 0.5) { return vec4<f32>(1.0, d, 0.0, 1.0); }
    let p = ssao_point(in.uv);
    let right = ssao_point(in.uv + vec2<f32>(texel.x, 0.0)) - p;
    let left = p - ssao_point(in.uv - vec2<f32>(texel.x, 0.0));
    let down = ssao_point(in.uv + vec2<f32>(0.0, texel.y)) - p;
    let up = p - ssao_point(in.uv - vec2<f32>(0.0, texel.y));
    let dx = select(right, left, abs(left.z) < abs(right.z));
    let dy = select(down, up, abs(up.z) < abs(down.z));
    let normal = normalize(cross(dy, dx));
    let pixel = vec2<u32>(in.pos.xy);
    let jitter = fract(f32((pixel.y - pixel.x) & 3u) * 0.25)
        + fract(fract(dot(in.uv * 0.5, vec2<f32>(0.06711056, 0.00583715))) * 52.9829189) * 0.5;
    let radial = max(4.0 / max(dot(p,p), 1e-8), 21.0) * 0.125;
    var occlusion = 0.0;
    for (var direction = 0u; direction < 4u; direction += 1u) {
        let angle = (jitter - 0.25 + f32(direction)) * 1.57079632679;
        let axis = vec2<f32>(cos(angle), sin(angle)) * texel;
        for (var step = 0u; step < 7u; step += 1u) {
            let radius = max((jitter - 0.25 + f32(step)) * radial, f32(min(step + 1u, 2u)));
            let uv = clamp(in.uv + axis * radius, texel * 0.5, vec2<f32>(1.0) - texel * 0.5);
            let delta = ssao_point(uv) - p;
            let len2 = dot(delta, delta);
            let cosine = dot(normal, delta) * inverseSqrt(max(len2, 1e-8));
            occlusion += max(1.0 - len2 * 0.0625, 0.0) * select(0.0, clamp(cosine, 0.0, 1.0), cosine > 0.18);
        }
    }
    return vec4<f32>(1.0 - min(occlusion * 0.04357143119, 1.0), d, 0.0, 1.0);
}

fn ssao_blur(uv: vec2<f32>, dir: vec2<f32>) -> vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(ssao_in));
    let c = ssao_load(uv);
    let th = clamp(c.y * SSAO_BLUR_DEPTH, SSAO_BLUR_DEPTH_MIN, SSAO_BLUR_DEPTH_MAX);
    var acc = 0.0;
    var ws = 0.0;
    for (var i = -3; i <= 3; i++) {
        let fi = f32(i);
        let s = ssao_load(uv + dir * texel * fi);
        let w = exp(-fi * fi * SSAO_BLUR_K) * select(0.0, 1.0, abs(s.y - c.y) < th);
        acc += s.x * w;
        ws += w;
    }
    return vec4<f32>(acc / max(ws, 1e-6), c.y, 0.0, 1.0);
}

@fragment
fn fs_ssao_blur_x(in: PostOut) -> @location(0) vec4<f32> {
    return ssao_blur(in.uv, vec2<f32>(1.0, 0.0));
}

@fragment
fn fs_ssao_blur_y(in: PostOut) -> @location(0) vec4<f32> {
    return ssao_blur(in.uv, vec2<f32>(0.0, 1.0));
}

// The occlusion at full resolution (SSAOCompositFS): the half-resolution
// value, or where its depth isn't this pixel's, the mean of the neighbours
// 2 pixels away that match; faded out by Lighting's linear fog; multiplies
// the sqrt-encoded R10G10B10A2 scene directly (blend Zero, Src).
// Native event 498 samples the half-resolution RGBA8_UNORM encoded scene
// (written by fs_ssao_down) with a single hardware linear tap.
@fragment
fn fs_ssao_apply(in: PostOut) -> @location(0) vec4<f32> {
    if (g.ssao.w < 0.5) { return vec4<f32>(1.0); }
    let full = vec2<f32>(textureDimensions(ssao_depth_ms));
    let dims = vec2<i32>(full) - vec2<i32>(1);
    let p = clamp(vec2<i32>(in.pos.xy), vec2<i32>(0), dims);
    var raw = textureLoad(ssao_depth_ms, p, 0);
    if (all(textureDimensions(ssao_in) == vec2<u32>(full))) {
        for (var sample = 1; sample < 4; sample++) {
            raw = min(raw, textureLoad(ssao_depth_ms, p, sample));
        }
    }
    let d = ssao_lin(raw);
    let o = 2.0 / full;
    let c = ssao_load(in.uv);
    let n0 = ssao_load(in.uv + vec2<f32>(o.x, 0.0));
    let n1 = ssao_load(in.uv - vec2<f32>(o.x, 0.0));
    let n2 = ssao_load(in.uv + vec2<f32>(0.0, o.y));
    let n3 = ssao_load(in.uv - vec2<f32>(0.0, o.y));
    let k0 = select(0.0, 1.0, abs(n0.y - d) < SSAO_UPSAMPLE_DEPTH);
    let k1 = select(0.0, 1.0, abs(n1.y - d) < SSAO_UPSAMPLE_DEPTH);
    let k2 = select(0.0, 1.0, abs(n2.y - d) < SSAO_UPSAMPLE_DEPTH);
    let k3 = select(0.0, 1.0, abs(n3.y - d) < SSAO_UPSAMPLE_DEPTH);
    let m = k0 + k1 + k2 + k3;
    let s = n0.x * k0 + n1.x * k1 + n2.x * k2 + n3.x * k3;
    var ao = c.x;
    if (any(textureDimensions(ssao_in) != vec2<u32>(full)) && abs(c.y - d) * m > 0.00004) {
        ao = s / m;
    }
    if (all(textureDimensions(ssao_in) == vec2<u32>(full))) {
        // Native event498: blend linear AO with a four-texel gather mean.
        let hi = vec2<i32>(textureDimensions(ssao_in)) - 1;
        let gathered = (c.x + textureLoad(ssao_in, min(p + vec2<i32>(1,0), hi), 0).x
            + textureLoad(ssao_in, min(p + vec2<i32>(0,1), hi), 0).x
            + textureLoad(ssao_in, min(p + vec2<i32>(1,1), hi), 0).x) * 0.25;
        ao = c.x + (gathered - c.x) * 0.25;
    }
    // LinearizeDepthFS's y: Lighting's linear fog at the pixel (Params1.zw
    // = FogEnd, 1 / (FogEnd − FogStart)), the radial distance as Studio
    // estimates it.
    var y = 0.0;
    if (g.fog.z > 0.5 && raw > 0.0) {
        let uvc = in.uv - vec2<f32>(0.5);
        let dist = sqrt(dot(uvc, uvc) * 0.5 + 1.0) * (g.ssao.z / raw);
        y = fog_amount(dist);
    }
    let a = (1.0 - y) * max(ao, 0.5) + y;
    // Native draw498 operates on sqrt(scene * exposure / 4) and multiplies
    // the sqrt-encoded scene buffer directly by q.
    let encoded = textureSampleLevel(ssao_scene, sky_sampler, in.uv, 0.0).rgb;
    let visibility = max(a, 0.5);
    let q = max(vec3<f32>(visibility), visibility * (
        visibility * (visibility * (encoded * 2.0404 - 0.3324)
            + (encoded * -4.7951 + 0.6417)) + (encoded * 2.7552 + 0.6903)));
    return vec4<f32>(q, 1.0);
}


// Resolve the nearest covered sample, retaining reversed-Z for reconstruction.
@fragment
fn fs_glass_depth(in: PostOut) -> @location(0) f32 {
    let pixel = vec2<i32>(in.pos.xy);
    var z = 0.0;
    for (var i = 0; i < VIEWPORT_SAMPLES; i++) { z = max(z, textureLoad(ssao_depth_ms, pixel, i)); }
    return z;
}
