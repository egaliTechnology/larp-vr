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
    float ui_scale;    // 54: HUD/UI scale toward FOV center (0.30..1.0; <1 pulls HUD into VR sweet spot)
    float aim_shift;   // 55: aiming eye split (+0.5 right eye on the game camera, -0.5 left, 0 symmetric)
    uint hand_r0;      // 56: right hand centre x | y (packed halves, head frame metres)
    uint hand_r1;      // 57: right hand centre z | pointer tip x
    uint hand_r2;      // 58: pointer tip y | tip z
    uint hand_l0;      // 59: left hand centre x | y
    uint hand_l1;      // 60: left hand centre z | 0
    float eye_half;    // 61: half the eye separation (metres)
    float afw_baseline; // 62: signed eye separation in game units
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
static const uint F_HANDS          = 1u << 11;
static const uint F_AMBIENT_FILL   = 1u << 16;
// Depth 3D only (never overlaps `near_mm = flags >> 17`, which is AER/AFW only).
static const uint F_D3D_PRIOR      = 1u << 17;

// Each eye's share of the disparity: +-0.5 normally; the aiming eye (VIVR) moves the split so one
// eye gets 0 (the game's own camera, sights aligned) and the other the whole parallax.
float eye_fac(int e)
{
    return (e == 0 ? 0.5 : -0.5) + aim_shift;
}

float2 unpack_h2(uint v)
{
    return float2(f16tof32(v & 0xffffu), f16tof32(v >> 16));
}

static const uint F_PREDICT = 1u << 15;
static const uint F_HYBRID = 1u << 13;
static const uint F_FOLLOW = 1u << 14;
static const uint F_AFW = 1u << 12;
Texture2D<float4> motion_tex : register(t5);
Texture2D<float> old_dep : register(t6);
Texture2D<float4> real_l : register(t7);
Texture2D<float4> real_r : register(t8);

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

static const float2 RETICLE_HALF = float2(0.045, 0.08);
static const float2 SPLIT_RETICLE_HALF = float2(0.018, 0.032);

// Probes 24 dense points (~24 px spacing at 4K) just outside the tight 138x138 px
// `SPLIT_RETICLE_HALF` box. Returns true when the perimeter has low, uniform alpha
// (`a_max < 0.50` and `a_max - a_min < 0.08`), meaning any visible pixels inside are
// an isolated center aiming dot/crosshair/hit-marker (even over a faint ADS vignette)
// rather than a nearby interaction prompt (`[Δ] PICK UP`), wide banner, or sniper scope.
bool is_isolated_center_reticle(out float4 bg_sample)
{
    static const float2 P = float2(0.019, 0.034);
    float a_max = 0.0;
    float a_min = 1.0;
    bg_sample = float4(0.0, 0.0, 0.0, 0.0);
    [unroll] for (int ix = -3; ix <= 3; ++ix)
    {
        float dx = (float)ix * (P.x / 3.0);
        float4 st = ui_tex.SampleLevel(lin_clamp, float2(0.5 + dx, 0.5 - P.y), 0.0);
        float4 sb = ui_tex.SampleLevel(lin_clamp, float2(0.5 + dx, 0.5 + P.y), 0.0);
        a_max = max(a_max, max(st.a, sb.a));
        if (st.a < a_min) { a_min = st.a; bg_sample = st; }
        if (sb.a < a_min) { a_min = sb.a; bg_sample = sb; }
    }
    [unroll] for (int iy = -2; iy <= 2; ++iy)
    {
        float dy = (float)iy * (P.y / 3.0);
        float4 sl = ui_tex.SampleLevel(lin_clamp, float2(0.5 - P.x, 0.5 + dy), 0.0);
        float4 sr = ui_tex.SampleLevel(lin_clamp, float2(0.5 + P.x, 0.5 + dy), 0.0);
        a_max = max(a_max, max(sl.a, sr.a));
        if (sl.a < a_min) { a_min = sl.a; bg_sample = sl; }
        if (sr.a < a_min) { a_min = sr.a; bg_sample = sr; }
    }
    return a_max < 0.50 && (a_max - a_min) < 0.08;
}

