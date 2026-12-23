#include <metal_stdlib>
#include <SwiftUI/SwiftUI_Metal.h>
using namespace metal;

static uint mixBits(uint x) {
    x ^= x >> 16; x *= 0x7feb352du;
    x ^= x >> 15; x *= 0x846ca68bu;
    return x ^ (x >> 16);
}

static float random(int2 cell, uint seed) {
    return float(mixBits(uint(cell.x) + mixBits(uint(cell.y) + mixBits(seed)))) / 4294967295.0;
}

/// The slope at one corner of the grid. It turns at its own pace, so the pattern changes without repeating.
static float corner(int2 cell, float2 offset, float time, uint seed) {
    float r = random(cell, seed);
    float angle = 6.2831853 * r + time * (0.5 + fract(r * 57.0));
    return dot(float2(cos(angle), sin(angle)), offset);
}

/// Gradient (Perlin) noise, from about -1 to 1.
static float noise(float2 p, float time, uint seed) {
    float2 whole = floor(p), f = p - whole;
    int2 cell = int2(whole);
    float2 u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    float top = mix(corner(cell, f, time, seed), corner(cell + int2(1, 0), f - float2(1, 0), time, seed), u.x);
    float bottom = mix(corner(cell + int2(0, 1), f - float2(0, 1), time, seed), corner(cell + int2(1, 1), f - float2(1, 1), time, seed), u.x);
    return mix(top, bottom, u.y) * 1.4;
}

/// Four colours that flow into each other, laid over the base colour.
[[ stitchable ]] half4 backdrop(
    float2 position, half4 color, half4 base, half4 a, half4 b, half4 c, half4 d,
    float time, float seed, float size, float warp, float strength, float grain, float pixels
) {
    uint s = uint(seed);
    float2 p = position / size;
    float2 bend = float2(noise(p * 0.8, time, s + 1), noise(p * 0.8, time, s + 2));
    p += bend * warp;

    float first = noise(p, time, s + 3);
    float second = noise(p * 0.7, time, s + 4);
    float third = noise(p * 1.6, time, s + 5);

    half3 mixed = mix(a.rgb, b.rgb, half(smoothstep(-0.5, 0.5, first)));
    mixed = mix(mixed, c.rgb, half(smoothstep(-0.1, 0.7, second)));
    mixed = mix(mixed, d.rgb, half(smoothstep(0.0, 0.8, third)));

    // Some parts are stronger than others.
    float amount = strength * (0.75 + 0.35 * bend.x);
    half3 result = mix(base.rgb, mixed, half(saturate(amount)));

    // Even without grain, a trace of it hides the steps between similar colours.
    float speck = random(int2(position * pixels), 7u) - 0.5;
    result += half(speck * (grain * 0.22 + 1.0 / 255.0));
    return half4(saturate(result), 1.0) * color.a;
}
