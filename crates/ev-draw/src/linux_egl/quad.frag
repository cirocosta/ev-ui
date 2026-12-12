#version 430 core
uniform sampler2DArray mask;
uniform sampler2DArray color_glyph;
uniform vec2 viewport;
flat in vec4 fill;
flat in vec4 border;
flat in vec4 geometry;
flat in uvec4 texels;
flat in uint glyph_location;
flat in uint mode;
in vec2 local;
out vec4 out_color;

float round_distance(vec2 p, vec2 half_size, float radius) {
    vec2 q = abs(p) - (half_size - radius);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}
void main() {
    if (mode == 4u) {
        vec2 pixel = vec2(gl_FragCoord.x, viewport.y - gl_FragCoord.y);
        if (border.z > 0.0 && border.w > 0.0 &&
            (any(lessThan(pixel, border.xy)) ||
             any(greaterThanEqual(pixel, border.xy + border.zw)))) {
            discard;
        }
        out_color = fill * clamp(0.5 - round_distance(local, geometry.xy, geometry.z), 0.0, 1.0);
    } else if (mode == 2u) {
        vec2 uv = (local + geometry.xy) / (geometry.xy * 2.0);
        int layer = int(glyph_location & 65535u);
        bool color = (glyph_location & (1u << 16u)) != 0u;
        if ((glyph_location & (1u << 17u)) != 0u) {
            vec2 size = vec2(texels.zw);
            vec2 at = vec2(texels.xy) + clamp(uv * size, vec2(0.5), size - 0.5);
            if (color) {
                vec3 where = vec3(at / vec2(textureSize(color_glyph, 0).xy), float(layer));
                out_color = texture(color_glyph, where) * fill.a;
            } else {
                vec3 where = vec3(at / vec2(textureSize(mask, 0).xy), float(layer));
                out_color = fill * texture(mask, where).r;
            }
        } else {
            ivec2 pos = ivec2(texels.xy) + min(ivec2(uv * vec2(texels.zw)), ivec2(texels.zw) - 1);
            out_color = color ? texelFetch(color_glyph, ivec3(pos, layer), 0) * fill.a
                              : fill * texelFetch(mask, ivec3(pos, layer), 0).r;
        }
    } else if (mode == 0u) {
        vec2 reach = clamp(geometry.xy - abs(local) + 0.5, 0.0, 1.0);
        out_color = fill * reach.x * reach.y;
    } else {
        uint square_end = local.y < 0.0 ? (1u << 30u) : (1u << 31u);
        float radius = (mode & square_end) != 0u ? 0.0 : geometry.z;
        float d = round_distance(local, geometry.xy, radius);
        float width = geometry.w;
        if (mode == 3u) {
            out_color = fill * (1.0 - smoothstep(-width * 0.5, width, d));
        } else {
            vec2 inner = geometry.xy - width;
            float inside = 0.0;
            if (width > 0.0 && all(greaterThan(inner, vec2(0.0)))) {
                inside = clamp(0.5 - round_distance(local, inner, max(radius - width, 0.0)), 0.0, 1.0);
            }
            out_color = (width > 0.0 ? mix(border, fill, inside) : fill) * clamp(0.5 - d, 0.0, 1.0);
        }
    }
}
