// One fragment invocation determines colour, integer identity, metric depth and
// normal visibility. IDs never pass through colour management, blending or MSAA.
struct CameraData {
    // Applied directly to scene-centred vertices; translation composed in f64.
    clip_rows: array<vec4<f32>, 4>,
    depth_offset: vec4<f32>, // d0, viewport half-width/height, grazing refusal guard
    forward: vec4<f32>,
    config: vec4<u32>, // source-colour flag, clip-plane count, perspective flag, reserved
    planes: array<vec4<f32>, 8>, // scene-relative halfspaces
    ray_center: vec4<f32>, // eye - scene_origin + d0 * unit forward
    ray_x: vec4<f32>,
    ray_y: vec4<f32>,
}
struct MaterialData { factor: vec4<f32>, settings: vec4<f32> }
@group(0) @binding(0) var<uniform> camera: CameraData;
@group(1) @binding(0) var<uniform> material: MaterialData;
@group(1) @binding(1) var albedo: texture_2d<f32>;
@group(1) @binding(2) var albedo_sampler: sampler;
struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) scene_relative: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) colour: vec4<f32>,
    @location(4) @interpolate(flat) face_id: u32,
    @location(5) @interpolate(flat) geometric_plane: vec4<f32>,
}
@vertex
fn vs_main(@location(0) relative: vec3<f32>, @location(1) normal: vec3<f32>,
           @location(2) uv: vec2<f32>, @location(3) colour: vec4<f32>,
           @location(4) face_id: u32, @location(5) geometric_plane: vec4<f32>) -> VertexOutput {
    let p = vec4<f32>(relative, 1.0);
    var out: VertexOutput;
    out.clip_position = vec4<f32>(dot(camera.clip_rows[0], p), dot(camera.clip_rows[1], p),
                                dot(camera.clip_rows[2], p), dot(camera.clip_rows[3], p));
    out.scene_relative = relative;
    out.normal = normal;
    out.uv = uv;
    out.colour = colour;
    out.face_id = face_id;
    out.geometric_plane = geometric_plane;
    return out;
}
struct FragmentOutput {
    @location(0) colour: vec4<f32>,
    @location(1) face_id: u32,
    @location(2) forward_mm: f32,
    @location(3) normal: vec4<f32>,
}
const MAX_DEPTH_VALUE: f32 = 3.402823e38;
fn finite_depth_value(v: f32) -> bool { return abs(v) <= MAX_DEPTH_VALUE; }
fn analytic_forward_mm(pixel: vec2<f32>, plane: vec4<f32>) -> f32 {
    // Fragment position already names the pixel centre; no further half-pixel shift.
    let xy = pixel - camera.depth_offset.yz;
    let lateral = camera.ray_x.xyz * xy.x + camera.ray_y.xyz * xy.y;
    var base = camera.ray_center.xyz + lateral;
    var direction = camera.forward.xyz;
    if camera.config.z == 1u {
        base = camera.ray_center.xyz + camera.depth_offset.x * lateral;
        direction += lateral; // Do not normalize: the parameter is forward depth.
    }
    let denominator = dot(plane.xyz, direction);
    let numerator = dot(plane.xyz, base) + plane.w;
    let scale = length(plane.xyz) * length(direction);
    // This guard is a refusal policy, not a certified raster/pick-depth bound.
    // Preserve foreground identity and hardware depth; never discard to reveal back faces.
    if !(scale > 0.0) || !finite_depth_value(denominator) || !finite_depth_value(numerator) ||
       abs(denominator) <= camera.depth_offset.w * scale { return -1.0; }
    if abs(denominator) < 1.0 && abs(numerator) > MAX_DEPTH_VALUE * abs(denominator) { return -1.0; }
    let delta = -numerator / denominator;
    if !finite_depth_value(delta) || abs(delta) > MAX_DEPTH_VALUE - abs(camera.depth_offset.x) { return -1.0; }
    let depth = camera.depth_offset.x + delta;
    if !finite_depth_value(depth) || !(depth > 0.0) { return -1.0; }
    return depth;
}
@fragment
fn fs_main(input: VertexOutput) -> FragmentOutput {
    // Sample before any nonuniform discard, keeping implicit derivatives valid.
    // Only mip level zero is stored; the missing mip chain is reported explicitly.
    let base = material.factor * input.colour * textureSample(albedo, albedo_sampler, input.uv);
    for (var i = 0u; i < camera.config.y; i = i + 1u) {
        if dot(camera.planes[i], vec4<f32>(input.scene_relative, 1.0)) < 0.0 { discard; }
    }
    if camera.config.x == 1u && material.settings.y == 1.0 && base.a < material.settings.x { discard; }
    var n = vec3<f32>(0.0);
    let len = length(input.normal);
    if len > 0.0 { n = input.normal / len; }
    var out: FragmentOutput;
    if camera.config.x == 1u {
        // OPAQUE deliberately ignores alpha, MASK uses the same discard for ALL attachments.
        out.colour = vec4<f32>(base.rgb, 1.0);
    } else {
        let illumination = 0.3 + 0.7 * abs(dot(n, camera.forward.xyz));
        out.colour = vec4<f32>(vec3<f32>(0.65) * illumination, 1.0);
    }
    out.face_id = input.face_id;
    out.forward_mm = analytic_forward_mm(input.clip_position.xy, input.geometric_plane);
    out.normal = vec4<f32>(n, 1.0);
    return out;
}
