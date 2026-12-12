// Batched particle sprites: CPU builds 4 vertices per particle (already in NDC).
cbuffer PCB : register(b0)
{
    float4 p0; // x = alpha-mask texture (R8: rgb=1, a=r), y = overbright
};

struct VSI
{
    float2 pos : POSITION;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
};

struct VSO
{
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
    float4 color : COLOR0;
};

VSO vs_particle(VSI i)
{
    VSO o;
    o.pos = float4(i.pos, 0.0, 1.0);
    o.uv = i.uv;
    o.color = i.color;
    return o;
}

Texture2D t0 : register(t0);
SamplerState s0 : register(s0);

float4 ps_particle(VSO i) : SV_Target
{
    float4 c = t0.Sample(s0, i.uv);
    if (p0.x > 0.5)
        c = float4(1.0, 1.0, 1.0, c.r);
    c *= i.color;
    c.rgb *= p0.y;
    return c;
}