// Detects horizontal full-width black cinematic letterbox bars (both solid and fading in/out)
// while leaving centered subtitles and opaque full-screen menus (`mid.a >= 0.50`) intact.
bool is_letterbox_bar(float2 ui_uv, float4 h)
{
    if (h.a <= 0.05 || max(h.r, max(h.g, h.b)) >= 0.025)
        return false;
    float4 pl0 = ui_tex.SampleLevel(lin_clamp, float2(0.08, ui_uv.y), 0.0);
    float4 pl1 = ui_tex.SampleLevel(lin_clamp, float2(0.28, ui_uv.y), 0.0);
    float4 pl2 = ui_tex.SampleLevel(lin_clamp, float2(0.36, ui_uv.y), 0.0);
    float4 pr0 = ui_tex.SampleLevel(lin_clamp, float2(0.64, ui_uv.y), 0.0);
    float4 pr1 = ui_tex.SampleLevel(lin_clamp, float2(0.72, ui_uv.y), 0.0);
    float4 pr2 = ui_tex.SampleLevel(lin_clamp, float2(0.92, ui_uv.y), 0.0);
    float4 mid = ui_tex.SampleLevel(lin_clamp, float2(0.50, 0.50), 0.0);
    bool left_blk  = (pl0.a > 0.05 && max(pl0.r, max(pl0.g, pl0.b)) < 0.025)
                  || (pl1.a > 0.05 && max(pl1.r, max(pl1.g, pl1.b)) < 0.025)
                  || (pl2.a > 0.05 && max(pl2.r, max(pl2.g, pl2.b)) < 0.025);
    bool right_blk = (pr0.a > 0.05 && max(pr0.r, max(pr0.g, pr0.b)) < 0.025)
                  || (pr1.a > 0.05 && max(pr1.r, max(pr1.g, pr1.b)) < 0.025)
                  || (pr2.a > 0.05 && max(pr2.r, max(pr2.g, pr2.b)) < 0.025);
    return left_blk && right_blk && mid.a < 0.50;
}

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

float afw_z(float d)
{
    float standard = near_z * far_z / max(far_z - d * (far_z - near_z), 1e-6);
    return (flags & F_DEPTH_INVERTED) != 0u ? near_z / max(d, 1e-6) : standard;
}

// Invert the fresh-to-other-eye disparity, then follow the game's backward
// flow into the actual previous eye. Flow already includes the eye offset
// and camera rotation. Never apply the stale quaternion a second time.
void afw_gather(int e, inout float2 q, inout int source_eye)
{
    float2 size = float2(src_w, src_h);
    float baseline_px = (e == 0 ? -1.0 : 1.0) * afw_baseline * size.x / (2.0 * tw);
    float2 fresh = q;
    [unroll]
    for (int i = 0; i < 2; ++i)
    {
        float z = afw_z(dep.Load(int3(texel_at(fresh), 0)));
        fresh.x = q.x + clamp(baseline_px / z, -0.15 * size.x, 0.15 * size.x);
    }
    int2 p = texel_at(fresh);
    float z = afw_z(dep.Load(int3(p, 0)));
    // No fresh correspondence at a stereo occlusion or outside the frustum.
    if (any(fresh < 0) || any(fresh >= size)) return;
    if (abs(fresh.x - q.x - baseline_px / z) > 2.0)
    {
        if ((flags & F_HYBRID) == 0u) return;
        // A disparity discontinuity can make the inverse lookup jump between
        // near and far surfaces. Keep the actual other eye where it has a
        // matching background. Otherwise borrow the far side of this edge.
        float oldZ=afw_z(old_dep.Load(int3(texel_at(q),0)));
        float2 donor=fresh;
        float farZ=z;
        [unroll] for(int j=0;j<4;j++) {
            float2 probe=clamp(lerp(q,fresh,float(j)/3.0),0,size-1);
            float wz=afw_z(dep.Load(int3(texel_at(probe),0)));
            if(wz>farZ) {farZ=wz; donor=probe;}
        }
        if(oldZ<0.88*farZ && abs(donor.x-q.x-baseline_px/farZ)<12.0) {
            source_eye=1-e;
            q=donor;
        }
        return;
    }

    // AER uses the two Depth 3D-only offsets for the full-precision XY motion scale.
    float2 flow = motion_tex.Load(int3(p, 0)).xy * float2(conv_px, aim_shift) * float2(sx, sy);
    float2 prev = fresh + flow;
    if (all(isfinite(flow)) && all(abs(flow) < size * 0.25) && all(prev >= 0) && all(prev < size))
    {
        float old_z = afw_z(old_dep.Load(int3(texel_at(prev), 0)));
        if (abs(old_z - z) < max(0.05, 0.12 * z) && dot(flow, flow) > 0.0001)
        {
            q = prev;
            return;
        }
    }
    // A newly visible surface has no usable history. Sample current color.
    source_eye = 1 - e;
    q = fresh;
}

// Soft compression knee above 72% of `cap`: keeps mid/far stereo physically linear while
// preserving relative 3D thickness on very close objects (hands, fingers, weapon grips,
// steering wheels) instead of flattening everything closer than `k / cap` into a cutout.
float soft_cap_disparity(float raw_d)
{
    if (raw_d <= 0.0)
        return 0.0;
    float knee = cap * 0.72;
    if (raw_d <= knee)
        return raw_d;
    float room = max(cap - knee, 1e-4);
    float ex = raw_d - knee;
    return knee + room * (ex / (ex + room));
}

