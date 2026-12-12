// every instance is a quad in a 4-vertex triangle strip.
// Colors are sRGB values blended in gamma space (the usual
// UI convention); the target is BGRA8Unorm and nothing converts to linear.
// Output is premultiplied alpha.
//
// Work happens in the vertex stage where it can: palette lookups, the
// slot's offset, scale, snapping, clipping axis-aligned quads, and
// opacity. Segments use a tight oriented strip and clip its fragments.

#include <metal_stdlib>
using namespace metal;

// the same layouts as ev_draw::instance::Instance (32 bytes),
// ev_draw::frame::Slot (32 bytes), and ev_draw::atlas::SlotEntry (16 bytes);
// packed types keep Rust's 4-byte alignment
struct Instance {
  packed_float4 rect;
  uint fill;
  uint border;
  uint glyph;
  uint shape;
};

struct Slot {
  packed_float2 offset;
  packed_float4 clip;
  float opacity;
  float pad;
};

struct Entry {
  ushort page;  // the layer in its kind's texture array, set by the renderer
  ushort kind;  // 0 mask, 1 color
  ushort x;
  ushort y;
  ushort w;
  ushort h;
  short left;
  short top;
};

struct Uniforms {
  float2 viewport;  // target size in device pixels
  float scale;
  float contrast;   // text contrast strength, see MetalRenderer::set_text_contrast
  uint slot_base;   // the first glyph slot id the entry table covers
  uint slot_count;  // how many ids it covers
};

constant uint FILL_INDEXED = 1u << 24;
constant uint BORDER_INDEXED = 1u << 25;
constant uint GLYPH_COLOR = 1u << 26;
constant uint SOFT = 1u << 27;  // a soft shadow: `border` holds the blur
constant uint SEGMENT = 1u << 28;
constant uint GLYPH_IMAGE = 1u << 29;
constant uint SQUARE_TOP = 1u << 30;
constant uint SQUARE_BOTTOM = 1u << 31;

// how the fragment stage covers the quad
constant uint MODE_PLAIN = 0;  // an axis-aligned rectangle: no radius, no border
constant uint MODE_ROUND = 1;  // signed distance: rounded corners and/or border
constant uint MODE_MASK = 2;   // glyph coverage from an R8 page, tinted by fill
constant uint MODE_COLOR = 3;  // premultiplied RGBA8 page, paint ignored
constant uint MODE_SEGMENT = MODE_ROUND | (2u << 2);
constant uint MODE_ROUND_FILL = MODE_ROUND | (4u << 2);
constant uint MODE_IMAGE_GLYPH = 1u << 31;

struct VertexOut {
  float4 position [[position]];
  float2 local;           // device pixels from the rectangle's center
  float4 fill [[flat]];   // premultiplied, opacity applied
  float4 border [[flat]]; // border paint, or the segment's device-space clip
  float4 geometry [[flat]];  // half-size (inner for MODE_ROUND_FILL), radius, border width
  uint4 texels [[flat]];     // glyph x, y, w, h in its page
  uint mode [[flat]];        // mode, page layer, and image-glyph bit
};

// premultiplied color from a literal or a palette reference
float4 paint(uint value, bool indexed, constant uint *palette) {
  float4 c;
  if (indexed) {
    c = unpack_unorm4x8_to_float(palette[value & 0xFFu]);
    c.a *= float((value >> 8) & 0xFFu) * (1.0 / 255.0);
  } else {
    c = unpack_unorm4x8_to_float(value);
  }
  return float4(c.rgb * c.a, c.a);
}

// opaque entry i writes depth i + 1. A blended draw tests GreaterEqual
// at the number of retained entries preceding it. This excludes the
// opaque fill itself and every earlier fragment under it. Above 2^24 the
// renderer disables depth testing, but z must still stay in clip space.
float paint_depth(uint preceding) {
  return min(float(preceding) * (1.0 / 16777216.0), 1.0);
}

bool clip_quad(thread float2 &low, thread float2 &high, Slot slot, float scale) {
  // a clip with zero width or height means no clip, see frame::Slot
  if (slot.clip[2] > 0.0 && slot.clip[3] > 0.0) {
    float2 clip_low = float2(slot.clip[0], slot.clip[1]) * scale;
    float2 clip_high = clip_low + float2(slot.clip[2], slot.clip[3]) * scale;
    low = max(low, clip_low);
    high = min(high, clip_high);
  }
  return all(high > low);
}

