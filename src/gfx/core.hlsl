// LiteWall core shaders. Compiled once at startup with D3DCompile (vs_4_0 / ps_4_0).
cbuffer CB : register(b0)
{
    float4 m0;    // ndc.x = m0.x*cx + m0.y*cy + m0.z
    float4 m1;    // ndc.y = m1.x*cx + m1.y*cy + m1.z
    float4 uvr;   // u0 v0 u1 v1
    float4 tint;  // rgb multiplier + alpha
    float4 yuv0;  // rows of the YUV->RGB affine matrix (dot with (Y, Cb, Cr, 1))
    float4 yuv1;
    float4 yuv2;
};

struct VSO
{
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSO vs_main(uint id : SV_VertexID)
{
    // Triangle strip: (0,0) (1,0) (0,1) (1,1); c=(0,0) is the top-left texel.
    float2 c = float2((float)(id & 1), (float)(id >> 1));
    VSO o;
    o.pos = float4(m0.x * c.x + m0.y * c.y + m0.z, m1.x * c.x + m1.y * c.y + m1.z, 0.0, 1.0);
    o.uv = lerp(uvr.xy, uvr.zw, c);
    return o;
}

Texture2D t0 : register(t0);
Texture2D t1 : register(t1);
SamplerState s0 : register(s0);

float4 ps_rgba(VSO i) : SV_Target
{
    return t0.Sample(s0, i.uv) * tint;
}

// MF decoder pools expose Y and UV as two views of the same array.
Texture2DArray poolY : register(t2);
Texture2DArray poolUV : register(t3);
float4 ps_yuv_array(VSO i) : SV_Target
{
    float3 coord = float3(i.uv, 0); // View targets exactly one decoded slice.
    float4 v = float4(poolY.Sample(s0, coord).r, poolUV.Sample(s0, coord).rg, 1.0);
    return float4(saturate(dot(yuv0, v)), saturate(dot(yuv1, v)), saturate(dot(yuv2, v)), 1.0) * tint;
}

float4 ps_yuv(VSO i) : SV_Target
{
    float y = t0.Sample(s0, i.uv).r;
    float2 c = t1.Sample(s0, i.uv).rg;
    float4 v = float4(y, c.x, c.y, 1.0);
    return float4(saturate(dot(yuv0, v)), saturate(dot(yuv1, v)), saturate(dot(yuv2, v)), 1.0) * tint;
}
