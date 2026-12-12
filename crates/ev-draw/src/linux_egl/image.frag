#version 430 core
uniform vec2 target;
uniform vec4 corners;
uniform vec4 clip;
uniform vec2 shape;
uniform sampler2D rgba_src;
in vec2 uv;
in vec2 local;
out vec4 rgba;
void main() {
    vec2 px = vec2(gl_FragCoord.x, target.y - gl_FragCoord.y);
    if (any(lessThan(px, clip.xy)) || any(greaterThanEqual(px, clip.zw))) discard;
    vec2 half_size = (corners.zw - corners.xy) * .5;
    float r = min(shape.x, min(half_size.x, half_size.y));
    vec2 d = abs(local) - (half_size - r);
    float dist = length(max(d, 0)) + min(max(d.x, d.y), 0) - r;
    rgba = texture(rgba_src, uv) * (shape.y * clamp(.5 - dist, 0, 1));
}
