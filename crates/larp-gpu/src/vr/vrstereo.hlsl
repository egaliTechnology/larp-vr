// vrstereo.hlsl - D3D12 HLSL port of VIVR's depth-based stereo warp (vrstereo.comp).
//
// Builds left and right OpenXR eye images from a single rendered game frame + its
// reversed-Z depth buffer:
//   Phase 0 (CS_Splat): computes per-depth-texel disparity into `dmap` and splats
//                       foreground occlusion marks (`InterlockedMax`) into `land`.
//   Phase 1 (CS_Warp) : per eye pixel, traces the OpenXR head-frame ray through
//                       head-to-window rotation `rot` onto the game's true-size
//                       window, runs VIVR's 4-step fixed-point backward disparity
//                       warp + 6-step bisection edge finder + `land` occlusion
//                       check, fills disocclusion holes (mirror or 4x4 blur),
//                       samples via Catmull-Rom + FidelityFX CAS sharpening,
//                       applies HDR PQ->SDR / gamma / edge fade / UI composite,
//                       and writes directly to `eye_l` / `eye_r`.
//   Phase 2 (CS_Clear): clears `land` on 16-bit tag wrap or initialization.

cbuffer PC : register(b0)
{
    uint src_w;        // 0: source color width
    uint src_h;        // 1: source color height
    uint rw;           // 2: active depth render width
    uint rh;           // 3: active depth render height
    uint eye_w;        // 4: per-eye output width
    uint eye_h;        // 5: per-eye output height
    float sx;          // 6: src_w / rw
    float sy;          // 7: src_h / rh
    float near_z;      // 8: near plane in metres
    float k;           // 9: eye_px * metres (disparity = k / z)
    float cap;         // 10: max disparity in eye_px
    float tw;          // 11: window half-width tangent
    float th;          // 12: window half-height tangent
    float out_l;       // 13: left eye temple tangent (positive)
    float in_l;        // 14: left eye nose tangent (positive)
    float top_l;       // 15: left eye up tangent (positive)
    float bot_l;       // 16: left eye down tangent (positive)
    float in_r;        // 17: right eye nose tangent (positive)
    float out_r;       // 18: right eye temple tangent (positive)
    float top_r;       // 19: right eye up tangent (positive)
    float bot_r;       // 20: right eye down tangent (positive)
    float rot0, rot1, rot2; // 21..23: head-to-window 3x3 row 0
    float rot3, rot4, rot5; // 24..26: head-to-window 3x3 row 1
    float rot6, rot7, rot8; // 27..29: head-to-window 3x3 row 2
    float sharp;       // 30: CAS sharpening 0..1
    float white_nits;  // 31: HDR white point in nits
    float gamma_lift;  // 32: dark-scene gamma lift (1.0 = off)
    float edge_fade;   // 33: window edge fade in radians
    float roll_rad;    // 34: head roll for baseline tilt (radians)
    float reticle_tx;  // 35: VR motion-aim reticle horizontal tangent (+right)
    uint flags;        // 36: bit 0 HDR PQ, bit 1 hole mirror, bit 2 Catmull-Rom,
                       //     bit 3 depth_inverted (reversed-Z), bit 4 has_ui_plane,
                       //     bit 5 edge-guided depth, bit 6 flat (no depth), bit 9 reticle
    uint tag_hi;       // 37: (pair_tag << 16) for `land` marks
    float far_z;       // 38: far plane in metres (for non-inverted depth)
    float conv_px;     // 39: convergence offset in eye_px (0 = parallel VIVR, >0 = converged dual-eye)
    float asw_lx;      // 40: ASW left-eye camera move right (metres)
    float asw_ly;      // 41: ASW left-eye camera move up (metres)
    float asw_lz;      // 42: ASW left-eye camera move forward (metres)
    uint  asw_stale;   // 43: older AER eye index (0 = left, 1 = right, 2 = none)
    float asw_rx;      // 44: ASW right-eye camera move right (metres)
    float asw_ry;      // 45: ASW right-eye camera move up (metres)
    float asw_rz;      // 46: ASW right-eye camera move forward (metres)
    float asw_qr_x;    // 47: AER right-eye relative TimeWarp quaternion x
    float asw_qr_y;    // 48: AER right-eye relative TimeWarp quaternion y
    float asw_qr_z;    // 49: AER right-eye relative TimeWarp quaternion z
    float asw_qr_w;    // 50: AER right-eye relative TimeWarp quaternion w
    float reticle_ty;  // 51: VR motion-aim reticle vertical tangent (+up)
    float clamp_tw;    // 52: horizontal half-FOV clamp tangent (<= tw)
    float clamp_th;    // 53: vertical half-FOV clamp tangent (<= th)
    float ui_scale;    // 54: HUD/UI scale toward FOV center (0.45..1.0; <1 pulls HUD into VR sweet spot)
};