struct OpaqueOut {
  float4 position [[position]];
  float4 fill [[flat]];
};

// overwrite the scissor before replaying any blended draws over it
vertex OpaqueOut clear_vertex(uint id [[vertex_id]], constant uint &rgba [[buffer(0)]]) {
  float2 corner = float2((id << 1) & 2, id & 2);
  float4 color = unpack_unorm4x8_to_float(rgba);
  return {float4(corner * 2.0 - 1.0, 0.0, 1.0), float4(color.rgb * color.a, color.a)};
}

vertex OpaqueOut opaque_vertex(uint vertex_id [[vertex_id]],
                               uint entry_id [[instance_id]],
                               constant Instance *instances [[buffer(0)]],
                               constant uint2 *index [[buffer(1)]],
                               constant Slot *slots [[buffer(2)]],
                               constant uint *palette [[buffer(3)]],
                               constant Uniforms &u [[buffer(4)]]) {
  OpaqueOut out;
  out.position = float4(2.0, 2.0, 0.0, 1.0);
  uint2 pair = index[entry_id];
  Instance in = instances[pair.x];
  // allow ordinary rounded cards in an already active depth pass.
  if (in.glyph != 0 || (in.shape & (SOFT | SEGMENT | SQUARE_TOP | SQUARE_BOTTOM | 0xFF0000u)) != 0) {
    return out;
  }
  Slot slot = slots[pair.y];
  out.fill = paint(in.fill, (in.shape & FILL_INDEXED) != 0, palette) * slot.opacity;
  float4 rect = float4(in.rect) * u.scale;
  // keep half-pixel precision across the unclipped extent. At 2^23
  // float spacing reaches one pixel. Even a tiny clip can then expose
  // different edge coverage in the blended shader's local coordinates.
  if (out.fill.a != 1.0 || any(rect.zw >= 8388608.0) || any(rect != floor(rect))) {
    return out;
  }
  // no antialiasing outset here. Every covered pixel writes depth.
  float2 low = rect.xy + floor(float2(slot.offset) * u.scale + 0.5);
  float2 high = low + rect.zw;
  if ((in.shape & 0xFFFFu) != 0) {
    float radius = float(in.shape & 0xFFFFu) * (1.0 / 16.0) * u.scale;
    if (!all(rect.zw > 4.0 * radius) || rect.z * rect.w < 6400.0) {
      return out;
    }
    // leave the original blended geometry in charge of the full rim.
    float inset = ceil(max(radius, 1.0)) + 1.0;
    low += inset;
    high -= inset;
  }
  if (!clip_quad(low, high, slot, u.scale)) {
    return out;
  }
  float2 corner = float2(vertex_id & 1u, vertex_id >> 1);
  float2 at = mix(low, high, corner);
  out.position = float4(at.x / u.viewport.x * 2.0 - 1.0,
                        1.0 - at.y / u.viewport.y * 2.0, paint_depth(entry_id + 1), 1.0);
  return out;
}

fragment float4 opaque_fragment(OpaqueOut in [[stage_in]]) {
  return in.fill;
}

