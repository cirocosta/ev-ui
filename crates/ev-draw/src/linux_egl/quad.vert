#version 430 core
struct Instance { vec4 rect; uvec4 raw; };
struct Scope { vec2 offset; vec2 clipxy; vec2 clipwh; float opacity; float pad; };
layout(std430,binding=0) readonly buffer ReadInstances { Instance instances[]; };
layout(std430,binding=1) readonly buffer ReadScopes { Scope scopes[]; };
layout(std430,binding=2) readonly buffer ReadOrder { uvec2 order[]; };
layout(std430,binding=3) readonly buffer ReadGlyphs { uvec4 glyphs[]; };
uniform uint first_ref;
uniform uint glyph_base;
uniform uint glyph_count;
uniform vec2 viewport;
uniform float pixel_scale;
uniform vec4 palette[256];
flat out vec4 fill;
flat out vec4 border;
flat out vec4 geometry;
flat out uvec4 texels;
flat out uint glyph_location;
flat out uint mode;
out vec2 local;

vec4 paint(uint c, bool indexed, float opacity) {
    vec4 color;
    if (indexed) {
        color = palette[c & 255u];
        color.a *= float((c >> 8u) & 255u) / 255.0;
    } else {
        color = vec4(c & 255u, (c >> 8u) & 255u, (c >> 16u) & 255u, c >> 24u) / 255.0;
    }
    return vec4(color.rgb * color.a, color.a) * opacity;
}

void main() {
    uvec2 item = order[first_ref + uint(gl_InstanceID)];
    vec4 rect = instances[item.x].rect;
    uvec4 raw = instances[item.x].raw;
    Scope scope = scopes[item.y];
    vec4 clip = vec4(scope.clipxy, scope.clipwh);
    if ((raw.w & (1u << 28u)) != 0u) {
        // An oriented quad covers the capsule without the large
        // overdraw of a diagonal segment's axis-aligned bounds.
        vec2 delta = rect.zw * pixel_scale;
        float len = length(delta);
        float radius = float(raw.w & 65535u) * pixel_scale / 16.0;
        if (!(radius > 0.0) || isnan(len) || isinf(len)) {
            gl_Position = vec4(2.0, 2.0, 0.0, 1.0);
            return;
        }
        vec2 axis = len > 0.0 ? delta / len : vec2(1.0, 0.0);
        vec2 normal = vec2(-axis.y, axis.x);
        vec2 half_size = vec2(len * 0.5 + radius, radius);
        vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
        local = (corner * 2.0 - 1.0) * (half_size + 1.0);
        vec2 pixel = rect.xy * pixel_scale + floor(scope.offset * pixel_scale + 0.5) +
                     delta * 0.5 + axis * local.x + normal * local.y;
        gl_Position = vec4(pixel.x / viewport.x * 2.0 - 1.0,
                           1.0 - pixel.y / viewport.y * 2.0, 0.0, 1.0);
        fill = paint(raw.x, (raw.w & (1u << 24u)) != 0u, scope.opacity);
        border = clip * pixel_scale;
        geometry = vec4(half_size, radius, 0.0);
        texels = uvec4(0);
        glyph_location = 0u;
        mode = 4u;
        return;
    }
    uint glyph_id = raw.z - 1u;
    uint relative = glyph_id - glyph_base;
    uvec4 record = (raw.z != 0u && relative < glyph_count) ? glyphs[relative] : uvec4(0);
    texels = uvec4(record.x & 65535u, record.x >> 16u, record.y & 65535u, record.y >> 16u);
    glyph_location = record.z;
    bool glyph = raw.z != 0u;
    bool shadow = !glyph && (raw.w & (1u << 27u)) != 0u;
    bool icon = glyph && (raw.w & (1u << 29u)) != 0u;
    if (icon) glyph_location |= (1u << 17u);
    vec2 size = rect.zw * pixel_scale;
    vec2 lo = rect.xy * pixel_scale;
    if (glyph && !icon) {
        lo = floor(lo + 0.5);
        size = floor(size + 0.5);
    }
    lo += floor(scope.offset * pixel_scale + 0.5);
    vec2 half_size = size * 0.5;
    float blur = max(float(raw.y & 65535u) * pixel_scale / 16.0, 1.0);
    float reach = glyph ? 0.0 : shadow ? blur + 1.0 : 1.0;
    vec2 first = lo - reach;
    vec2 last = lo + size + reach;
    if (clip.z > 0.0 && clip.w > 0.0) {
        first = max(first, clip.xy * pixel_scale);
        last = min(last, (clip.xy + clip.zw) * pixel_scale);
    }
    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    vec2 pixel = mix(first, last, corner);
    gl_Position = vec4(pixel.x / viewport.x * 2.0 - 1.0,
                       1.0 - pixel.y / viewport.y * 2.0, 0.0, 1.0);
    if (any(lessThanEqual(last, first)) || any(lessThanEqual(size, vec2(0))) ||
        (glyph && any(equal(texels.zw, uvec2(0))))) {
        gl_Position = vec4(2.0, 2.0, 0.0, 1.0);
    }
    local = pixel - (lo + half_size);
    float radius = min(float(raw.w & 65535u) * pixel_scale / 16.0, min(half_size.x, half_size.y));
    float width = float((raw.w >> 16u) & 255u) * pixel_scale / 16.0;
    mode = glyph ? 2u : shadow ? 3u : radius > 0.0 || width > 0.0 ? 1u : 0u;
    if (mode == 1u) {
        // square top and bottom flags, as in Instance
        mode |= raw.w & (3u << 30u);
    }
    // a color bitmap keeps its own colors; only the slot's opacity applies
    fill = glyph && (glyph_location & (1u << 16u)) != 0u
        ? vec4(scope.opacity)
        : paint(raw.x, (raw.w & (1u << 24u)) != 0u, scope.opacity);
    border = paint(raw.y, (raw.w & (1u << 25u)) != 0u, scope.opacity);
    geometry = vec4(half_size, radius, shadow ? blur : width);
}
