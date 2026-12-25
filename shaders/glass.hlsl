// Kimpor's Dock - every pixel on screen goes through this file.
// Compiled to bytecode by build.rs, so nothing is compiled at runtime.

Texture2D    t0 : register(t0);   // sharp backdrop
Texture2D    t1 : register(t1);   // quarter-resolution blurred backdrop
Texture2DArray icons : register(t2);
Texture2D    masks : register(t3); // text and symbols
SamplerState s0 : register(s0);   // trilinear, clamp

// ---------------------------------------------------------------- fullscreen

struct FsOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

FsOut vs_full(uint id : SV_VertexID) {
    FsOut o;
    o.uv = float2((id << 1) & 2, id & 2);
    o.pos = float4(o.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}

// ---------------------------------------------------------------------- blur

cbuffer Blur : register(b0) { float2 texel; float2 dir; };

// 4x4 box using four bilinear taps: sharp -> quarter resolution.
float4 ps_down(FsOut i) : SV_Target {
    float4 c = t0.Sample(s0, i.uv + texel * float2(-1, -1));
    c += t0.Sample(s0, i.uv + texel * float2(1, -1));
    c += t0.Sample(s0, i.uv + texel * float2(-1, 1));
    c += t0.Sample(s0, i.uv + texel * float2(1, 1));
    return float4(c.rgb * 0.25, 1);
}

// 9-tap gaussian folded into 5 bilinear fetches.
float4 ps_blur(FsOut i) : SV_Target {
    float2 a = dir * texel * 1.3846153846;
    float2 b = dir * texel * 3.2307692308;
    float3 c = t0.Sample(s0, i.uv).rgb * 0.2270270270;
    c += (t0.Sample(s0, i.uv + a).rgb + t0.Sample(s0, i.uv - a).rgb) * 0.3162162162;
    c += (t0.Sample(s0, i.uv + b).rgb + t0.Sample(s0, i.uv - b).rgb) * 0.0702702703;
    return float4(c, 1);
}

// --------------------------------------------------------------------- glass

#define MAX_SHAPES 24
#define MAX_CELLS 256

struct Shape {
    float4 rect;    // centre.xy, half size.xy (px)
    float4 props;   // corner radius, white fill 0..1, lift 0..1, opacity
};

cbuffer Glass : register(b1) {
    float2 size;        // surface size in px
    float  scale;       // px per dip
    float  goo;         // smooth-union radius in px
    float  frost;       // 0 clear .. 1 frosted
    float  refraction;  // edge displacement in px
    float  bevel;       // lens rim width in px
    float  tint;        // darkening for legibility
    float  opacity;
    float  shadow;
    float  luma;        // average backdrop luminance
    float  light;       // 1 = light glass with dark contents, for bright backdrops
    Shape  shapes[MAX_SHAPES];
    uint4  cells[MAX_CELLS];    // left, top, right | bottom << 16, bit mask of the shapes in reach
};

struct GlassOut { float4 pos : SV_Position; nointerpolation uint near : NEAR; };

GlassOut vs_glass(uint id : SV_VertexID, uint cell : SV_InstanceID) {
    uint4 c = cells[cell];
    float2 p = float2(id & 1 ? c.z & 0xffff : c.x, id >> 1 ? c.z >> 16 : c.y);
    GlassOut o;
    o.pos = float4(p / size * float2(2, -2) + float2(-1, 1), 0, 1);
    o.near = c.w;
    return o;
}

// Signed distance to a rounded box, with its analytic gradient in yz.
float3 sd_round(float2 p, float2 h, float r) {
    float2 s = float2(p.x < 0 ? -1 : 1, p.y < 0 ? -1 : 1);
    float2 q = abs(p) - h + r;
    float2 m = max(q, 0);
    float  l = length(m);
    float2 g = l > 1e-4 ? m / l : (q.x > q.y ? float2(1, 0) : float2(0, 1));
    return float3(l + min(max(q.x, q.y), 0) - r, g * s);
}

float3 backdrop(float2 px, float f) {
    float2 uv = px / size;
    return lerp(t0.SampleLevel(s0, uv, 0).rgb, t1.SampleLevel(s0, uv, 0).rgb, f);
}

float4 ps_glass(GlassOut i) : SV_Target {
    float2 p = i.pos.xy;
    float3 f = float3(1e5, 0, 0);
    float3 props = 0;                       // fill, lift, opacity
    float  k = max(goo, 0.01);

    for (uint near = i.near; near; near &= near - 1) {
        Shape s = shapes[firstbitlow(near)];
        float3 e = sd_round(p - s.rect.xy, s.rect.zw, s.props.x);
        float  t = saturate(0.5 + 0.5 * (f.x - e.x) / k);
        f.yz = lerp(f.yz, e.yz, t);
        f.x = lerp(f.x, e.x, t) - k * t * (1 - t);
        props = lerp(props, s.props.yzw, t);
    }

    float d = f.x;
    float reach = 26 * scale;
    if (d > reach) return 0;

    float2 g = f.yz / max(length(f.yz), 1e-3);
    float  cover = saturate(0.5 - d);

    // Soft contact shadow, dropped slightly downwards.
    float ds = d - g.y * 5 * scale;
    float sh = shadow * (1 - 0.45 * light) * exp2(-max(ds, 0) / (6.5 * scale)) * saturate(1 - d / reach);
    if (cover <= 0) return float4(0, 0, 0, sh * props.z * opacity);

    // Convex rim, flat centre: x is 1 on the edge and 0 past the bevel.
    float x = saturate(1 + d / bevel);
    float lens = x * x * x;
    float2 push = -g * refraction * lens;
    float  fr = frost * (1 - 0.45 * lens);

    // Dispersion only where the glass actually bends light.
    float3 c;
    if (x > 0.02) {
        c.r = backdrop(p + push * 0.86, fr).r;
        c.g = backdrop(p + push, fr).g;
        c.b = backdrop(p + push * 1.14, fr).b;
    } else {
        c = backdrop(p, fr);
    }

    // Vibrancy, then pull bright backdrops down so white labels stay readable.
    float y = dot(c, float3(0.2126, 0.7152, 0.0722));
    c = max(lerp(y.xxx, c, 1.18), 0);
    float bright = smoothstep(0.28, 0.95, lerp(y, luma, 0.35));
    float3 dim = c * (1 - tint * (0.22 + 0.62 * bright)) + 0.035 + 0.10 * props.y;
    float3 milk = lerp(c, 0.95, 0.30 + 0.45 * tint) - 0.07 * props.y;
    c = lerp(dim, milk, light);

    // Light from the top left; the far rim catches the internal reflection.
    float  facing = dot(g, float2(-0.55, -0.835));
    float  edge = saturate(1 - abs(d + 0.9 * scale) / (0.95 * scale));
    float  key = facing > 0 ? facing * facing : 0.55 * facing * facing;
    float  depth = x * x;
    c *= 1 - lerp(0.20, 0.10, light) * depth * saturate(-facing);
    c += depth * depth * (0.05 + 0.15 * saturate(facing));
    c += edge * (0.13 + 0.55 * key);

    c = lerp(c, float3(1, 1, 1) * (0.97 - 0.05 * depth * saturate(-facing)), props.x);
    c = saturate(c);

    // Quarter-LSB noise hides banding in the blurred areas.
    float nse = frac(52.9829189 * frac(dot(p, float2(0.06711056, 0.00583715)))) - 0.5;
    c += nse / 255.0;

    float a = cover * props.z * opacity;
    return float4(c * a, a + sh * (1 - cover) * props.z * opacity);
}

// --------------------------------------------------------------------- quads

cbuffer Quad : register(b0) { float2 view; float2 view_pad; };

struct QuadIn {
    float4 a : A;   // centre, half size
    float4 b : B;   // cos, sin, corner radius, stroke width / softness
    float4 c : C;   // straight rgba
    float4 d : D;   // uv rect
    float4 e : E;   // kind, icon slice
    uint   id : SV_VertexID;
};

struct QuadOut {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
    float2 local : TEXCOORD1;
    nointerpolation float4 a : A;
    nointerpolation float4 b : B;
    nointerpolation float4 c : C;
    nointerpolation float4 e : E;
};

QuadOut vs_quad(QuadIn i) {
    float2 q = float2(i.id & 1, i.id >> 1) * 2 - 1;
    float  pad = i.e.x == 4 ? i.b.w * 2 : (i.e.x == 1 ? 0 : 1);
    float2 l = q * (i.a.zw + pad);
    float2 w = i.a.xy + float2(l.x * i.b.x - l.y * i.b.y, l.x * i.b.y + l.y * i.b.x);
    QuadOut o;
    o.pos = float4(w / view * float2(2, -2) + float2(-1, 1), 0, 1);
    o.uv = lerp(i.d.xy, i.d.zw, l / max(i.a.zw, 1e-3) * 0.5 + 0.5);
    o.local = l;
    o.a = i.a; o.b = i.b; o.c = i.c; o.e = i.e;
    return o;
}

float4 ps_quad(QuadOut i) : SV_Target {
    int kind = (int)i.e.x;
    if (kind == 1) {
        float a = masks.Sample(s0, i.uv).r * i.c.a;
        return float4(i.c.rgb * a, a);
    }
    float d = sd_round(i.local, i.a.zw, i.b.z).x;
    if (kind == 2) {
        float4 t = icons.SampleBias(s0, float3(i.uv, i.e.y), -0.4);
        float a = saturate(0.5 - d) * i.c.a;
        return float4(t.rgb * i.c.rgb, t.a) * a;
    }
    float a;
    if (kind == 3)      a = saturate(0.5 + i.b.w * 0.5 - abs(d + i.b.w * 0.5));
    else if (kind == 4) { a = saturate(0.5 - d / (i.b.w * 2)); a = a * a * (3 - 2 * a); }
    else if (kind == 5) {
        // Triangle pointing down, edges antialiased along x.
        float half_w = i.a.z * saturate(0.5 - i.local.y / (2 * i.a.w));
        a = saturate(half_w - abs(i.local.x) + 0.5) * step(-i.a.w, i.local.y);
    }
    else                a = saturate(0.5 - d);
    a *= i.c.a;
    return float4(i.c.rgb * a, a);
}