static const uint F_HDR            = 1u << 0;
static const uint F_HOLE_MIRROR    = 1u << 1;
static const uint F_CATMULL_ROM    = 1u << 2;
static const uint F_DEPTH_INVERTED = 1u << 3;
static const uint F_HAS_UI         = 1u << 4;
static const uint F_EDGE_GUIDE     = 1u << 5;
static const uint F_FLAT           = 1u << 6;
static const uint F_OUT_LINEAR     = 1u << 7;
static const uint F_AER            = 1u << 8;
static const uint F_RETICLE        = 1u << 9;
static const uint F_HIDE_UI_CENTER = 1u << 10;

Texture2D<float4> src      : register(t0);
Texture2D<float>  dep      : register(t1);
Texture2D<float4> ui_tex   : register(t2);
Texture2D<float>  dmap_srv : register(t3);
Texture2D<float4> src_r    : register(t4);

RWTexture2D<float>      dmap_uav : register(u0);
RWStructuredBuffer<uint> land    : register(u1);
RWTexture2D<float4>     eye_l    : register(u2);
RWTexture2D<float4>     eye_r    : register(u3);

SamplerState lin_clamp : register(s0);

uint land_index(int e, int col, int row)
{
    return (uint)row * (2u * eye_w) + (uint)e * eye_w + (uint)col;
}

float2 baseline_vec()
{
    return float2(cos(roll_rad), -sin(roll_rad));
}

int2 texel_at(float2 q)
{
    return clamp(int2(q / float2(sx, sy)), int2(0, 0), int2((int)rw - 1, (int)rh - 1));
}

// Reversed-Z (GTA6 default): z = near / d, so k / z = k * d / near.
// Standard-Z fallback: linearize from [0, 1] using near_z, far_z.
float texel_disparity(int2 r)
{
    if ((flags & F_FLAT) != 0u || k <= 0.0)
        return 0.0;
    float d = dep.Load(int3(r, 0)).x;
    if ((flags & F_DEPTH_INVERTED) != 0u)
    {
        if (d <= 1e-7)
            return 0.0;
        return min(k * d / max(near_z, 1e-4), cap);
    }
    else
    {
        if (d >= 0.999999)
            return 0.0;
        float denom = max(far_z - d * (far_z - near_z), 1e-4);
        float z = (near_z * far_z) / denom;
        return min(k / max(z, near_z), cap);
    }
}

float4 frame_at(float2 q)
{
    float2 uv = q / float2((float)src_w, (float)src_h);
    return src.SampleLevel(lin_clamp, uv, 0.0);
}

float4 fetch_src(int2 p)
{
    int2 q = clamp(p, int2(0, 0), int2((int)src_w - 1, (int)src_h - 1));
    return src.Load(int3(q, 0));
}