vertex VertexOut quad_vertex(uint vertex_id [[vertex_id]],
                             uint entry_id [[instance_id]],
                             constant Instance *instances [[buffer(0)]],
                             constant uint2 *index [[buffer(1)]],
                             constant Slot *slots [[buffer(2)]],
                             constant uint *palette [[buffer(3)]],
                             constant Uniforms &u [[buffer(4)]],
                             constant Entry *entries [[buffer(5)]]) {
  VertexOut out;
  // off screen: all four vertices coincide, so nothing rasterizes
  out.position = float4(2.0, 2.0, 0.0, 1.0);

  uint2 pair = index[entry_id];
  // transient pairs carry the preceding entry count instead of an
  // instance index. Their instance buffer is already in draw order.
  bool transient = (pair.x & 0x80000000u) != 0;
  float depth = paint_depth(transient ? (pair.x & 0x7FFFFFFFu) : entry_id);
  Instance in = instances[transient ? entry_id : pair.x];
  Slot slot = slots[pair.y];

  float2 size = float2(in.rect.z, in.rect.w) * u.scale;
  float2 low = float2(in.rect.x, in.rect.y) * u.scale;
  // the slot moves its chunk by whole device pixels, so a chunk's glyphs
  // and rectangles keep their placement to each other and glyphs stay on
  // the pixel grid at any scale; halves round up
  float2 shift = floor(float2(slot.offset) * u.scale + 0.5);
  if ((in.shape & SEGMENT) != 0) {
    float radius = float(in.shape & 0xFFFFu) * (1.0 / 16.0) * u.scale;
    float len = length(size);
    if (!(radius > 0.0 && isfinite(len))) {
      return out;
    }
    float2 axis = len > 0.0 ? size / len : float2(1.0, 0.0);
    float2 normal = float2(-axis.y, axis.x);
    float2 half_size = float2(len * 0.5 + radius, radius);
    float2 corner = float2(vertex_id & 1u, vertex_id >> 1);
    out.local = (corner * 2.0 - 1.0) * (half_size + 1.0);
    float2 at = low + shift + size * 0.5 + axis * out.local.x + normal * out.local.y;
    out.position = float4(at.x / u.viewport.x * 2.0 - 1.0,
                          1.0 - at.y / u.viewport.y * 2.0, depth, 1.0);
    out.fill = paint(in.fill, (in.shape & FILL_INDEXED) != 0, palette) * slot.opacity;
    out.border = float4(slot.clip) * u.scale;
    out.geometry = float4(half_size, radius, 0.0);
    out.texels = uint4(0u);
    out.mode = MODE_SEGMENT;
    return out;
  }
  bool is_glyph = in.glyph != 0;
  uint image_mode = (in.shape & GLYPH_IMAGE) != 0 ? MODE_IMAGE_GLYPH : 0u;
  Entry entry = Entry{0, 0, 0, 0, 0, 0, 0, 0};
  if (is_glyph) {
    // an id outside the table is stale (a chunk from an earlier atlas
    // epoch) or too new to be uploaded: it draws nothing
    uint relative = in.glyph - 1 - u.slot_base;
    if (in.glyph - 1 < u.slot_base || relative >= u.slot_count) {
      return out;
    }
    entry = entries[relative];
    if (entry.w == 0 || entry.h == 0) {
      return out;
    }
    if (image_mode == 0u) {
      // text bitmaps are sampled 1:1 on whole device pixels
      low = floor(low + 0.5);
      size = floor(size + 0.5);
    }
  }
  low += shift;
  if (!(size.x > 0.0 && size.y > 0.0)) {
    return out;  // zero-size (or NaN) draws nothing
  }
  float2 high = low + size;

  // a rectangle's coverage reaches half a pixel past its edge; a soft
  // shadow's reaches its blur past it
  bool soft = !is_glyph && (in.shape & SOFT) != 0;
  float blur = soft ? max(float(in.border & 0xFFFFu) * (1.0 / 16.0) * u.scale, 1.0) : 0.0;
  float reach = soft ? blur + 1.0 : 1.0;
  float2 quad_low = is_glyph ? low : low - reach;
  float2 quad_high = is_glyph ? high : high + reach;
  if (!clip_quad(quad_low, quad_high, slot, u.scale)) {
    return out;
  }

  float2 corner = float2(vertex_id & 1u, vertex_id >> 1);
  float2 at = mix(quad_low, quad_high, corner);
  out.position = float4(at.x / u.viewport.x * 2.0 - 1.0,
                        1.0 - at.y / u.viewport.y * 2.0, depth, 1.0);
  float2 half_size = size * 0.5;
  out.local = at - (low + half_size);

  float radius = float(in.shape & 0xFFFFu) * (1.0 / 16.0) * u.scale;
  float border_width = float((in.shape >> 16) & 0xFFu) * (1.0 / 16.0) * u.scale;
  radius = min(radius, min(half_size.x, half_size.y));
  out.geometry = float4(half_size, radius, border_width);
  out.border = float4(0.0);
  out.texels = uint4(entry.x, entry.y, entry.w, entry.h);

  if (is_glyph && (in.shape & GLYPH_COLOR) != 0) {
    // the bitmap keeps its own colors; only opacity applies
    out.fill = float4(slot.opacity);
    out.mode = MODE_COLOR | (uint(entry.page) << 2) | image_mode;
    return out;
  }
  out.fill = paint(in.fill, (in.shape & FILL_INDEXED) != 0, palette) * slot.opacity;
  if (is_glyph) {
    out.mode = MODE_MASK | (uint(entry.page) << 2) | image_mode;
    if (image_mode != 0u) {
      return out;
    }
    // CoreGraphics draws light text on dark grounds heavier than a plain
    // coverage blend does, and a coverage mask cannot know its color, so
    // the correction happens here: coverage is raised to the power
    // 1 / (1 + contrast * (0.15 + 0.85 * luma)). That thickens the
    // antialiased edges of white text by the full contrast, and of black
    // text by a sixth of it (CoreGraphics draws black text a few percent
    // heavier than the plain blend, too). Contrast 0 leaves coverage as is.
    float3 straight = out.fill.rgb / max(out.fill.a, 1e-4);
    float luma = dot(straight, float3(0.2126, 0.7152, 0.0722));
    out.border = float4(1.0 / (1.0 + u.contrast * (0.15 + 0.85 * luma)), 0.0, 0.0, 0.0);
  } else if (soft) {
    // the fragment stage reads the blur where a border's width would be
    out.geometry.w = blur;
    out.mode = MODE_ROUND | (1u << 2);
  } else if (radius > 0.0 || border_width > 0.0) {
    out.mode = MODE_ROUND | (in.shape & (SQUARE_TOP | SQUARE_BOTTOM));
    // use the scaled, clamped radius. below half a pixel the inner
    // rectangle still contains partially covered pixels.
    if (out.mode == MODE_ROUND && border_width == 0.0 && radius >= 0.5) {
      out.mode = MODE_ROUND_FILL;
      out.geometry.xy = half_size - radius;
    } else {
      out.border = paint(in.border, (in.shape & BORDER_INDEXED) != 0, palette) * slot.opacity;
    }
  } else {
    out.mode = MODE_PLAIN;
  }
  return out;
}

