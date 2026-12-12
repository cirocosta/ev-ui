#version 430 core
uniform vec2 target;
uniform vec4 corners;
uniform vec4 crop;
out vec2 uv;
out vec2 local;
void main() {
    vec2 q = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    vec2 px = mix(corners.xy, corners.zw, q);
    gl_Position = vec4(px.x / target.x * 2 - 1, 1 - px.y / target.y * 2, 0, 1);
    uv = mix(crop.xy, crop.zw, q);
    local = px - (corners.xy + corners.zw) * .5;
}