// VIVR's edge-guided disparity lookup from phase 0's dmap.
float disparity_at(float2 q)
{
    if ((flags & F_FLAT) != 0u || k <= 0.0)
        return 0.0;
    if ((flags & F_EDGE_GUIDE) == 0u)
        return dmap_srv.Load(int3(texel_at(q), 0)).x;

    float2 s = float2(sx, sy);
    float2 g = q / s - 0.5;
    int2 i = int2(floor(g));
    int2 last = int2((int)rw - 1, (int)rh - 1);
    int2 t0 = clamp(i, int2(0, 0), last);
    int2 t1 = clamp(i + int2(1, 0), int2(0, 0), last);
    int2 t2 = clamp(i + int2(0, 1), int2(0, 0), last);
    int2 t3 = clamp(i + int2(1, 1), int2(0, 0), last);

    float d0 = dmap_srv.Load(int3(t0, 0)).x;
    float d1 = dmap_srv.Load(int3(t1, 0)).x;
    float d2 = dmap_srv.Load(int3(t2, 0)).x;
    float d3 = dmap_srv.Load(int3(t3, 0)).x;
    float dmax = max(max(d0, d1), max(d2, d3));
    float dmin = min(min(d0, d1), min(d2, d3));
    float2 f = g - float2(i);
    if (dmax - dmin <= 0.5)
        return lerp(lerp(d0, d1, f.x), lerp(d2, d3, f.x), f.y);

    float3 c  = fetch_src(int2(q)).rgb;
    float3 e0 = fetch_src(int2((float2(t0) + 0.5) * s)).rgb - c;
    float3 e1 = fetch_src(int2((float2(t1) + 0.5) * s)).rgb - c;
    float3 e2 = fetch_src(int2((float2(t2) + 0.5) * s)).rgb - c;
    float3 e3 = fetch_src(int2((float2(t3) + 0.5) * s)).rgb - c;
    float2 o0 = float2(t0) - g, o1 = float2(t1) - g, o2 = float2(t2) - g, o3 = float2(t3) - g;

    float s0 = dot(e0, e0) + 0.02 * dot(o0, o0);
    float s1 = dot(e1, e1) + 0.02 * dot(o1, o1);
    float s2 = dot(e2, e2) + 0.02 * dot(o2, o2);
    float s3 = dot(e3, e3) + 0.02 * dot(o3, o3);

    float best = s0, bd = d0;
    if (s1 < best) { best = s1; bd = d1; }
    if (s2 < best) { best = s2; bd = d2; }
    if (s3 < best) { bd = d3; }
    return bd;
}

float4 frame_at_eye(int e, float2 p)
{
    float2 uv = p / float2((float)src_w, (float)src_h);
    if ((flags & F_AER) != 0u && e == 1)
        return src_r.SampleLevel(lin_clamp, uv, 0.0);
    return src.SampleLevel(lin_clamp, uv, 0.0);
}

// 9-tap Catmull-Rom filter (same weights as VIVR vrstereo.comp).
float4 catmull_rom_eye(int e, float2 q)
{
    float2 size = float2((float)src_w, (float)src_h);
    float2 p = q - 0.5;
    float2 tc = floor(p) + 0.5;
    float2 f = p - floor(p);
    float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3 = f * f * (-0.5 + 0.5 * f);
    float2 w12 = w1 + w2;
    float2 a = (tc - 1.0) / size;
    float2 b = (tc + w2 / w12) / size;
    float2 d = (tc + 2.0) / size;

    if ((flags & F_AER) != 0u && e == 1)
    {
        float4 r = (src_r.SampleLevel(lin_clamp, float2(a.x, a.y), 0.0) * w0.x +
                    src_r.SampleLevel(lin_clamp, float2(b.x, a.y), 0.0) * w12.x +
                    src_r.SampleLevel(lin_clamp, float2(d.x, a.y), 0.0) * w3.x) * w0.y;
        r += (src_r.SampleLevel(lin_clamp, float2(a.x, b.y), 0.0) * w0.x +
              src_r.SampleLevel(lin_clamp, float2(b.x, b.y), 0.0) * w12.x +
              src_r.SampleLevel(lin_clamp, float2(d.x, b.y), 0.0) * w3.x) * w12.y;
        r += (src_r.SampleLevel(lin_clamp, float2(a.x, d.y), 0.0) * w0.x +
              src_r.SampleLevel(lin_clamp, float2(b.x, d.y), 0.0) * w12.x +
              src_r.SampleLevel(lin_clamp, float2(d.x, d.y), 0.0) * w3.x) * w3.y;
        return saturate(r);
    }

    float4 r = (src.SampleLevel(lin_clamp, float2(a.x, a.y), 0.0) * w0.x +
                src.SampleLevel(lin_clamp, float2(b.x, a.y), 0.0) * w12.x +
                src.SampleLevel(lin_clamp, float2(d.x, a.y), 0.0) * w3.x) * w0.y;
    r += (src.SampleLevel(lin_clamp, float2(a.x, b.y), 0.0) * w0.x +
          src.SampleLevel(lin_clamp, float2(b.x, b.y), 0.0) * w12.x +
          src.SampleLevel(lin_clamp, float2(d.x, b.y), 0.0) * w3.x) * w12.y;
    r += (src.SampleLevel(lin_clamp, float2(a.x, d.y), 0.0) * w0.x +
          src.SampleLevel(lin_clamp, float2(b.x, d.y), 0.0) * w12.x +
          src.SampleLevel(lin_clamp, float2(d.x, d.y), 0.0) * w3.x) * w3.y;
    return saturate(r);
}