// the signed distance to a rounded rectangle centered at the origin
float round_distance(float2 p, float2 half_size, float radius) {
  float2 q = abs(p) - (half_size - radius);
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

fragment float4 quad_fragment(VertexOut in [[stage_in]],
                              array<texture2d<float>, 16> masks [[texture(0)]],
                              array<texture2d<float>, 16> colors [[texture(16)]]) {
  uint mode = in.mode & 3u;
  if (mode == MODE_PLAIN) {
    // the exact area of a pixel under an axis-aligned edge
    float2 reach = saturate(in.geometry.xy - abs(in.local) + 0.5);
    return in.fill * (reach.x * reach.y);
  }
  if (mode == MODE_ROUND) {
    if (in.mode == MODE_ROUND_FILL) {
      // the min term in round_distance is nonzero only inside the
      // inner rectangle, where coverage already saturates to one.
      float2 q = abs(in.local) - in.geometry.xy;
      float d = length(max(q, 0.0)) - in.geometry.z;
      // folding this test into saturate changes edge bytes at half opacity on M6.
      if (d <= -0.5) return in.fill;
      return in.fill * saturate(0.5 - d);
    }
    float2 half_size = in.geometry.xy;
    uint square_end = in.local.y < 0.0 ? SQUARE_TOP : SQUARE_BOTTOM;
    float radius = (in.mode & square_end) != 0 ? 0.0 : in.geometry.z;
    float border_width = in.geometry.w;
    float distance = round_distance(in.local, half_size, radius);
    if (in.mode == MODE_SEGMENT) {
      float4 clip = in.border;
      if (clip.z > 0.0 && clip.w > 0.0 &&
          (any(in.position.xy < clip.xy) || any(in.position.xy >= clip.xy + clip.zw))) {
        return float4(0.0);
      }
    } else if ((in.mode & (1u << 2)) != 0) {
      // a soft shadow: full half the blur inside the edge, gone the blur
      // outside it
      float blur = in.geometry.w;
      return in.fill * (1.0 - smoothstep(-0.5 * blur, blur, distance));
    }
    float coverage = saturate(0.5 - distance);
    float4 color = in.fill;
    if (border_width > 0.0) {
      // the border is inside the edge: the fill is the inner rounded
      // rectangle, and the rim shows the border color alone
      float2 inner = half_size - border_width;
      float inside = 0.0;
      if (inner.x > 0.0 && inner.y > 0.0) {
        inside = saturate(0.5 - round_distance(in.local, inner, max(radius - border_width, 0.0)));
      }
      color = mix(in.border, in.fill, inside);
    }
    return color * coverage;
  }
  // glyphs: map this pixel to a texel; at 1:1 this is exact
  float2 span = in.geometry.xy * 2.0;
  float2 unit = (in.local + in.geometry.xy) / span;
  uint layer = (in.mode & ~MODE_IMAGE_GLYPH) >> 2;
  if ((in.mode & MODE_IMAGE_GLYPH) != 0u) {
    constexpr sampler linear_clamp(coord::pixel, address::clamp_to_edge, filter::linear);
    // clamp to the glyph's outer texel centers, even on a shared page
    float2 size = float2(in.texels.zw);
    float2 at = float2(in.texels.xy) + clamp(unit * size, float2(0.5), size - 0.5);
    if (mode == MODE_MASK) {
      return in.fill * masks[layer].sample(linear_clamp, at).r;
    }
    return colors[layer].sample(linear_clamp, at) * in.fill.a;
  }
  uint2 texel = uint2(unit * float2(in.texels.zw));
  texel = min(texel, in.texels.zw - 1u) + in.texels.xy;
  if (mode == MODE_MASK) {
    float coverage = masks[layer].read(texel).r;
    // pow(0, e) is 0, and an exponent of 1 (contrast 0) is exact
    return in.fill * pow(coverage, in.border.x);
  }
  return colors[layer].read(texel) * in.fill.a;
}

// ---- images ----
//
// One image is one draw of a 4-vertex strip. The CPU has done the work
// that needs the frame's numbers (snapping to whole device pixels, the
// slot's offset), so the stages only place the quad, cut it to the clip,
// and sample. The texture holds premultiplied sRGB values; they blend in
// gamma space like every color here. The texture binds past the atlas's 32.

// the same layout as the Rust `Params` (64 bytes)
struct ImageParams {
  float4 rect;   // low x, low y, high x, high y, device pixels
  float4 clip;   // device pixels
  float4 uv;     // u0, v0, u1, v1
  float4 shape;  // radius (device pixels), opacity, viewport width and height
};

struct ImageOut {
  float4 position [[position]];
  float2 uv;
  float2 local;              // device pixels from the center
  float4 geometry [[flat]];  // half width, half height, radius, opacity
};

vertex ImageOut image_vertex(uint vertex_id [[vertex_id]],
                             uint preceding [[instance_id]],
                             constant ImageParams &p [[buffer(6)]]) {
  ImageOut out;
  out.position = float4(2.0, 2.0, 0.0, 1.0);  // off screen: draws nothing
  out.uv = float2(0.0);
  out.local = float2(0.0);
  out.geometry = float4(0.0);
  float2 low = p.rect.xy;
  float2 size = p.rect.zw - low;
  if (!(size.x > 0.0 && size.y > 0.0)) {
    return out;
  }
  float2 quad_low = max(low, p.clip.xy);
  float2 quad_high = min(p.rect.zw, p.clip.zw);
  if (!(quad_high.x > quad_low.x && quad_high.y > quad_low.y)) {
    return out;
  }
  float2 corner = float2(vertex_id & 1u, vertex_id >> 1);
  float2 at = mix(quad_low, quad_high, corner);
  out.position = float4(at.x / p.shape.z * 2.0 - 1.0, 1.0 - at.y / p.shape.w * 2.0,
                        paint_depth(preceding), 1.0);
  out.uv = mix(p.uv.xy, p.uv.zw, (at - low) / size);
  float2 half_size = size * 0.5;
  out.local = at - (low + half_size);
  out.geometry = float4(half_size, min(p.shape.x, min(half_size.x, half_size.y)), p.shape.y);
  return out;
}

fragment float4 image_fragment(ImageOut in [[stage_in]],
                               texture2d<float> image [[texture(32)]]) {
  constexpr sampler linear_clamp(filter::linear, address::clamp_to_edge);
  float4 color = image.sample(linear_clamp, in.uv);
  float coverage = 1.0;
  if (in.geometry.z > 0.0) {
    coverage = saturate(0.5 - round_distance(in.local, in.geometry.xy, in.geometry.z));
  }
  return color * (coverage * in.geometry.w);
}
