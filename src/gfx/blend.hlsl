// Wallpaper Engine layer colour blend modes (colorBlendMode 1..31), applied against a copy
// of what is already on screen. Formulas follow WE's common_blending.h.
cbuffer CB : register(b0)
{
    float4 m0;
    float4 m1;
    float4 uvr;
    float4 tint;
    float4 p0;   // x = mode, y = 1/screen width, z = 1/screen height
    float4 p1;
    float4 p2;
};

struct VSO
{
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

Texture2D layerTex : register(t0);
Texture2D screenTex : register(t1);
SamplerState s0 : register(s0);

float3 lum3(float3 c) { return dot(c, float3(0.3, 0.59, 0.11)); }

float3 rgb2hsl(float3 c)
{
    float mx = max(c.r, max(c.g, c.b)), mn = min(c.r, min(c.g, c.b));
    float l = (mx + mn) * 0.5, d = mx - mn, h = 0, s = 0;
    if (d > 1e-5)
    {
        s = l > 0.5 ? d / (2.0 - mx - mn) : d / (mx + mn);
        if (mx == c.r) h = (c.g - c.b) / d + (c.g < c.b ? 6.0 : 0.0);
        else if (mx == c.g) h = (c.b - c.r) / d + 2.0;
        else h = (c.r - c.g) / d + 4.0;
        h /= 6.0;
    }
    return float3(h, s, l);
}

float hue2rgb(float p, float q, float t)
{
    t = frac(t);
    if (t < 1.0 / 6.0) return p + (q - p) * 6.0 * t;
    if (t < 0.5) return q;
    if (t < 2.0 / 3.0) return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
    return p;
}

float3 hsl2rgb(float3 h)
{
    if (h.y <= 0) return h.zzz;
    float q = h.z < 0.5 ? h.z * (1.0 + h.y) : h.z + h.y - h.z * h.y;
    float p = 2.0 * h.z - q;
    return float3(hue2rgb(p, q, h.x + 1.0 / 3.0), hue2rgb(p, q, h.x), hue2rgb(p, q, h.x - 1.0 / 3.0));
}

float ovl(float a, float b) { return a < 0.5 ? 2.0 * a * b : 1.0 - 2.0 * (1.0 - a) * (1.0 - b); }
float soft(float a, float b) { return b < 0.5 ? 2.0 * a * b + a * a * (1.0 - 2.0 * b) : sqrt(a) * (2.0 * b - 1.0) + 2.0 * a * (1.0 - b); }
float dodge(float a, float b) { return b >= 1.0 ? 1.0 : min(a / (1.0 - b), 1.0); }
float burn(float a, float b) { return b <= 0.0 ? 0.0 : max(1.0 - (1.0 - a) / b, 0.0); }
float vivid(float a, float b) { return b < 0.5 ? burn(a, 2.0 * b) : dodge(a, 2.0 * (b - 0.5)); }
float linlight(float a, float b) { return b < 0.5 ? max(a + 2.0 * b - 1.0, 0.0) : a + 2.0 * (b - 0.5); }
float pin(float a, float b) { return b < 0.5 ? min(a, 2.0 * b) : max(a, 2.0 * (b - 0.5)); }
float reflectf(float a, float b) { return b >= 1.0 ? 1.0 : min(a * a / (1.0 - b), 1.0); }

float3 blend(int m, float3 A, float3 B)
{
    switch (m)
    {
    case 1: return min(A, B);                                         // darken
    case 2: return A * B;                                             // multiply
    case 3: return float3(burn(A.r, B.r), burn(A.g, B.g), burn(A.b, B.b));
    case 4: return max(A + B - 1.0, 0.0);                             // linear burn
    case 5: return lum3(A).x < lum3(B).x ? A : B;                      // darker colour
    case 6: return max(A, B);                                         // lighten
    case 7: return 1.0 - (1.0 - A) * (1.0 - B);                       // screen
    case 8: return float3(dodge(A.r, B.r), dodge(A.g, B.g), dodge(A.b, B.b));
    case 9: return min(A + B, 1.0);                                   // add / linear dodge
    case 10: return lum3(A).x > lum3(B).x ? A : B;                     // lighter colour
    case 11: return float3(ovl(A.r, B.r), ovl(A.g, B.g), ovl(A.b, B.b));
    case 12: return float3(soft(A.r, B.r), soft(A.g, B.g), soft(A.b, B.b));
    case 13: return float3(ovl(B.r, A.r), ovl(B.g, A.g), ovl(B.b, A.b)); // hard light
    case 14: return float3(vivid(A.r, B.r), vivid(A.g, B.g), vivid(A.b, B.b));
    case 15: return float3(linlight(A.r, B.r), linlight(A.g, B.g), linlight(A.b, B.b));
    case 16: return float3(pin(A.r, B.r), pin(A.g, B.g), pin(A.b, B.b));
    case 17: return step(0.5, float3(vivid(A.r, B.r), vivid(A.g, B.g), vivid(A.b, B.b)));
    case 18: return abs(A - B);                                       // difference
    case 19: return A + B - 2.0 * A * B;                              // exclusion
    case 20: return max(A + B - 1.0, 0.0);                            // subtract (WE)
    case 21: return float3(reflectf(A.r, B.r), reflectf(A.g, B.g), reflectf(A.b, B.b));
    case 22: return float3(reflectf(B.r, A.r), reflectf(B.g, A.g), reflectf(B.b, A.b)); // glow
    case 23: return min(A, B) - max(A, B) + 1.0;                      // phoenix
    case 24: return (A + B) * 0.5;                                    // average
    case 25: return 1.0 - abs(1.0 - A - B);                           // negation
    case 26: { float3 a = rgb2hsl(A), b = rgb2hsl(B); return hsl2rgb(float3(b.x, a.y, a.z)); }
    case 27: { float3 a = rgb2hsl(A), b = rgb2hsl(B); return hsl2rgb(float3(a.x, b.y, a.z)); }
    case 28: { float3 a = rgb2hsl(A), b = rgb2hsl(B); return hsl2rgb(float3(b.x, b.y, a.z)); }
    case 29: { float3 a = rgb2hsl(A), b = rgb2hsl(B); return hsl2rgb(float3(a.x, a.y, b.z)); }
    case 30: return max(A.x, max(A.y, A.z)) * B;                      // tint
    default: return B;                                                // normal
    }
}

float4 ps_blend(VSO i) : SV_Target
{
    float4 L = layerTex.Sample(s0, i.uv) * tint;
    float2 suv = i.pos.xy * p0.yz;
    float4 S = screenTex.Sample(s0, suv);
    float3 rgb = lerp(S.rgb, saturate(blend((int)p0.x, S.rgb, L.rgb)), saturate(L.a));
    return float4(rgb, S.a);
}