float4 frame_fine_eye(int e, float2 q, float2 spp)
{
    if (max(spp.x, spp.y) > 2.0)
    {
        float2 d = 0.25 * spp;
        return 0.25 * (frame_at_eye(e, q - d) + frame_at_eye(e, q + float2(d.x, -d.y)) +
                       frame_at_eye(e, q + float2(-d.x, d.y)) + frame_at_eye(e, q + d));
    }
    if ((flags & F_CATMULL_ROM) != 0u)
        return catmull_rom_eye(e, q);
    return frame_at_eye(e, q);
}

// HDR PQ (SMPTE ST 2084, BT.2020) -> SDR sRGB (BT.709), ported from VIVR.
float3 hdr_to_sdr(float3 e)
{
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float3 p = pow(saturate(e), 1.0 / m2);
    float3 l = (10000.0 / max(white_nits, 80.0)) * pow(max(p - c1, 0.0) / max(c2 - c3 * p, 1e-6), 1.0 / m1);
    float3x3 bt2020_to_709 = float3x3(
         1.6605, -0.5876, -0.0728,
        -0.1246,  1.1329, -0.0083,
        -0.0182, -0.1006,  1.1187
    );
    l = max(mul(bt2020_to_709, l), 0.0);
    float m = max(l.r, max(l.g, l.b));
    if (m > 0.75)
        l *= (0.75 + 0.25 * (m - 0.75) / (0.25 + (m - 0.75))) / m;
    float3 lo = 12.92 * l;
    float3 hi = 1.055 * pow(max(l, 1e-6), 1.0 / 2.4) - 0.055;
    return lerp(lo, hi, step(0.0031308, l));
}

void write_eye(int e, uint2 p, float4 c)
{
    if (e == 0)
        eye_l[p] = c;
    else
        eye_r[p] = c;
}

// ---------------------------------------------------------------------------
// Phase 0: Splat depth texels into per-eye `land` occlusion buffer + `dmap`.
// ---------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void CS_Splat(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= rw || tid.y >= rh)
        return;

    int2 r = int2(tid.xy);
    float d = texel_disparity(r);
    dmap_uav[tid.xy] = d;
    if (d < 1.0)
        return;

    uint bits = tag_hi | min((uint)(d * 128.0), 0xffffu);
    float2 f0 = float2(r) * float2(sx, sy);
    float2 f1 = f0 + float2(sx, sy);
    float e2s = (float)src_w / (float)eye_w;
    float2 s2c = float2((float)eye_w / (float)src_w, (float)eye_h / (float)src_h);
    float2 bl = baseline_vec() * e2s;

    [unroll]
    for (int e = 0; e < 2; ++e)
    {
        float2 sh = (e == 0 ? 0.5 : -0.5) * (d - conv_px) * bl;
        if (texel_disparity(texel_at((f0 + f1) * 0.5 + sh)) >= d - 0.5)
            continue;
        float2 a = (f0 + sh) * s2c;
        float2 b = (f1 + sh) * s2c - 0.001;
        int c0 = max((int)floor(a.x), 0);
        int c1 = min((int)floor(b.x), (int)eye_w - 1);
        int r0 = max((int)floor(a.y), 0);
        int r1 = min((int)floor(b.y), (int)eye_h - 1);
        for (int row = r0; row <= r1; ++row)
        {
            for (int col = c0; col <= c1; ++col)
            {
                uint prev;
                InterlockedMax(land[land_index(e, col, row)], bits, prev);
            }
        }
    }
}

float3 q_rotate(float4 q, float3 v)
{
    float3 t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}