// Reversed-Z (the title default): z = near / d, so k / z = k * d / near.
// Standard-Z fallback: linearize from [0, 1] using near_z, far_z.
// Reads the exact center depth texel rather than dilating a 2x2 foreground max:
// dilating max depth fattens silhouettes by ~1.7x output pixels at Balanced scale,
// dragging foreground disparity onto background pixels and causing halo/double edges.
float texel_disparity(int2 r)
{
    if ((flags & F_FLAT) != 0u || k <= 0.0)
        return 0.0;
    int2 last = int2((int)rw - 1, (int)rh - 1);
    int2 r0 = clamp(r, int2(0, 0), last);
    float d = dep.Load(int3(r0, 0)).x;
    if ((flags & F_DEPTH_INVERTED) != 0u)
    {
        if (d <= 1e-7)
            return 0.0;
        return soft_cap_disparity(k * d / max(near_z, 1e-4));
    }
    else
    {
        if (d >= 0.999999)
            return 0.0;
        float denom = max(far_z - d * (far_z - near_z), 1e-4);
        float z = (near_z * far_z) / denom;
        return soft_cap_disparity(k / max(z, near_z));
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
    // Footprint-aware supersampling (up to 4x4) when multiple source pixels fall inside
    // one headset eye pixel (wide FOV edges or high resolutions), eliminating shimmer.
    float m = max(spp.x, spp.y);
    if (m > 1.25)
    {
        uint n = (uint)clamp(ceil(m), 2.0, 4.0);
        float4 acc = 0.0;
        float inv_n = 1.0 / (float)n;
        [loop]
        for (uint j = 0; j < n; ++j)
        {
            [loop]
            for (uint i = 0; i < n; ++i)
            {
                float2 o = (float2((float)i + 0.5, (float)j + 0.5) * inv_n - 0.5) * spp;
                acc += frame_at_eye(e, q + o);
            }
        }
        return acc * (inv_n * inv_n);
    }
    if ((flags & F_CATMULL_ROM) != 0u)
    {
        // Guard Catmull-Rom against ringing across depth silhouettes in Depth 3D mode.
        if ((flags & (F_FLAT | F_AER)) == 0u && k > 0.0)
        {
            float dc = dmap_srv.Load(int3(texel_at(q), 0)).x;
            float dg = max(
                max(
                    abs(dmap_srv.Load(int3(texel_at(q + float2(1.5, 0.0)), 0)).x - dc),
                    abs(dmap_srv.Load(int3(texel_at(q - float2(1.5, 0.0)), 0)).x - dc)
                ),
                max(
                    abs(dmap_srv.Load(int3(texel_at(q + float2(0.0, 1.5)), 0)).x - dc),
                    abs(dmap_srv.Load(int3(texel_at(q - float2(0.0, 1.5)), 0)).x - dc)
                )
            );
            if (dg > 1.5)
                return frame_at_eye(e, q);
        }
        return catmull_rom_eye(e, q);
    }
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
        float2 sh = eye_fac(e) * (d - conv_px) * bl;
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
float2 translated_sample(int e, float2 q0, float2 q)
{
    // AFW already aligns the pair. Translating it again with just the fresh
    // eye's depth duplicates silhouettes and shifts repeated frames as they age.
    // Keep rotational OpenXR timewarp and the legacy non-AFW stereo path.
    if ((flags & (F_AER | F_AFW)) == F_AER)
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
    return q;
}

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
    // Keep the unwarped ray (before per-eye AER `asw_qr` and `F_PREDICT`) for the shared
    // `ui_tex` plane so HUD and button prompts never split/double across eyes on head turns.
    float3 wr_ui = wr;
    if ((flags & (F_AER | F_AFW)) == F_AER && e == (int)asw_stale && asw_qr_w < 0.999999)
    {
        wr = q_rotate(float4(asw_qr_x, asw_qr_y, asw_qr_z, asw_qr_w), wr);
    }

    if (wr.z > -1e-4)
    {
        write_eye(e, op, float4(0.0, 0.0, 0.0, 1.0));
        return;
    }

    if ((flags & F_PREDICT) != 0u)
    {
        // Only game-camera rotation. Runtime timewarp still owns head movement.
        float3 delta = float3(asw_rx,asw_ry,0);
        wr += float3(-wr.z * delta.xy, dot(wr.xy,delta.xy));
    }
    float2 t = float2(wr.x, -wr.y) / max(-wr.z, 1e-6);
    float eff_tw = (clamp_tw > 0.01) ? min(tw, clamp_tw) : tw;
    float eff_th = (clamp_th > 0.01) ? min(th, clamp_th) : th;
    if (abs(t.x) >= eff_tw || abs(t.y) >= eff_th)
    {
        // Fill any rolled corner pixels with the same soft ambient color so opaque Layer 1
        // transitions seamlessly into the 16-deg Layer 0 background with zero black slivers.
        if ((flags & F_AMBIENT_FILL) != 0u)
        {
            float2 ct = clamp(t, float2(-eff_tw, -eff_th), float2(eff_tw, eff_th));
            float2 uv = clamp(float2(0.5 + ct.x / (2.0 * tw), 0.5 + ct.y / (2.0 * th)), 0.04, 0.96);
            float2 over = max(abs(t) - float2(eff_tw, eff_th), 0.0);
            float over_ang = length(over / (1.0 + ct * ct));
            // 3x slower angular falloff and higher floor so ambient fill reaches far into the periphery.
            float atten = max(exp(-over_ang * 0.14) * 0.88, 0.45);
            int se = ((flags & F_AER) != 0u) ? e : 0;
            float2 dims = float2((float)src_w, (float)src_h);
            float2 px_uv = uv * dims;
            float r1 = max(24.0, dims.y * 0.022);
            float r2 = r1 * 2.0; // ~144-156 px at 3552p (3x previous 48 px blur radius)
            float2 hi = max(dims - 1.0, 0.0);
            float3 amb = (
                frame_at_eye(se, px_uv).rgb +
                frame_at_eye(se, clamp(px_uv + float2(-r1, 0.0), 0.0, hi)).rgb +
                frame_at_eye(se, clamp(px_uv + float2( r1, 0.0), 0.0, hi)).rgb +
                frame_at_eye(se, clamp(px_uv + float2(0.0, -r1), 0.0, hi)).rgb +
                frame_at_eye(se, clamp(px_uv + float2(0.0,  r1), 0.0, hi)).rgb +
                frame_at_eye(se, clamp(px_uv + float2(-r2, -r2), 0.0, hi)).rgb +
                frame_at_eye(se, clamp(px_uv + float2( r2, -r2), 0.0, hi)).rgb +
                frame_at_eye(se, clamp(px_uv + float2(-r2,  r2), 0.0, hi)).rgb +
                frame_at_eye(se, clamp(px_uv + float2( r2,  r2), 0.0, hi)).rgb
            ) * (1.0 / 9.0);
            if ((flags & F_HDR) != 0u)
                amb = hdr_to_sdr(amb);
            if (gamma_lift > 1.001)
                amb = pow(max(amb, 0.0), 1.0 / gamma_lift);
            amb = saturate(amb * atten);
            if ((flags & F_OUT_LINEAR) != 0u)
            {
                amb = lerp(amb / 12.92, pow((amb + 0.055) / 1.055, 2.4), step(0.04045, amb));
            }
            write_eye(e, op, float4(amb, 1.0));
            return;
        }
        write_eye(e, op, float4(0.0, 0.0, 0.0, 1.0));
        return;
    }

    float edge = 1.0;
    if (edge_fade > 0.0 && (flags & F_AMBIENT_FILL) == 0u)
    {
        // Fast exact-derivative angular edge fade on floating screens; immersive mode
        // transitions directly into the ambient peripheral fill without a black seam.
        float fade_tx = edge_fade * (1.0 + eff_tw * eff_tw);
        float fade_ty = edge_fade * (1.0 + eff_th * eff_th);
        edge = smoothstep(0.0, fade_tx, eff_tw - abs(t.x)) *
               smoothstep(0.0, fade_ty, eff_th - abs(t.y));
    }

    float e2s = (float)src_w / (float)eye_w;
    float s2e = (float)eye_w / (float)src_w;
    float sy2e = (float)eye_h / (float)src_h;
    float fe = -eye_fac(e);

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

        // 1. Halo-free epipolar search along the disparity ray with tighter sampling +
        //    bracketed bisection so thin silhouettes (hair, arms, pillars, fences) never
        //    slip between coarse steps or pull foreground color into disoccluded gaps.
        const int STEPS = 44;
        const float step_px = max(cap, 1.0) / (float)STEPS;
        const float near_enough = step_px * 0.5 + 0.5;
        float best_d = -1.0;
        float best_m = ex;
        bool behind_seen = false;
        float behind_m = ex;
        float behind_d = 0.0;
        float prev_t = 0.0;
        float prev_sd = disparity_at(q0 - fe * conv_px * dv);
        [loop]
        for (int ks = 0; ks <= STEPS; ++ks)
        {
            float t_d = step_px * (float)ks;
            float sm = ex + fe * (t_d - conv_px);
            float sd = disparity_at(q0 + (sm - ex) * dv);
            if (abs(sd - t_d) <= near_enough && sd > best_d)
            {
                best_d = sd;
                best_m = sm;
            }
            if (!behind_seen && sd < t_d - near_enough)
            {
                behind_seen = true;
                // 5-step bisection between the previous sample and this background sample
                // to pinpoint the clean background side of the disocclusion boundary.
                float lo = prev_t;
                float hi = t_d;
                [unroll]
                for (int bi = 0; bi < 5; ++bi)
                {
                    float mid = 0.5 * (lo + hi);
                    float md = disparity_at(q0 + (fe * (mid - conv_px)) * dv);
                    if (md < mid - 0.5)
                        hi = mid;
                    else
                        lo = mid;
                }
                float b_base = ex + fe * (hi - conv_px);
                // Sample 2 px further into background (min of 3 probes) to clear AA/DLSS fringe.
                float d_a = disparity_at(q0 + (b_base + fe * 2.0 - ex) * dv);
                float d_b = disparity_at(q0 + (b_base + fe * 3.5 - ex) * dv);
                float d_c = disparity_at(q0 + (b_base + fe * 5.0 - ex) * dv);
                behind_m = b_base + fe * 2.0;
                behind_d = d_a;
                if (d_b < behind_d) { behind_d = d_b; behind_m = b_base + fe * 3.5; }
                if (d_c < behind_d) { behind_d = d_c; behind_m = b_base + fe * 5.0; }
            }
            prev_t = t_d;
            prev_sd = sd;
        }
        if (best_d >= 0.0)
        {
            // Sub-pixel fixed-point refinement so smooth slopes (ground/roads) never stair-step.
            // Clamped within `step_px + 0.75` so it never jumps across a foreground edge.
            float s = best_m;
            [unroll]
            for (int ri = 0; ri < 4; ++ri)
            {
                float sd = disparity_at(q0 + (s - ex) * dv);
                float next_m = ex + fe * (sd - conv_px);
                if (abs(next_m - best_m) > step_px + 0.75)
                    break;
                s = next_m;
                best_d = sd;
            }
            mm = s;
            shown = best_d;
        }
        else if (behind_seen)
        {
            // Disoccluded gap: stretch the clean background surface behind the gap
            // (never a copy of the near foreground edge, eliminating halos around people!).
            mm = behind_m;
            shown = behind_d;
            hole = (fe >= 0.0) ? 1.0 : -1.0;
            hole_far_d = behind_d;
            hole_cut = behind_d + 1.0;
            hole_d = 0.0;
        }
        else
        {
            // Smooth fallback fixed-point iteration when no hit/gap was bracketed.
            float s = ex;
            float sd = disparity_at(q0);
            [unroll]
            for (int fi = 0; fi < 4; ++fi)
            {
                s = ex + fe * (sd - conv_px);
                sd = disparity_at(q0 + (s - ex) * dv);
            }
            mm = s;
            shown = sd;
        }
        // 2. Foreground occlusion check from phase 0's splat marks (strict 1.0 px check so
        //    splatted edges never overwrite clean disoccluded background pixels).
        if (landed > shown + 0.5)
        {
            float pl = ex + fe * (landed - conv_px);
            if (abs(disparity_at(q0 + (pl - ex) * dv) - landed) <= 1.0)
            {
                mm = pl;
                hole = 0.0;
            }
        }
    }

    float2 q = q0 + (mm - ex) * dv;
    q = translated_sample(e, q0, q);
    if ((flags & F_PREDICT) != 0u)
    {
        // Conservative inverse reprojection. Taper close to silhouettes to
        // avoid dragging foreground into a different depth layer.
        float z = afw_z(dep.Load(int3(texel_at(q),0)));
        float2 proj = float2(t.x,-t.y);
        float2 move = (float2(asw_lx,asw_ly) - proj*asw_lz) / max(z+asw_lz,0.65);
        float2 delta = clamp(move*float2(src_w/(2*tw),-float(src_h)/(2*th)),-48.,48.);
        float other = afw_z(dep.Load(int3(texel_at(q+delta),0)));
        q += delta * (1-smoothstep(0.08,0.35,abs(z-other)/max(z,0.01)));
    }
    int source_eye = e;
    if ((flags & F_AFW) != 0u && e == (int)asw_stale)
        afw_gather(e, q, source_eye);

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
        float bg_cut = hole_far_d + 1.0;
        float4 sum = 0.0;
        float wsum = 0.0;
        static const float offs[5] = { 2.5, 5.5, 10.0, 16.0, 24.0 };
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
            float2 pb = q0 + (mm + hole * (hole_d + 4.5) - ex) * dv;
            float2 pu = pb + 3.0 * across;
            float2 pd = pb - 3.0 * across;
            if (disparity_at(pu) <= bg_cut) { sum += frame_at(pu) * 0.15; wsum += 0.15; }
            if (disparity_at(pd) <= bg_cut) { sum += frame_at(pd) * 0.15; wsum += 0.15; }
            c = sum / wsum;
        }
        else
        {
            // Vertical fallback first for thin/diagonal edges (A-pillars, poles, hair):
            // avoids horizontal smears when no close horizontal background donor is found.
            bool v_hit = false;
            float4 found_bg = frame_at(q0 + (mm + hole * (hole_d + 28.0) - ex) * dv);
            static const float voffs[5] = { 3.0, 6.0, 12.0, 20.0, 32.0 };
            [unroll]
            for (int vi = 0; vi < 5; ++vi)
            {
                float2 pvu = q + across * voffs[vi];
                if (disparity_at(pvu) <= hole_cut)
                {
                    found_bg = frame_at(pvu);
                    v_hit = true;
                    break;
                }
                float2 pvd = q - across * voffs[vi];
                if (disparity_at(pvd) <= hole_cut)
                {
                    found_bg = frame_at(pvd);
                    v_hit = true;
                    break;
                }
            }
            if (!v_hit)
            {
                // Fallback: march further outward into true background (up to 60 px) so we NEVER
                // fall back to `frame_at(q)` on the foreground person (which causes a double image!).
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
            }
            c = found_bg;
        }
        // Hole-only previous-frame background reuse (zero cost on non-hole pixels, zero extra VRAM):
        // in Depth 3D mode (`F_D3D_PRIOR`), `src_r` (t4) holds the previous frame color and `old_dep`
        // (t6) holds the previous frame depth. Only accept when the prior depth matches the clean
        // background depth AND the color stays reasonably close to our spatial background donor.
        if ((flags & (F_D3D_PRIOR | F_AER)) == F_D3D_PRIOR && hole_far_d > 0.0)
        {
            float expected_d = ((flags & F_DEPTH_INVERTED) != 0u)
                ? hole_far_d * max(near_z, 1e-4) / max(k, 1e-4)
                : (far_z * max(k - hole_far_d * near_z, 1e-4)) / max(k * (far_z - near_z), 1e-4);
            float prev_d = old_dep.Load(int3(texel_at(q0), 0)).x;
            float d_tol = max(1e-5, expected_d * 0.08);
            if (abs(prev_d - expected_d) <= d_tol)
            {
                float2 p_uv = q0 / float2((float)src_w, (float)src_h);
                float4 prev_c = src_r.SampleLevel(lin_clamp, p_uv, 0.0);
                float3 cd = prev_c.rgb - c.rgb;
                float diff2 = dot(cd, cd);
                float w = 0.85 * (1.0 - smoothstep(0.04, 0.20, diff2));
                c.rgb = lerp(c.rgb, prev_c.rgb, w);
            }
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
        c = frame_fine_eye(source_eye, q, spp);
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
                float3 nn = frame_at_eye(source_eye, q - float2(0.0, st.y)).rgb;
                float3 so = frame_at_eye(source_eye, q + float2(0.0, st.y)).rgb;
                float3 we = frame_at_eye(source_eye, q - float2(st.x, 0.0)).rgb;
                float3 ea = frame_at_eye(source_eye, q + float2(st.x, 0.0)).rgb;
                float3 mn = min(c.rgb, min(min(nn, so), min(we, ea)));
                float3 mx = max(c.rgb, max(max(nn, so), max(we, ea)));
                float3 amp = sqrt(saturate(min(mn, 1.0 - mx) / max(mx, 1e-5)));
                float3 wgt = amp * (-1.0 / lerp(8.0, 5.0, saturate(edge_sharp)));
                c.rgb = saturate((c.rgb + (nn + so + we + ea) * wgt) / (1.0 + 4.0 * wgt));
            }
        }
    }

    // Both real and generated AFW outputs use the same raw per-eye foreground.
    // Include both silhouettes plus a 4-render-texel (~7-8 output px) guard band so
    // fine arm hair and alpha-tested fringes outside the opaque arm depth stay intact.
    uint near_mm = flags >> 17;
    [branch] if (near_mm != 0u) {
        static const int2 NEAR12[12] = {
            int2(-2,0), int2(2,0), int2(0,-2), int2(0,2),
            int2(-4,0), int2(4,0), int2(0,-4), int2(0,4),
            int2(-3,-3), int2(3,-3), int2(-3,3), int2(3,3)
        };
        int2 p = texel_at(q);
        float z = max(dep.Load(int3(p,0)), old_dep.Load(int3(p,0)));
        float threshold = near_z * 1000.0 / float(near_mm);
        [unroll] for (int i=0; i<12; ++i) {
            int2 tap = clamp(p + NEAR12[i], 0, int2(rw,rh)-1);
            z = max(z,max(dep.Load(int3(tap,0)),old_dep.Load(int3(tap,0))));
        }
        [branch] if (z >= threshold) {
            float2 uv = q / float2(src_w,src_h);
            c = e == 0 ? real_l.SampleLevel(lin_clamp,uv,0) : real_r.SampleLevel(lin_clamp,uv,0);
        }
    }

    if ((flags & F_HDR) != 0u)
        c.rgb = hdr_to_sdr(c.rgb);

    if (gamma_lift > 1.001)
        c.rgb = pow(max(c.rgb, 0.0), 1.0 / gamma_lift);

    c.rgb *= edge;

    // Composite separate UI plane (if larp captured one) at zero disparity, scaled inward toward
    // the center of the FOV by `ui_scale` so minimap, health, subtitles, and prompts sit inside
    // the headset's sweet spot. When the main HUD is submitted on its own 3D OpenXR quad layer
    // (`F_HAS_UI == 0 && F_FOLLOW != 0`), composite ONLY the isolated center aiming reticle here
    // so head-tracked / gamepad aiming stays dead-locked to the camera's true line of fire.
    if ((flags & (F_HAS_UI | F_FOLLOW)) != 0u && wr_ui.z < -1e-4)
    {
        float2 t_ui = float2(wr_ui.x, -wr_ui.y) / max(-wr_ui.z, 1e-6);
        uint ui_w, ui_h;
        ui_tex.GetDimensions(ui_w, ui_h);
        float ui_aspect = max((float)ui_w, 1.0) / max((float)ui_h, 1.0);
        float scene_aspect = tw / max(th, 1e-6);
        // Fit the UI plane's native aspect ratio (16:9) inside the scene's tangent box (tw, th)
        // so non-16:9 headset resolutions (1.08:1, 4:3, 1:1) never squish HUD/prompts/menus.
        float2 ui_t = (scene_aspect < ui_aspect)
            ? float2(tw, tw / ui_aspect)
            : float2(th * ui_aspect, th);
        float2 raw_uv = (t_ui / ui_t + 1.0) * 0.5;
        if ((flags & F_HAS_UI) != 0u)
        {
            // Place the HUD/prompts at ~2.5 m convergence during immersive 3D gameplay instead of
            // optical infinity so eyes fuse button prompts cleanly near close-up doors/NPCs/cars.
            if ((flags & F_AMBIENT_FILL) != 0u && eye_half > 1e-4)
            {
                t_ui.x += ((e == 0) ? -eye_half : eye_half) / 2.5;
                raw_uv = (t_ui / ui_t + 1.0) * 0.5;
            }
            float2 ui_uv = (flags & F_FOLLOW) != 0u ? raw_uv - unpack_h2(asuint(ui_scale))
                : (raw_uv - 0.5) / max(ui_scale, 0.25) + 0.5;
            if (ui_uv.x >= 0.0 && ui_uv.x <= 1.0 && ui_uv.y >= 0.0 && ui_uv.y <= 1.0)
            {
                float4 h = ui_tex.SampleLevel(lin_clamp, ui_uv, 0.0);
                // The native marker includes translucent outlines and moving ticks.
                // Cut the central HUD patch only while drawing its replacement.
                if ((flags & F_HIDE_UI_CENTER) != 0u && all(abs(ui_uv - 0.5) < RETICLE_HALF))
                    h = 0.0;
                if (is_letterbox_bar(ui_uv, h))
                    h = 0.0;
                c.rgb = c.rgb * (1.0 - h.a) + h.rgb;
            }
        }
        else if ((flags & F_HIDE_UI_CENTER) == 0u)
        {
            // Split-Reticle mode: main HUD lives on the 3D OpenXR quad; keep only the isolated
            // center aiming dot/crosshair dead-locked on camera center at `ui_scale` pinpoint size.
            float2 ui_uv = (raw_uv - 0.5) / max(ui_scale, 0.25) + 0.5;
            if (all(abs(ui_uv - 0.5) < SPLIT_RETICLE_HALF))
            {
                float4 bg_sample;
                if (is_isolated_center_reticle(bg_sample))
                {
                    float4 h = ui_tex.SampleLevel(lin_clamp, ui_uv, 0.0);
                    if (h.a > bg_sample.a + 0.01)
                        c.rgb = c.rgb * (1.0 - h.a) + h.rgb;
                }
            }
        }
    }

    // VR hand markers (VIVR M3a): a sphere at each tracked controller and a 15 cm pointer along the
    // right hand's aim, drawn in this eye's own view (eye at -/+ eye_half on the head's x axis).
    if ((flags & F_HANDS) != 0u)
    {
        float3 eye_o = float3(e == 0 ? -eye_half : eye_half, 0.0, 0.0);
        float2 px = ray.xy; // this pixel's tangent (ray.z = -1)
        float2 rcxy = unpack_h2(hand_r0);
        float2 rz_tx = unpack_h2(hand_r1);
        float2 tyz = unpack_h2(hand_r2);
        float3 rc = float3(rcxy, rz_tx.x) - eye_o;
        float3 rt = float3(rz_tx.y, tyz.x, tyz.y) - eye_o;
        float2 lcxy = unpack_h2(hand_l0);
        float3 lc = float3(lcxy, unpack_h2(hand_l1).x) - eye_o;
        float cover = 0.0;
        float rim = 0.0;
        [unroll]
        for (int hi = 0; hi < 2; ++hi)
        {
            float3 c3 = hi == 0 ? rc : lc;
            if (c3.z < -0.05)
            {
                float2 ct = c3.xy / -c3.z;
                float rad = 0.022 / -c3.z;
                float dd = length(px - ct);
                cover = max(cover, 1.0 - smoothstep(rad * 0.80, rad, dd));
                rim = max(rim, smoothstep(rad * 0.55, rad * 0.80, dd) * (1.0 - smoothstep(rad * 0.80, rad, dd)));
            }
        }
        if (rc.z < -0.05 && rt.z < -0.05)
        {
            float2 a2 = rc.xy / -rc.z;
            float2 b2 = rt.xy / -rt.z;
            float2 ab = b2 - a2;
            float u = saturate(dot(px - a2, ab) / max(dot(ab, ab), 1e-10));
            float zl = lerp(-rc.z, -rt.z, u);
            float wl = 0.004 / max(zl, 0.05);
            float dl = length(px - (a2 + ab * u));
            cover = max(cover, 1.0 - smoothstep(wl * 0.6, wl, dl));
        }
        if (cover > 0.0)
        {
            float3 tint = lerp(float3(0.20, 0.85, 1.00), float3(0.05, 0.25, 0.35), rim);
            c.rgb = lerp(c.rgb, tint, cover * 0.85);
        }
    }

    // Stereo display marker, with a narrow dark outline.
    if ((flags & F_RETICLE) != 0u)
    {
        float eye_conv = (e == 0 ? 0.0026 : -0.0026);
        float2 dp = float2(t.x, -t.y) - float2(reticle_tx + eye_conv, reticle_ty);
        float r = length(dp);
        if (r < 0.0018)
            c.rgb = float3(1.0, 0.025, 0.025);
        else if (r < 0.0026)
            c.rgb *= 0.20;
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

// ---------------------------------------------------------------------------
// Phase 3: Prepare the 3D OpenXR HUD / Menu quad swapchain (`eye_l` u2).
// - Gameplay HUD mode (`F_HAS_UI == 0`): copies `ui_tex` (t2) with transparency, strips
//   cinematic black letterbox bars, and masks out the center aiming reticle when either
//   motion-aim (`F_HIDE_UI_CENTER`) or Split-Reticle (`F_FOLLOW`) is active.
// - 3D Menu / Map Panel mode (`F_HAS_UI != 0`): composites `src` (t0, HDR->SDR + gamma)
//   and `ui_tex` (t2, if bound) at matching UV into an opaque 4K 3D panel so Pause Menu,
//   Main Menu, and 3D Pause Map terrain + blips stay 100% aligned and razor-sharp.
// ---------------------------------------------------------------------------
[numthreads(8, 8, 1)]
void CS_HudQuad(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= eye_w || tid.y >= eye_h)
        return;

    float2 uv = (float2(tid.xy) + 0.5) / float2(eye_w, eye_h);

    if ((flags & F_HAS_UI) != 0u)
    {
        float2 src_uv = uv;
        bool in_src = true;
        if ((flags & F_FLAT) != 0u)
        {
            // Photo Studio mode: preserve `src`'s native aspect (pillarbox/letterbox inside the
            // 16:9 panel) so the live viewfinder has zero stretch and matches saved PNGs 1:1.
            uint sw, sh;
            src.GetDimensions(sw, sh);
            float src_aspect = float(max(sw, 1u)) / float(max(sh, 1u));
            float dst_aspect = float(max(eye_w, 1u)) / float(max(eye_h, 1u));
            if (src_aspect < dst_aspect - 0.01)
            {
                src_uv.x = (uv.x - 0.5) * (dst_aspect / src_aspect) + 0.5;
                in_src = (src_uv.x >= 0.0 && src_uv.x <= 1.0);
            }
            else if (src_aspect > dst_aspect + 0.01)
            {
                src_uv.y = (uv.y - 0.5) * (src_aspect / dst_aspect) + 0.5;
                in_src = (src_uv.y >= 0.0 && src_uv.y <= 1.0);
            }
        }
        float4 c = in_src ? src.SampleLevel(lin_clamp, src_uv, 0.0) : float4(0.0, 0.0, 0.0, 1.0);
        if (in_src)
        {
            if ((flags & F_HDR) != 0u)
                c.rgb = hdr_to_sdr(c.rgb);
            if (gamma_lift > 1.001)
                c.rgb = pow(max(c.rgb, 0.0), 1.0 / gamma_lift);
        }
        uint ui_w, ui_h;
        ui_tex.GetDimensions(ui_w, ui_h);
        if (ui_w > 1u && ui_h > 1u)
        {
            float4 h = ui_tex.SampleLevel(lin_clamp, uv, 0.0);
            c.rgb = c.rgb * (1.0 - h.a) + h.rgb;
        }
        if ((flags & F_OUT_LINEAR) != 0u)
        {
            float3 s = saturate(c.rgb);
            c.rgb = lerp(s / 12.92, pow((s + 0.055) / 1.055, 2.4), step(0.04045, s));
        }
        eye_l[tid.xy] = float4(saturate(c.rgb), 1.0);
        return;
    }

    float4 h = ui_tex.SampleLevel(lin_clamp, uv, 0.0);

    if ((flags & F_HIDE_UI_CENTER) != 0u && all(abs(uv - 0.5) < RETICLE_HALF))
    {
        h = 0.0;
    }
    else if ((flags & F_FOLLOW) != 0u && all(abs(uv - 0.5) < SPLIT_RETICLE_HALF))
    {
        float4 bg_sample;
        if (is_isolated_center_reticle(bg_sample))
            h = bg_sample;
    }

    if (is_letterbox_bar(uv, h))
        h = 0.0;

    if ((flags & F_OUT_LINEAR) != 0u && h.a > 1e-4)
    {
        float3 s = saturate(h.rgb / h.a);
        float3 lin = lerp(s / 12.92, pow((s + 0.055) / 1.055, 2.4), step(0.04045, s));
        h.rgb = lin * h.a;
    }

    eye_l[tid.xy] = saturate(h);
}