// ---------------------------------------------------------------------------
// Phase 1: Stereo warp per eye pixel into `eye_l` / `eye_r`.
// ---------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void CS_Warp(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= 2u * eye_w || tid.y >= eye_h)
        return;

    int e = tid.x < eye_w ? 0 : 1;
    uint ox = tid.x - (uint)e * eye_w;
    uint2 op = uint2(ox, tid.y);

    float left_t  = (e == 0) ? out_l : in_r;
    float right_t = (e == 0) ? in_l  : out_r;
    float top_t   = (e == 0) ? top_l : top_r;
    float bot_t   = (e == 0) ? bot_l : bot_r;

    float2 wu = float2(((float)ox + 0.5) / (float)eye_w, ((float)tid.y + 0.5) / (float)eye_h);
    float3 ray = float3(-left_t + wu.x * (left_t + right_t), top_t - wu.y * (top_t + bot_t), -1.0);
    float3 wr = float3(
        dot(float3(rot0, rot1, rot2), ray),
        dot(float3(rot3, rot4, rot5), ray),
        dot(float3(rot6, rot7, rot8), ray)
    );
    if ((flags & F_AER) != 0u && e == (int)asw_stale && asw_qr_w < 0.999999)
    {
        wr = q_rotate(float4(asw_qr_x, asw_qr_y, asw_qr_z, asw_qr_w), wr);
    }

    if (wr.z > -1e-4)
    {
        write_eye(e, op, float4(0.0, 0.0, 0.0, 1.0));
        return;
    }

    float2 t = float2(wr.x, -wr.y) / max(-wr.z, 1e-6);
    float eff_tw = (clamp_tw > 0.01) ? min(tw, clamp_tw) : tw;
    float eff_th = (clamp_th > 0.01) ? min(th, clamp_th) : th;
    if (abs(t.x) >= eff_tw || abs(t.y) >= eff_th)
    {
        write_eye(e, op, float4(0.0, 0.0, 0.0, 1.0));
        return;
    }

    float edge = 1.0;
    if (edge_fade > 0.0)
    {
        // Fast exact-derivative angular edge fade (`d(tan theta)/dtheta = 1 + tan^2(theta)`),
        // replacing 4x `atan()` transcendentals per pixel (96M atan/frame) with 2 multiplies!
        float fade_tx = edge_fade * (1.0 + eff_tw * eff_tw);
        float fade_ty = edge_fade * (1.0 + eff_th * eff_th);
        edge = smoothstep(0.0, fade_tx, eff_tw - abs(t.x)) *
               smoothstep(0.0, fade_ty, eff_th - abs(t.y));
    }

    float e2s = (float)src_w / (float)eye_w;
    float s2e = (float)eye_w / (float)src_w;
    float sy2e = (float)eye_h / (float)src_h;
    float fe = (e == 0 ? -0.5 : 0.5);

    float2 f = (t / float2(tw, th) + 1.0) * 0.5 * float2((float)src_w, (float)src_h);
    float ex = f.x * s2e;
    float y = f.y;

    float2 q0 = float2(ex * e2s, y);
    float2 dv = baseline_vec() * e2s;

    float mm = ex;
    float shown = 0.0;
    float hole = 0.0;
    float hole_cut = 0.0;
    float hole_far_d = 0.0;
    float hole_d = 0.0;

    if ((flags & (F_FLAT | F_AER)) == 0u && k > 0.0)
    {
        // Only read the 96 MB `land` occlusion buffer in Depth 3D mode (saves 96 MB/frame VRAM
        // bandwidth in Synced Sequential, True Stereo AER, and Mono modes!).
        int lcol = clamp((int)ex, 0, (int)eye_w - 1);
        int lrow = clamp((int)(y * sy2e), 0, (int)eye_h - 1);
        uint mark = land[land_index(e, lcol, lrow)];
        float landed = ((mark & 0xffff0000u) == tag_hi) ? (float)(mark & 0xffffu) * (1.0 / 128.0) : 0.0;

        // 1. Fixed-point backward disparity iteration (up to 4 steps).
        float pd = disparity_at(q0);
        if (pd > 0.0 || conv_px > 0.0)
        {
            float pm = ex, pdm = pd, dm = pd;
            for (int i = 0; i < 4; ++i)
            {
                if (i >= 2 && abs(dm - pdm) <= 0.5)
                    break;
                pm = mm;
                pdm = dm;
                mm = ex + fe * (dm - conv_px);
                dm = disparity_at(q0 + (mm - ex) * dv);
            }
            if (abs(dm - pdm) <= 0.5)
            {
                shown = dm;
            }
            else
            {
                // 2. Depth discontinuity: check farther surface or bisect edge.
                float far_d = min(dm, pdm);
                float cut = 0.5 * (far_d + max(dm, pdm));
                float pf = ex + fe * (far_d - conv_px);
                shown = far_d;
                if (abs(disparity_at(q0 + (pf - ex) * dv) - far_d) <= 0.5)
                {
                    mm = pf;
                }
                else
                {
                    float a = (dm < pdm) ? mm : pm;
                    float b = (dm < pdm) ? pm : mm;
                    [unroll]
                    for (int j = 0; j < 6; ++j)
                    {
                        float c = 0.5 * (a + b);
                        if (disparity_at(q0 + (c - ex) * dv) > cut)
                            b = c;
                        else
                            a = c;
                    }
                    mm = a;
                    hole = (a > b) ? 1.0 : -1.0;
                    hole_cut = cut;
                    hole_far_d = far_d;
                    hole_d = abs(pf - a);
                }
            }
        }
        // 3. Foreground occlusion check from phase 0's splat marks.
        if (landed > shown)
        {
            float pl = ex + fe * (landed - conv_px);
            if (abs(disparity_at(q0 + (pl - ex) * dv) - landed) <= 2.0)
            {
                mm = pl;
                hole = 0.0;
            }
        }
    }

    float2 q = q0 + (mm - ex) * dv;
    // PureDark-style 72/90Hz translational ASW for True Stereo (AER):
    // Extrapolate BOTH eyes forward by 3D depth-based camera velocity so walking/driving glides
    // smoothly at full headset refresh rate even when GTA runs at 30 FPS!
    // (Rotational 3-axis TimeWarp for both eyes is already applied above via `rot` + `asw_qr`.)
    if ((flags & F_AER) != 0u)
    {
        float3 asw_d = (e == 0) ? float3(asw_lx, asw_ly, asw_lz) : float3(asw_rx, asw_ry, asw_rz);
        if ((abs(asw_d.x) + abs(asw_d.y) + abs(asw_d.z)) > 1e-4)
        {
            float tx = ((q0.x / (float)src_w) - 0.5) * (2.0 * tw);
            float ty = (0.5 - (q0.y / (float)src_h)) * (2.0 * th);
            int2 dtc = texel_at(q0);
            float raw_d = dep.Load(int3(dtc, 0));
            float z;
            if ((flags & F_DEPTH_INVERTED) != 0u)
                z = (raw_d > 1e-6) ? (near_z / raw_d) : 10000.0;
            else
                z = (raw_d < 0.999999) ? (near_z * far_z / max(far_z - raw_d * (far_z - near_z), 1e-5)) : 10000.0;
            z = clamp(z, near_z, 10000.0);
            float z_s = max(z + asw_d.z, near_z);
            tx = (tx * z + asw_d.x) / z_s;
            ty = (ty * z + asw_d.y) / z_s;
            float2 q_asw = float2((0.5 + tx / (2.0 * tw)) * (float)src_w,
                                  (0.5 - ty / (2.0 * th)) * (float)src_h);
            float2 d_asw = clamp(q_asw - q0, float2(-96.0, -96.0), float2(96.0, 96.0));
            q = q0 + d_asw;
        }
    }
    if (q.x < 0.0 || q.x >= (float)src_w || q.y < 0.0 || q.y >= (float)src_h)
    {
        write_eye(e, op, float4(0.0, 0.0, 0.0, 1.0));
        return;
    }

    float2 spp = float2(
        ((float)src_w / (2.0 * tw)) / ((float)eye_w / (left_t + right_t)),
        ((float)src_h / (2.0 * th)) / ((float)eye_h / (top_t + bot_t))
    );

    float4 c;
    if (hole != 0.0 && (flags & F_HOLE_MIRROR) != 0u)
    {
        // Clean background-only disocclusion inpainting (anti-double-image around people):
        // Step strictly OUTWARD into the true far background (`<= hole_far_d + 1.5`, NEVER
        // inward toward the foreground silhouette!) and verify a 3-sample neighborhood so
        // anti-aliased person/hair fringes are never copied into disoccluded background holes.
        float2 across = float2(-dv.y, dv.x) / max(e2s, 1e-4);
        float bg_cut = hole_far_d + 1.5;
        float4 sum = 0.0;
        float wsum = 0.0;
        static const float offs[5] = { 3.0, 6.0, 10.0, 16.0, 24.0 };
        static const float wgts[5] = { 0.34, 0.26, 0.18, 0.13, 0.09 };
        [unroll]
        for (int k_i = 0; k_i < 5; ++k_i)
        {
            float2 pk = q0 + (mm + hole * (hole_d + offs[k_i]) - ex) * dv;
            float dk = max(disparity_at(pk), max(disparity_at(pk + 2.0 * dv), disparity_at(pk - 2.0 * dv)));
            if (dk <= bg_cut)
            {
                sum += frame_at(pk) * wgts[k_i];
                wsum += wgts[k_i];
            }
        }
        if (wsum > 0.0)
        {
            // Light vertical neighbor blend at the clean background tap to eliminate horizontal streaks.
            float2 pb = q0 + (mm + hole * (hole_d + 5.0) - ex) * dv;
            float2 pu = pb + 3.0 * across;
            float2 pd = pb - 3.0 * across;
            if (disparity_at(pu) <= bg_cut) { sum += frame_at(pu) * 0.15; wsum += 0.15; }
            if (disparity_at(pd) <= bg_cut) { sum += frame_at(pd) * 0.15; wsum += 0.15; }
            c = sum / wsum;
        }
        else
        {
            // Fallback: march further outward into true background (up to 48 px) so we NEVER
            // fall back to `frame_at(q)` on the foreground person (which causes a double image!).
            float4 found_bg = frame_at(q0 + (mm + hole * (hole_d + 28.0) - ex) * dv);
            [unroll]
            for (int step_i = 1; step_i <= 6; ++step_i)
            {
                float2 ps = q0 + (mm + hole * (hole_d + 24.0 + (float)step_i * 6.0) - ex) * dv;
                if (disparity_at(ps) <= hole_cut)
                {
                    found_bg = frame_at(ps);
                    break;
                }
            }
            c = found_bg;
        }
    }
    else if (hole != 0.0)
    {
        // VIVR 4x4 blurred background hole fill.
        static const float cols[4] = { 2.0, 5.0, 9.0, 14.0 };
        static const float rows[4] = { -12.0, -4.0, 4.0, 12.0 };
        float2 across = float2(-dv.y, dv.x) / max(e2s, 1e-4);
        float4 sum = 0.0;
        float n = 0.0;
        for (int j = 0; j < 4; ++j)
        {
            for (int i = 0; i < 4; ++i)
            {
                float2 qs = q0 + (mm + hole * cols[i] - ex) * dv + rows[j] * across;
                if (disparity_at(qs) <= hole_cut)
                {
                    sum += frame_at(qs);
                    n += 1.0;
                }
            }
        }
        c = (n > 0.0) ? (sum / n) : frame_at(q);
    }
    else
    {
        c = frame_fine_eye(e, q, spp);
        if (sharp > 0.0)
        {
            // Edge-aware FidelityFX CAS sharpening (full strength in True Stereo AER / flat mode).
            float edge_sharp = sharp;
            if ((flags & (F_FLAT | F_AER)) == 0u)
            {
                // Fast 3-tap `dmap` gradient check (avoids 3x full edge-guided `disparity_at` lookups).
                float d_c = dmap_srv.Load(int3(texel_at(q), 0)).x;
                float d_grad = max(
                    abs(dmap_srv.Load(int3(texel_at(q + 2.0 * dv), 0)).x - d_c),
                    abs(dmap_srv.Load(int3(texel_at(q - 2.0 * dv), 0)).x - d_c)
                );
                edge_sharp = sharp * (1.0 - saturate((d_grad - 2.0) * 0.25));
            }
            if (edge_sharp > 0.01)
            {
                float2 st = max(float2(1.0, 1.0), spp);
                float3 nn = frame_at_eye(e, q - float2(0.0, st.y)).rgb;
                float3 so = frame_at_eye(e, q + float2(0.0, st.y)).rgb;
                float3 we = frame_at_eye(e, q - float2(st.x, 0.0)).rgb;
                float3 ea = frame_at_eye(e, q + float2(st.x, 0.0)).rgb;
                float3 mn = min(c.rgb, min(min(nn, so), min(we, ea)));
                float3 mx = max(c.rgb, max(max(nn, so), max(we, ea)));
                float3 amp = sqrt(saturate(min(mn, 1.0 - mx) / max(mx, 1e-5)));
                float3 wgt = amp * (-1.0 / lerp(8.0, 5.0, saturate(edge_sharp)));
                c.rgb = saturate((c.rgb + (nn + so + we + ea) * wgt) / (1.0 + 4.0 * wgt));
            }
        }
    }

    if ((flags & F_HDR) != 0u)
        c.rgb = hdr_to_sdr(c.rgb);

    if (gamma_lift > 1.001)
        c.rgb = pow(max(c.rgb, 0.0), 1.0 / gamma_lift);

    c.rgb *= edge;

    // Composite separate UI plane (if larp captured one) at zero disparity, scaled inward toward
    // the center of the FOV by `ui_scale` so minimap, health, subtitles, and prompts sit inside
    // the headset's sweet spot. When VR motion-control aiming is active, mask out GTA VI's
    // built-in white center-screen aim dot so only our 3D holographic reticle is shown.
    if ((flags & F_HAS_UI) != 0u)
    {
        float2 raw_uv = f / float2((float)src_w, (float)src_h);
        float s_ui = max(ui_scale, 0.25);
        float2 ui_uv = (raw_uv - 0.5) / s_ui + 0.5;
        if (ui_uv.x >= 0.0 && ui_uv.x <= 1.0 && ui_uv.y >= 0.0 && ui_uv.y <= 1.0)
        {
            float4 h = ui_tex.SampleLevel(lin_clamp, ui_uv, 0.0);
            // Strip horizontal full-width black cinematic letterbox bars (both solid and fading
            // in/out) from the HUD plane. Probe left & right margins away from centered subtitles
            // so subtitles appearing on the bottom bar never cause the bar to flash back in!
            if (h.a > 0.05 && max(h.r, max(h.g, h.b)) < 0.015)
            {
                float4 pl0 = ui_tex.SampleLevel(lin_clamp, float2(0.08, ui_uv.y), 0.0);
                float4 pl1 = ui_tex.SampleLevel(lin_clamp, float2(0.26, ui_uv.y), 0.0);
                float4 pr0 = ui_tex.SampleLevel(lin_clamp, float2(0.74, ui_uv.y), 0.0);
                float4 pr1 = ui_tex.SampleLevel(lin_clamp, float2(0.92, ui_uv.y), 0.0);
                float4 mid = ui_tex.SampleLevel(lin_clamp, float2(0.50, 0.50), 0.0);
                bool left_blk  = (pl0.a > 0.05 && max(pl0.r, max(pl0.g, pl0.b)) < 0.015)
                              || (pl1.a > 0.05 && max(pl1.r, max(pl1.g, pl1.b)) < 0.015);
                bool right_blk = (pr0.a > 0.05 && max(pr0.r, max(pr0.g, pr0.b)) < 0.015)
                              || (pr1.a > 0.05 && max(pr1.r, max(pr1.g, pr1.b)) < 0.015);
                if (left_blk && right_blk && mid.a < 0.50)
                    h = 0.0;
            }
            if ((flags & (F_RETICLE | F_HIDE_UI_CENTER)) != 0u && length(ui_uv - float2(0.5, 0.5)) < 0.075)
                h = 0.0;
            c.rgb = c.rgb * (1.0 - h.a) + h.rgb;
        }
    }

    // Holographic 3D VR motion-control aiming reticle (tracks right controller's true bullet ray
    // in decoupled head-camera tangent space, converged comfortably at ~12 m in stereo depth).
    if ((flags & F_RETICLE) != 0u)
    {
        float eye_conv = (e == 0 ? 0.0026 : -0.0026);
        float2 dp = float2(t.x, -t.y) - float2(reticle_tx + eye_conv, reticle_ty);
        float r = length(dp);
        float ax = abs(dp.x);
        float ay = abs(dp.y);
        // Center dot + crisp 4-tick crosshair ring with dark halo for readability on any background.
        bool in_dot = r < 0.0032;
        bool in_tick = (r >= 0.0075 && r <= 0.0175) && (ax < 0.0016 || ay < 0.0016);
        bool in_outline = (r < 0.0052) || ((r >= 0.0062 && r <= 0.0190) && (ax < 0.0028 || ay < 0.0028));
        if (in_dot || in_tick)
            c.rgb = lerp(c.rgb, float3(0.25, 1.0, 0.45), 0.92);
        else if (in_outline)
            c.rgb *= 0.25;
    }

    if ((flags & F_OUT_LINEAR) != 0u)
    {
        // Runtime gave a linear swapchain format: convert sRGB -> linear so compositor does not double-gamma.
        float3 s = saturate(c.rgb);
        c.rgb = lerp(s / 12.92, pow((s + 0.055) / 1.055, 2.4), step(0.04045, s));
    }

    write_eye(e, op, float4(saturate(c.rgb), 1.0));
}

// ---------------------------------------------------------------------------
// Phase 2: Clear `land` buffer on tag wrap or initial allocation.
// ---------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void CS_Clear(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= 2u * eye_w || tid.y >= eye_h)
        return;
    land[tid.y * (2u * eye_w) + tid.x] = 0u;
}
