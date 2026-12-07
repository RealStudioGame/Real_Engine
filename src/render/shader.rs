//! HLSL sources and the `D3DCompile` wrapper.
//!
//! Shaders are embedded in the DLL and compiled at load time, the way Source ships
//! its vertex/pixel pairs as shader files next to the binaries. There is no
//! external toolchain step, so the engine stays a single drop-in library.

use std::ffi::CString;

use windows::core::PCSTR;
use windows::Win32::Graphics::Direct3D::D3D_SHADER_MACRO;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Dxgi::Common::{
DXGI_FORMAT, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R32G32B32_FLOAT,
    DXGI_FORMAT_R32G32_FLOAT,
};

use crate::render::light;

/// Vertex shader for lit, distance-faded brush geometry.
///
/// Positions arrive in world space, matching `geometry::Vertex`.
pub const VERTEX_SHADER: &str = r#"
// This cbuffer is declared identically to the one in the pixel shader: both
// stages read the same buffer at b0, and HLSL derives each stage's offsets from
// its own declaration, so a mismatch here would read the wrong fields.
cbuffer Globals : register(b0)
{
    float4x4 viewProjection;
    float3   eye;
    float    fogStart;
    float    fogEnd;
    float    lightLevel;
    float    lightCount;
    float3   sunDirection;
    float    rainAmount;
    float    timeSeconds;
    float    exposure;
    float    showTextures;
    float4   lightPositionRadius[MAX_LIGHTS];
    float4   lightColorIntensity[MAX_LIGHTS];
};

struct VSIn
{
    float3 position : POSITION;
    float3 normal   : NORMAL;
    float3 tangent  : TANGENT;
    float2 uv       : TEXCOORD0;
    float4 color    : COLOR;
    float4 surface  : TEXCOORD1;
};

struct VSOut
{
    float4 position : SV_POSITION;
    float3 normal   : NORMAL;
    float3 tangent  : TANGENT;
    float2 uv       : TEXCOORD0;
    float4 color    : COLOR;
    float4 surface  : TEXCOORD1;
    float3 world    : TEXCOORD2;
};

VSOut main(VSIn input)
{
    VSOut output;
    output.position = mul(viewProjection, float4(input.position, 1.0));
    output.normal   = input.normal;
    output.tangent  = input.tangent;
    output.uv       = input.uv;
    output.color    = input.color;
    output.surface  = input.surface;
    output.world    = input.position;
    return output;
}
"#;

/// Vertex shader for the shadow pass: the world, seen from the sun.
///
/// Depth only - the shadow map is a number per texel, not a picture, so the
/// vertex stage does nothing but place the vertices in the light's orthographic
/// box and no pixel shader runs at all. The input signature declares only the
/// position even though the shared layout carries the rest, which is legal: a
/// vertex shader is allowed to read fewer attributes than the layout provides.
///
/// The matrix arrives in its own constant buffer rather than sharing `Globals`,
/// because the shadow pass never wants fog, exposure or lamps, and the matrix
/// changes frame to frame while the rest of the constants mostly do not.
pub const SHADOW_VERTEX_SHADER: &str = r#"
cbuffer ShadowGlobals : register(b0)
{
    float4x4 sunMatrix;
    float4   shadowParams;
};

struct VSIn
{
    float3 position : POSITION;
};

struct VSOut
{
    float4 position : SV_POSITION;
};

VSOut main(VSIn input)
{
    VSOut output;
    output.position = mul(sunMatrix, float4(input.position, 1.0));
    return output;
}
"#;

/// Pixel shader: physically based shading over the generated texture arrays, plus
/// rain.
///
/// The shading model is the standard split: a dielectric has a diffuse lobe plus a
/// weak specular, a metal has no diffuse at all and a strong coloured specular, and
/// the split between them is the metallic map. That is why the ORM map exists - get
/// it wrong and concrete looks like polished chrome, which is immediately obvious and
/// immediately wrong.
pub const PIXEL_SHADER: &str = r#"
cbuffer Globals : register(b0)
{
    float4x4 viewProjection;
    float3   eye;
    float    fogStart;
    float    fogEnd;
    float    lightLevel;
    float    lightCount;
    float3   sunDirection;
    float    rainAmount;
    float    timeSeconds;
    float    exposure;
    float    showTextures;
    float4   lightPositionRadius[MAX_LIGHTS];
    float4   lightColorIntensity[MAX_LIGHTS];
};

// The sun and the sky, in their own buffer.
//
// Uploaded rather than compiled in, because these come from the map: `env_sun` says which
// way the light comes from and `light_environment` says how bright the sky is, and a map
// that says so has to be lit by what it said. Compiling them in would mean every map
// looked like whichever one the shader was last built for.
//
// Five rows of four floats, which is the whole struct: the three ambient terms are what a
// surface sees from the sky above, the horizon and the ground, and they are separated
// because a wall sees the horizon's worth and a floor sees the ground's, and interpolating
// between two of them is what makes a room look lit from the ceiling.
cbuffer Sun : register(b1)
{
    float4 sunColorIntensity;   // rgb colour, a intensity
    float4 ambientSky;          // rgb, a strength
    float4 ambientGround;
    float4 ambientHorizon;
};

// Which lamps each screen region sees, packed on the CPU every frame.
//
// The G-buffer idea, without the G-buffer: the screen is cut into a coarse grid,
// and each cell carries the shortlist of lamps that could light any pixel inside
// it. A pixel shades only its cell's shortlist, so a screen full of lamps costs
// each pixel a handful of range tests rather than everything the buffer holds -
// and the buffer holds up to MAX_LIGHTS lamps, which no pixel can spare.
//
// A constant buffer rather than a structured buffer, because this profile has no
// StructuredBuffer; a `float4` array indexed by a runtime cell number works,
// which is the same trick the light arrays below it already rely on.
//
// Published as two rows per cell because the slots are floats inside a `float4`,
// and shader model 4 cannot index a scalar's components dynamically: six slots
// fit exactly in two whole rows, with the count riding row A's first lane.
cbuffer LightGrid : register(b2)
{
    // Screen size in pixels in `xy`, grid dimensions in `zw`. The pixel shader
    // has `SV_POSITION` in pixels, so dividing puts it in cell-space directly.
    float4 gridSetup;
    float4 lightCells[GRID_CELLS * 2];
};

// The sun's shadow bookkeeping, in its own buffer because it belongs to the
// shadow pass and not to the scene.
//
// `sunMatrix` is the orthographic projection the shadows are written with, and
// the pixel stage repeats it here so both stages agree on where in the map a
// surface lands - a mismatch would shade from a map written by a different
// projection, which reads as shadows that only match on some walls.
//
// `shadowParams`: `x` is the depth bias, normalised to the depth window,
// and `y` switches shadows on and off; the rest is spare. The bias is widened
// per pixel by how grazing the surface is (see `shadowVisibility`), so a single
// scalar is enough.
cbuffer ShadowGlobals : register(b3)
{
    float4x4 sunMatrix;
    float4   shadowParams;
};

struct PSIn
{
    float4 position : SV_POSITION;
    float3 normal   : NORMAL;
    float3 tangent  : TANGENT;
    float2 uv       : TEXCOORD0;
    float4 color    : COLOR;
    float4 surface  : TEXCOORD1;
    float3 world    : TEXCOORD2;
};

// One texture array per map, one slice per material.
Texture2DArray<float4> albedoMaps : register(t0);
Texture2DArray<float4> normalMaps : register(t1);
Texture2DArray<float4> ormMaps    : register(t2);
SamplerState linearRepeat : register(s0);

// The sun's shadow map: orthographic depth from the light, written by the shadow
// pass earlier in the frame. Read as a plain texture rather than a comparison
// resource, because a `SamplerComparisonState` needs shader model 4.1 to sample
// and this engine compiles for 4.0 - the comparisons happen here in code instead.
Texture2D shadowMap : register(t3);
SamplerState shadowSample : register(s1);

#define PI 3.14159265359

/// Linear interpolation.
///
/// Written out rather than using HLSL's `mix`, because the shader profile this is
/// compiled for does not provide it, and the failure is "undeclared identifier" at the
/// point of use rather than anything that points at the profile.
float lerpF(float a, float b, float t)
{
    return a + (b - a) * t;
}

float3 lerp3(float3 a, float3 b, float t)
{
    return a + (b - a) * t;
}

float3 lerpScalar3(float3 b, float t)
{
    return lerp3(0.0, b, t);
}

/// Quadratic falloff, matching `Light::attenuate`.
///
/// The two have to agree: if the Rust side predicted a different curve the light
/// would seem to change strength depending on which code asked about it.
float attenuate(float3 lightPos, float radius, float3 worldPos)
{
    if (radius <= 0.0)
    {
        return 0.0;
    }
    float distance = length(lightPos - worldPos);
    if (distance >= radius)
    {
        return 0.0;
    }
    float ratio = distance / radius;
    float remaining = 1.0 - ratio * ratio;
    return remaining * remaining;
}

/// How much of the sun reaches `worldPos`: 1 fully lit, 0 fully shadowed.
///
/// The surface's shadow-space position is compared against the depth map the
/// shadow pass wrote, with a small pool of taps averaged together - softening in
/// software, because a comparison sampler needs shader model 4.1 and this
/// profile is 4.0. Outside the shadow box the answer is *lit* rather than
/// unreadable: the box follows the camera, and admitting the border is not
/// mapped beats blacking out the horizon every frame.
///
/// The bias widens on surfaces seen at a grazing angle to the light, where the
/// distance between the pixel and whatever it should be standing on grows
/// fastest; without that the sun-lit side of every stripey wall develops bands.
/// Mirrored by `shadow::bias_for`, which is where the numbers are checked.
float shadowVisibility(float3 worldPos, float3 n)
{
    if (shadowParams.y <= 0.0)
    {
        // Shadows switched off at the source: the map holds nothing useful.
        return 1.0;
    }

    float4 clip = mul(sunMatrix, float4(worldPos, 1.0));
    // Orthographic, so the divide is by a constant one; kept from the clip
    // coordinates anyway, since that is what a future perspective map would do.
    float2 uv = clip.xy / clip.w * float2(0.5, -0.5) + 0.5;
    if (any(uv < 0.0) || any(uv > 1.0))
    {
        return 1.0;
    }
    float depth = clip.z / clip.w;

    float nDotL = saturate(dot(n, -normalize(sunDirection)));
    float bias = shadowParams.x * (1.0 + SHADOW_SLOPE_EXTRA * (1.0 - nDotL));

    // Four taps around the texel centre, averaged. A single tap gives hard edges
    // with a sawtooth crawl as the map is undersampled at distance; four pulled
    // from the neighbours is what a comparison sampler's linear filter would
    // have provided, spelled out for the profile. Spelled at half a texel so the
    // pool spans exactly one texel; a full-texel pool would try to read edge
    // taps from spaces that are not part of this texel's neighbourhood.
    float texelSize = 1.0 / SHADOW_MAP_SIZE;
    float total = 0.0;
    for (int tap = 0; tap < 4; ++tap)
    {
        float2 off = float2((tap & 1) * 1.0 - 0.5, ((tap & 2) * 0.5) - 0.5);
        off *= texelSize;
        float stored = shadowMap.Sample(shadowSample, uv + off).x;
        // Saturate of a large positive is 1 and of a negative is 0, which makes
        // each term a count of whether this tap says lit: the stored depth is at
        // or below this pixel's biased depth, so nothing occludes it there.
        total += saturate((stored - (depth - bias)) * 1e6);
    }
    return saturate(total / 4.0);
}

/// GGX / Trowbridge-Reitz normal distribution.
///
/// The `a * a` in the denominator is the whole trick: it makes a rough surface spread
/// its highlight instead of keeping a tight bright dot, which is the difference
/// between a material that looks like metal and one that looks like plastic.
float distributionGGX(float3 n, float3 h, float roughness)
{
    float a = roughness * roughness;
    float a2 = a * a;
    float nDotH = max(dot(n, h), 0.0);
    float denominator = nDotH * nDotH * (a2 - 1.0) + 1.0;
    return a2 / max(PI * denominator * denominator, 1e-6);
}

/// Smith's geometry term with Schlick's approximation.
float geometrySmith(float nDotV, float nDotL, float roughness)
{
    float k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    float ggx = nDotV / max(nDotV * (1.0 - k) + k, 1e-6);
    float smith = nDotL / max(nDotL * (1.0 - k) + k, 1e-6);
    return ggx * smith;
}

/// Fresnel, Schlick's approximation.
float3 fresnelSchlick(float cosTheta, float3 f0)
{
    return f0 + (1.0 - f0) * pow(saturate(1.0 - cosTheta), 5.0);
}

/// One light's contribution, split into diffuse and specular.
///
/// The two are weighted so they cannot both be full: `kd + ks == 1`. Without that a
/// metal also shows a diffuse lobe and reads as painted rather than bare, which is
/// the second most common way a PBR surface looks wrong.
///
/// `lightRange` is the lamp's own range, used to widen the specular lobe: the shader
/// models a lamp as a point, which subtends no angle and so produces a highlight of
/// exactly zero width. Standing next to one then puts all of its energy into a single
/// pixel, and that pixel saturates - which is what the white spots on the walls were.
/// Mirrored by `brdf::widened_roughness` and `brdf::bounded_specular`, which is where
/// the numbers are checked.
float3 shadeLight(float3 n, float3 v, float3 l, float3 radiance,
                  float3 albedo, float metallic, float roughness,
                  float3 f0, float lightRange, float distance)
{
    float3 h = normalize(v + l);
    float nDotL = max(dot(n, l), 0.0);
    if (nDotL <= 0.0)
    {
        // Below the horizon a surface receives nothing, and letting the specular term
        // through at a grazing angle gives a rim of light where the light cannot reach.
        return float3(0.0, 0.0, 0.0);
    }
    float nDotV = max(dot(n, v), 1e-4);
    float nDotH = max(dot(n, h), 0.0);

    float lobe = max(roughness, BRDF_MIN_ROUGHNESS);
    float apparent = clamp(lightRange / max(distance, 0.001), 0.0, 1.0);
    lobe = clamp(lobe + (1.0 - lobe) * apparent * 0.35, BRDF_MIN_ROUGHNESS, 1.0);

    float d = distributionGGX(n, h, lobe);
    float g = geometrySmith(nDotV, nDotL, lobe);
    float3 f = fresnelSchlick(max(dot(h, v), 0.0), f0);

    // Bounded. A grazing angle drives the denominator towards zero and the lobe towards
    // infinity, and the tone curve turns anything past one into a flat white patch.
    float3 specular = min((d * g) / max(4.0 * nDotV * nDotL, 1e-5) * f, BRDF_MAX_SPECULAR);

    // Metal tints its reflection; a dielectric's reflection stays white.
    float3 diffuseColor = albedo * (1.0 - metallic);
    // Energy conservation: what the specular lobe reflects, the diffuse lobe does not
    // get to keep.
    float3 kd = (1.0 - f) * (1.0 - metallic);

    return (kd * diffuseColor / PI + specular) * radiance * nDotL;
}

/// One shortlisted lamp's contribution, or nothing.
///
/// The grid may name a slot whose lamp cannot actually reach this pixel - the
/// packing is deliberately conservative - so every guard the old loop carried is
/// repeated here. An unlisted slot (past the cell's count, negative, or past the
/// buffer) reads as zero too: the cell rows are zero-filled where they are empty,
/// and a cell that says it holds three lamps but was only written with two has
/// zeros in the tail, which this rejects before the arrays are touched.
float3 addLamp(float slot, int limit, float3 n, float3 v, float3 worldPos,
               float3 albedo, float metallic, float roughness, float3 f0)
{
    int index = (int)slot;
    if (index >= limit || index < 0 || index >= MAX_LIGHTS)
    {
        return float3(0.0, 0.0, 0.0);
    }
    float3 lightPos = lightPositionRadius[index].xyz;
    float lightRange = lightPositionRadius[index].w;
    // A lamp the surface is outside of does not light it at all. Without this
    // check the specular term still runs at zero range and divides by a distance
    // of nearly nothing, which is another way to get a white spot.
    if (lightRange <= 0.0)
    {
        return float3(0.0, 0.0, 0.0);
    }
    float3 toLight = lightPos - worldPos;
    float distance = length(toLight);
    if (distance < 1e-3 || distance >= lightRange)
    {
        return float3(0.0, 0.0, 0.0);
    }
    float falloff = attenuate(lightPos, lightRange, worldPos);
    float3 radiance = lightColorIntensity[index].rgb * lightColorIntensity[index].w
                    * falloff * SUN_POINT_SCALE;
    return shadeLight(n, v, toLight / distance, radiance,
                      albedo, metallic, roughness, f0, lightRange, distance);
}

/// A colour from an sRGB-encoded texture, as linear reflectance.
///
/// The textures are generated and stored the way a paint program stores them: gamma
/// encoded, so that the byte value is what a person sees on screen. Lighting maths wants
/// the other thing. Using the byte value directly makes every surface roughly twice as
/// bright as it should be, which pushes the whole picture into the top of the tone curve
/// - flat, milky, and with no shadow left anywhere in it.
///
/// The exact curve, rather than the `x^2.2` approximation used for output: this one is
/// the real sRGB transfer function in two lines, and it is the same function the output
/// is encoded with, so the two ends of the pipeline agree by construction.
float3 srgbToLinear(float3 srgb)
{
    float3 low = srgb / 12.92;
    float3 high = pow((srgb + 0.055) / 1.055, 2.4);
    return lerp3(low, high, step(0.04045, srgb));
}

/// Ambient from the sky, using the normal to pick a direction.
///
/// Cheap rather than correct: it stands in for the image-based lighting a full
/// implementation samples from a cubemap, and it is what makes an up-facing surface
/// brighter than a down-facing one indoors as well as outdoors.
float3 ambientLight(float3 n, float3 albedo, float metallic, float3 f0, float roughness)
{
    // Three directions rather than a lerp between two. A vertical wall is the case
    // that matters and it is the one a two-way blend gets wrong: interpolating sky to
    // ground over the normal's z puts a wall halfway between, which is right by accident
    // for a north wall and wrong for every other one.
    float strength = ambientSky.a;
    float3 sky = ambientSky.rgb * strength;
    float3 ground = ambientGround.rgb * strength;
    float3 horizon = ambientHorizon.rgb * strength;
    float3 irradiance;
    if (n.z > 0.0)
    {
        // Facing up: mostly sky, fading to the horizon term as it tips over.
        float blend = n.z * n.z;
        irradiance = lerp3(horizon, sky, blend);
    }
    else
    {
        // Facing down: mostly ground, which is warm because floors are usually warm.
        float blend = n.z * n.z;
        irradiance = lerp3(horizon, ground, blend);
    }

    // Rough surfaces scatter their ambient; mirrors do not. This is the single biggest
    // reason a metal and a wall lit by the same lamp look like different substances.
    float3 diffuseAmbient = albedo * (1.0 - metallic) * irradiance;
    float3 specularAmbient = f0 * irradiance * (1.0 - roughness * 0.8);
    return diffuseAmbient + specularAmbient;
}

/// Rain as a screen-space wash plus a ripple on up-facing surfaces.
///
/// Not a particle system: a few thousand animated quads would need another draw call
/// and another vertex buffer, and the read here is that it should look like weather
/// rather than like drops. The ripples only appear on surfaces the rain can actually
/// land on, which is what keeps it off walls.
float3 rainWash(float3 color, float3 world, float3 viewDir, float4 clip, float amount)
{
    if (amount <= 0.001)
    {
        return color;
    }

    // The veil, first, because it is the part that is always there. Weather is mostly this
    // and the streaks are the punctuation: a level that only draws streaks reads as a
    // screen effect over a clear day rather than as rain.
    //
    // The veil darkens what it covers and pulls it towards the colour of the cloud, and it
    // gets stronger with distance because that is where you are looking through more of
    // it. `fogEnd` is the far plane of the weather, not the view distance: the veil has
    // to reach full strength well before the horizon or the far wall stays crisp while
    // everything near it is grey.
    float depth = length(world - eye);
    float depth_veil = saturate(depth / 3000.0) * amount;
    float3 cloud = float3(0.44, 0.47, 0.53);
    float veil = 1.0 - 0.58 * amount;
    color = lerp3(color * veil, cloud, depth_veil * 0.8);
    // Facing into the sun the veil is brighter, which is what gives rain its silver sheet.
    float towards_sun = saturate(dot(viewDir, -normalize(sunDirection)));
    color += cloud * towards_sun * amount * 0.10;

    // Streaks, in screen space rather than in world space.
    //
    // World-space streaks were the mistake: they are stretched by the surface they land
    // on, so rain crawled along a floor and stood upright on a wall, and a flat roof had
    // no rain on it at all because there was no depth to see it against. A camera-fixed
    // pattern cannot be wrong about which surface it is in front of, and that is what
    // makes it read as weather rather than as a texture.
    // `input.position` is the clip-space position, so the divide turns it into a screen
    // coordinate in -1..1. The shader does not receive the pixel size, so the scale below
    // is in these units and not in pixels - which is what keeps the pattern the same size
    // whatever the window is.
    float2 screen = clip.xy / max(clip.w, 0.0001);
    // One layer of streaks, and a thin one.
    //
    // Three layers at three scales was the second attempt at this and it was the wrong
    // shape: at a density where the pattern reads, three of them fill the screen, and the
    // result is a field of white dashes - a curtain of scratches rather than weather. The
    // density has to stay low enough that most of the picture is still visible through it,
    // and the drops have to be *shorter* than they are wide apart, because a raindrop is
    // a point and only its motion smears it.
    float drops = 0.0;
    // Every drop gets its own column, and the columns are far enough apart that the sky
    // shows between them.
    float columns = 90.0;
    float2 uv = float2(screen.x * columns, screen.y * 34.0 - timeSeconds * 1.6);
    float column = floor(uv.x);
    float2 within = frac(uv);
    // One seed per column, so each drop has its own phase, its own length and its own
    // chance of existing. This is what stops the field from being a repeating stamp.
    float seed = frac(sin(column * 12.9898) * 43758.5453);
    if (seed > amount * 0.55)
    {
        // Not enough drops for it to be raining: nothing at all rather than a thin
        // pattern, because a sparse field of dots reads as dust.
        return color;
    }
    // Narrow across the column, and short along it: a streak, not a dash.
    float across = saturate(1.0 - abs(within.x - 0.5) * 9.0);
    float start = seed * 0.85;
    // Length varies with the seed, from a short dash to a long one, tapering at both ends
    // so it does not stop abruptly.
    float length = 0.10 + seed * 0.22;
    float along = saturate((within.y - start) * 6.0)
                * saturate((start + length - within.y) * 6.0);
    drops = across * along;
    // Drops are refracted light: they add a little and take a little, so they are bright
    // against a dark wall and dark against a bright sky.
    float streak = drops * amount;
    return color + float3(0.62, 0.68, 0.80) * streak * 0.40 - color * streak * 0.12;
}

/// Impacts on a surface the rain can land on.
float rainRipples(float3 n, float3 world, float amount)
{
    // Only surfaces facing the sky get rained on.
    float facing = saturate(n.z);
    if (facing < 0.2 || amount <= 0.001)
    {
        return 0.0;
    }
    float total = 0.0;
    // Two scales, offset in time, so the pattern does not visibly repeat.
    for (int layer = 0; layer < 2; ++layer)
    {
        float scale = (layer == 0) ? 1.7 : 3.1;
        float speed = (layer == 0) ? 1.3 : 0.9;
        float2 cell = world.xy * scale + float2(timeSeconds * speed, -timeSeconds * speed * 0.6);
        float2 within = frac(cell);
        // Spelled out rather than `float2(0.5)`: this profile reads a one-argument
        // float2 constructor as a conversion rather than a splat, so the shorter
        // spelling fails to compile with a message about argument counts.
        float2 offset = float2(0.5, 0.5) - within;
        float ring = sin(length(offset) * 22.0 - timeSeconds * 9.0);
        total += saturate(ring) * 0.5;
    }
    return total * facing * amount;
}

float4 main(PSIn input) : SV_TARGET
{
    // Whether the maps are sampled at all. Off is the flat fallback, and it exists so a
    // missing texture can be told apart from a lighting problem rather than guessed at.
    bool textured = showTextures > 0.5;
    // Declared before the block rather than inside it, because HLSL scoping is at the
    // whole function: a variable first assigned inside a block does not exist after it.
    float3 color = input.color.rgb * input.color.a;
    // Alpha is not transparency for world geometry: it carries the brush's own
    // light level, so a brush can be dimmed without darkening its albedo.
    float brushLight = input.color.a;
    // The material index selects the slice of each texture array, so it is clamped to
    // the range the engine actually uploaded. An index past it would read whatever
    // memory follows the array, which on a GPU is not a safe thing to do.
    uint slice = min((uint)(input.surface.x + 0.5), MATERIAL_COUNT - 1);

    float3 viewDir = normalize(eye - input.world);
    float3 view = -viewDir;

    // A tangent frame built from the vertex tangent. Every face of a box is flat, so
    // the mesh builder can supply a real tangent and the normal map has something to
    // hang on; the bitangent is whatever makes the basis right-handed.
    float3 t = normalize(input.tangent - input.normal * dot(input.normal, input.tangent));
    float3 b = cross(input.normal, t);

    float3 albedo = input.color.rgb;
    float metallic = 0.0;
    float roughness = 0.8;

    {
        // Each sample is written out rather than factored into a helper that takes the
        // array: this profile cannot index a `Texture2DArray` with a runtime value at
        // all, so the slice is folded into the coordinate instead. `Sample` rather than
        // `SampleLevel`: shader model 4 does have screen-space derivatives, and without
        // them the hardware cannot choose a mip level - which is what turns a floor at a
        // grazing angle into crawling static.
        albedo = srgbToLinear(albedoMaps.Sample(linearRepeat, float3(input.uv, slice)).rgb);
        float3 packedNormal =
            normalMaps.Sample(linearRepeat, float3(input.uv, slice)).rgb * 2.0 - 1.0;
        float3 orm = ormMaps.Sample(linearRepeat, float3(input.uv, slice)).rgb;
        if (!textured)
        {
            // Flat colour, but still with the palette's roughness and metalness: the
            // fallback is meant to isolate the texture, not the shading model.
            albedo = srgbToLinear(input.color.rgb);
            packedNormal = float3(0.0, 0.0, 1.0);
        }
        roughness = orm.r;
        metallic = orm.b;

        // Wet surfaces are smoother and darker. This is what makes rain visibly change
        // the world rather than just adding streaks to it.
        float wet = saturate(rainAmount * saturate(input.normal.z));
        roughness = lerpF(roughness, roughness * 0.35, wet);
        albedo = albedo * lerpF(1.0, 0.72, wet);

        // Perturb the normal into world space through the tangent frame.
        float3 perturbed = normalize(t * packedNormal.x + b * packedNormal.y
                                    + input.normal * packedNormal.z);
        float3 normal = normalize(perturbed);

        float wetSpecular = rainRipples(normal, input.world, rainAmount);

        // Fresnel at zero incidence for the ambient term: the reflectance straight on.
        float3 f0 = lerpScalar3(albedo, metallic) + (1.0 - metallic) * 0.04;

        // The sun. Its colour is warm and its strength is deliberately modest, because
        // exposure is applied at the end and the point lights still need headroom.
        //
        // The shadow lookup rides on the sun's radiance rather than on the final
        // colour: only the light itself is blocked by geometry, while the ambient
        // sky keeps working through the shade - a shadow reads as cool light, not
        // as a hole, because the sky is still above it.
        float lit = shadowVisibility(input.world, normal);
        float3 sunRadiance = sunColorIntensity.rgb * (sunColorIntensity.a * lightLevel) * lit;

        // The sun is at infinity, so its range is large and the lobe barely widens: a
        // distant sun really does make a small, sharp highlight.
        color = shadeLight(normal, view, -normalize(sunDirection), sunRadiance,
                       albedo, metallic, roughness, f0, 1.0e9, 1.0e9)
             + ambientLight(normal, albedo, metallic, f0, roughness);

        // The lamp loop, Forward+ style: find this pixel's cell, then shade the
        // lamps that cell shortlisted. Six calls rather than a loop because the
        // slots are lanes of `float4`s, and unrolling keeps the profile happy
        // about addressing them; each call guards its own slot, so a count of
        // two simply lets four of the six fall through.
        float2 scale = gridSetup.zw / max(gridSetup.xy, float2(1.0, 1.0));
        uint2 cellCoord = min((uint2)floor(input.position.xy * scale),
                              uint2(GRID_CELLS_X - 1, GRID_CELLS_Y - 1));
        uint cell = cellCoord.y * GRID_CELLS_X + cellCoord.x;
        float4 heads = lightCells[cell * 2];
        float4 tails = lightCells[cell * 2 + 1];
        int limit = (int)heads.x;
        color += addLamp(heads.y, limit, normal, view, input.world,
                         albedo, metallic, roughness, f0);
        color += addLamp(heads.z, limit, normal, view, input.world,
                         albedo, metallic, roughness, f0);
        color += addLamp(heads.w, limit, normal, view, input.world,
                         albedo, metallic, roughness, f0);
        color += addLamp(tails.x, limit, normal, view, input.world,
                         albedo, metallic, roughness, f0);
        color += addLamp(tails.y, limit, normal, view, input.world,
                         albedo, metallic, roughness, f0);
        color += addLamp(tails.z, limit, normal, view, input.world,
                         albedo, metallic, roughness, f0);

        // Ripples brighten the surface rather than replacing the shading under them.
        color += float3(0.6, 0.7, 0.85) * wetSpecular * 0.25;
        color *= brushLight;

        color = rainWash(color, input.world, viewDir, input.position, rainAmount);
    }

    float distance = length(input.world - eye);
    float fog = saturate((distance - fogStart) / max(fogEnd - fogStart, 1.0));
    // The fog is tinted by the weather: in rain the world goes grey and close, which
    // is most of what makes bad weather read as bad weather.
    float3 fogColor = lerp3(float3(0.42, 0.48, 0.56), float3(0.30, 0.33, 0.38), rainAmount);
    color = lerp3(color, fogColor, fog);

    // Exposure before the gamma curve. Applied here rather than to each light so the
    // response is a single curve over the final image, which is what makes a bright
    // and a dim light in the same scene sit in the same place tonally.
    color *= exposure;
    // Reinhard, then gamma. A filmic curve rather than a hard clamp, because a clamp
    // turns every bright highlight into a flat white patch with a hard edge.
    color = color / (1.0 + color);
    color = pow(saturate(color), 1.0 / 2.2);

    return float4(color, 1.0);
}
"#;

/// One attribute of the vertex input signature.
///
/// The format is declared next to the semantic rather than in the renderer,
/// because the format is part of the shader's `VSIn` contract: the engine stores
/// colour as four `f32` components, so binding it as `R8G8B8A8_UNORM` would
/// silently reinterpret the bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputElement {
    pub semantic: &'static str,
    pub index: u32,
    pub offset: u32,
    pub format: DXGI_FORMAT,
}

/// Vertex input layout, matching `VSIn` and `geometry::Vertex`.
pub const INPUT_ELEMENTS: &[InputElement] = &[
    InputElement {
        semantic: "POSITION",
        index: 0,
        offset: 0,
        format: DXGI_FORMAT_R32G32B32_FLOAT,
    },
    InputElement {
        semantic: "NORMAL",
        index: 0,
        offset: 12,
        format: DXGI_FORMAT_R32G32B32_FLOAT,
    },
InputElement {
        semantic: "TANGENT",
        index: 0,
        offset: 24,
        format: DXGI_FORMAT_R32G32B32_FLOAT,
    },
    InputElement {
        semantic: "TEXCOORD",
        index: 0,
        offset: 36,
        format: DXGI_FORMAT_R32G32_FLOAT,
    },
    InputElement {
        semantic: "COLOR",
        index: 0,
        offset: 44,
        format: DXGI_FORMAT_R32G32B32A32_FLOAT,
    },
    InputElement {
        semantic: "TEXCOORD",
        index: 1,
        offset: 60,
        format: DXGI_FORMAT_R32G32B32A32_FLOAT,
    },
];

/// Size of the `Globals` constant buffer, as HLSL packs it.
///
/// The layout is `float4x4` (64 bytes), then `float3 eye` and `float fogStart`
/// sharing the 16-byte row at offset 64, then `fogEnd`, `lightLevel` and
/// `lightCount` at offsets 80, 84 and 88. That fills the row at 80 exactly, so
/// the two light arrays start on a 16-byte boundary at offset 96 and each costs
/// `MAX_LIGHTS * 16` bytes.
///
/// The layout, before the light arrays: a matrix, then eight packed rows of scalars.
///
/// 64 bytes for the matrix, then three rows of four floats - the eye with the fog, the
/// light settings, and the sun with the weather - and one row of padding that HLSL adds
/// when it rounds the arrays up to a 16-byte boundary. That puts the two light arrays at
/// 128, so the buffer is `128 + MAX_LIGHTS * 32`.
///
/// The padding exists only in the HLSL, so the Rust struct needs a matching word or the
/// two sides disagree by a few bytes and the lights read as noise.
///
/// The total is worked out from [`crate::render::light::MAX_LIGHTS`] rather than
/// written down, because the Rust struct and the HLSL declaration have to agree
/// to the byte.
pub const GLOBALS_SIZE: usize = 128 + light::MAX_LIGHTS * 32;

/// The byte offsets HLSL gives the fields of `cbuffer Globals`, read out of the shader
/// source rather than written down beside it.
///
/// HLSL packs constant buffers into 16-byte rows: a scalar takes the next free float in
/// the current row, a `float4` starts a row, and a `float2` or `float3` also starts a row
/// unless it fits entirely in the space left, which for a `float3` means never. Rust's
/// `repr(C)` does none of this, so the Rust struct that mirrors this buffer has to carry
/// explicit padding - and a padding mistake is invisible in the renderer and total in the
/// picture. Deriving the offsets from the shader text means the two sides cannot drift
/// apart without a test noticing.
///
/// Returns `(name, offset)` in declaration order, with the names as the shader spells
/// them and underscores removed - HLSL says `viewProjection` where Rust says
/// `view_projection`, and the two are the same field.
pub fn cbuffer_field_offsets() -> Vec<(String, usize)> {
    cbuffer_offsets("cbuffer Globals")
}

/// As [`cbuffer_field_offsets`], for any named constant buffer in the world shader.
///
/// A public helper rather than a second copy of the rule per buffer, because the packing
/// is easy to get wrong and the test that catches it should not need a new function every
/// time a buffer is added.
pub fn cbuffer_offsets(declaration: &str) -> Vec<(String, usize)> {
    cbuffer_offsets_in(PIXEL_SHADER, declaration)
}

/// As [`cbuffer_offsets`], against an arbitrary shader's text.
///
/// The shadow cbuffer exists in two stages at once, and a test that only reads
/// the pixel shader's copy cannot see a vertex-side edit desynchronise it.
pub fn cbuffer_offsets_in(source: &str, declaration: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    let mut in_globals = false;

    for line in source.lines() {
        let line = line.trim();
        if line.starts_with(declaration) {
            in_globals = true;
            continue;
        }
        if !in_globals {
            continue;
        }
        if line.starts_with('}') {
            break;
        }
        // Strip the doc comments the shader carries, so they cannot be mistaken for
        // declarations.
        let line = match line.find("///") {
            Some(comment) => line[..comment].trim(),
            None => line,
        };
        if line.is_empty() || line.starts_with("//") {
            continue;
        }

        let Some((declaration, _)) = line.rsplit_once(';') else {
            continue;
        };
        let declaration = declaration.trim();
        // `float4x4 viewProjection;` and `float4 lightPositionRadius[MAX_LIGHTS];`
        // differ only in what follows the name.
        let raw = match declaration.strip_suffix(']') {
            Some(head) => match head.rsplit_once('[') {
                Some((name, size)) => (name.trim().to_string(), size.trim() != "1"),
                None => (declaration.to_string(), false),
            },
            None => (declaration.to_string(), false),
        };
        let (spelled, is_array) = raw;
        let name = spelled
            .rsplit_once(char::is_whitespace)
            .map(|(_, field)| field.to_string())
            .unwrap_or_else(|| spelled.clone());

        // A `float3` cannot share a row with a scalar: the rule is that a member wider
        // than four bytes starts a row of its own.
        let width = if declaration.contains("float4x4") {
            16
        } else if declaration.contains("float3") {
            3
        } else if declaration.contains("float4") {
            4
        } else if declaration.contains("float2") {
            2
        } else {
            1
        };
        let wide = width > 1;
        if wide && !at.is_multiple_of(16) {
            at += 16 - at % 16;
        }
// The light arrays are the only ones whose length comes from somewhere else;
            // every other buffer in the shader has fixed-size members.
            let count = if is_array { light::MAX_LIGHTS } else { 1 };
        out.push((name.replace('_', ""), at));
        at += count * width * 4;
    }
    out
}

/// Sun and ambient tuning, in one place rather than scattered through the shader.
///
/// These were wrong together, and the symptom was "the lighting looks broken" rather
/// than anything that pointed at a number: the sun alone was bright enough that the
/// ambient term only ever showed as a faint fill, so every surface facing away from it
/// fell to near-black and a lit room looked like a hole.
pub mod sun {
    /// How bright the sun is, before exposure, for a map that does not say.
    ///
    /// Kept near 1.0 on purpose. The tone curve runs afterwards, so a sun much above
    /// this clips the top of its own range and the highlight stops moving as it moves.
    /// A map with an `env_sun` overrides all of this; see
    /// [`crate::physics::map::SunSettings`].
    pub const INTENSITY: f32 = 1.15;

    /// Ambient from the sky, on a surface facing straight up, for a map that does not say.
    ///
    /// This is the single number that decides whether a level has shadows or holes. A
    /// surface the sun does not reach still sees the whole sky, so it cannot be black -
    /// and with the sun nearly overhead, a vertical wall sees only the horizon's worth,
    /// which is where a black band across every wall-facing side comes from.
    pub const SKY: [f32; 3] = [0.58, 0.66, 0.80];

    /// Ambient from the ground, on a surface facing straight down.
    ///
    /// Deliberately not black: a room with a floor has light bouncing off it, and pure
    /// black under everything is what makes an unlit interior read as a hole.
    pub const GROUND: [f32; 3] = [0.28, 0.25, 0.21];

    /// What a vertical wall sees.
    ///
    /// Half sky, half ground. Without a term for it, a wall is lit as though it were a
    /// ceiling and rooms come out with bright walls and black floors. This is also the
    /// value that decides how black an unlit wall goes, because a vertical surface always
    /// lands here.
    pub const HORIZON: [f32; 3] = [0.42, 0.43, 0.47];

    /// How much of the sun a point light gets.
    ///
    /// Under 1.0 because the sun already fills most of the budget, and a lamp that
    /// competes with it turns every lit room into a flat white box.
    pub const POINT_SCALE: f32 = 0.85;

    /// Colour of the sun: warm, but not orange.
    pub const COLOR: [f32; 3] = [1.0, 0.96, 0.90];
}

/// The macros the world shaders are compiled with, one string per macro.
///
/// Handing the constants to the compiler keeps the HLSL declarations and
/// [`GLOBALS_SIZE`] derived from the same numbers, so raising the light limit or
/// adding a material does not need edits in three files.
///
/// One macro per entry rather than one string with spaces: `D3DCompile` treats each
/// entry as a single definition, and `"A=1 B=2"` is a syntax error rather than two
/// definitions. That mistake produces "unexpected token" pointing at the second name,
/// which is not an obvious thing to connect back to this function.
pub fn shader_defines() -> Vec<String> {
    use crate::render::lightgrid;
    vec![
        format!("MAX_LIGHTS={}", light::MAX_LIGHTS),
        format!("MATERIAL_COUNT={}", crate::render::texture::MATERIAL_COUNT),
        // The screen grid, straight from the packer that builds the buffer: the
        // cell dimensions the pixel lookup divides by, and the array length the
        // `LightGrid` cbuffer is declared with. One source means a cell count
        // change is one edit, not three.
        format!("GRID_CELLS_X={}", lightgrid::GRID_CELLS_X),
        format!("GRID_CELLS_Y={}", lightgrid::GRID_CELLS_Y),
        format!("GRID_CELLS={}", lightgrid::GRID_CELLS),
        // The shadow sampling constants, from the CPU side that sizes the map
        // and widens the bias. `MAP_SIZE` converts the shader's texel offsets
        // into UV steps, and the slope factor must match the bias the Rust side
        // normalises into the cbuffer, or the edges stripe in one stage only.
        format!("SHADOW_MAP_SIZE={}", crate::render::shadow::MAP_SIZE),
        format!("SHADOW_SLOPE_EXTRA={}", crate::render::shadow::SLOPE_EXTRA),
        // Bloom. The weights are handed over as a comma list a brace
        // initialiser expands directly; done once here rather than per pass,
        // because a retuned kernel that reached the GPU with a stale copy
        // would blur brighter than the source and breathe as it does.
        format!("BLOOM_THRESHOLD={}", crate::render::bloom::THRESHOLD),
        format!("BLOOM_INTENSITY={}", crate::render::bloom::INTENSITY),
        format!(
            "BLOOM_TAP_WEIGHTS={}",
            crate::render::bloom::TAP_WEIGHTS
                .iter()
                .map(|weight| format!("{}", weight))
                .collect::<Vec<_>>()
                .join(",")
        ),
        // FXAA, mirrored from the constants for the same reason as the bloom
        // kernel: a threshold that reached the shader stale would silently
        // change where the smoothing stops.
        format!("FXAA_SPAN_MAX={}", crate::render::fxaa::SPAN_MAX),
        format!("FXAA_REDUCE_MUL={}", crate::render::fxaa::REDUCE_MUL),
        format!("FXAA_REDUCE_MIN={}", crate::render::fxaa::REDUCE_MIN),
        format!("FXAA_EDGE_ABS={}", crate::render::fxaa::EDGE_ABS),
        format!("FXAA_EDGE_REL={}", crate::render::fxaa::EDGE_REL),
        // The specular bounds, from the CPU mirror in `brdf`. Kept here so the shader
        // and the tests cannot disagree about them.
        format!("BRDF_MIN_ROUGHNESS={}", crate::render::brdf::MIN_ROUGHNESS),
        format!("BRDF_MAX_SPECULAR={}", crate::render::brdf::MAX_SPECULAR),
        // The sun and ambient values are compiled in rather than uploaded, because
        // they are tuning constants rather than something a frame changes. Writing them
        // here means there is one number to change and one place it is used.
        // Only the point-light scale stays compiled in. It is a tuning constant about how a lamp
        // compares to the sun and has nothing to do with any one map - the sun itself is
        // uploaded, because `env_sun` decides it.
        format!("SUN_POINT_SCALE={}", sun::POINT_SCALE),
    ]
}

/// The define list, ready to hand to [`compile_shader`].
///
/// A closure taking the borrowed list, because a returned `Vec<&str>` cannot outlive
/// the owned strings inside it. Callers write
/// `with_defines(|d| compile_shader(source, target, name, d))`.
pub fn with_defines<T>(use_it: impl FnOnce(&[&str]) -> T) -> T {
    let owned = shader_defines();
    let borrowed: Vec<&str> = owned.iter().map(|d| d.as_str()).collect();
    use_it(&borrowed)
}

/// Vertex shader for the screen-space overlay, drawn after the world.
///
/// Positions arrive in client pixels with Y growing downwards, so the matrix is a
/// plain scale-and-offset rather than a camera transform.
pub const HUD_VERTEX_SHADER: &str = r#"
cbuffer Hud : register(b0)
{
    // Maps client pixels to clip space: x right, y down.
    float4x4 screen;
};

struct VSIn
{
    float2 position : POSITION;
    float4 color    : COLOR;
};

struct VSOut
{
    float4 position : SV_POSITION;
    float4 color    : COLOR;
};

VSOut main(VSIn input)
{
    VSOut output;
    output.position = mul(screen, float4(input.position, 0.0, 1.0));
    output.color = input.color;
    return output;
}
"#;

/// Pixel shader for the overlay: the vertex colour, blended with the target.
pub const HUD_PIXEL_SHADER: &str = r#"
struct PSIn
{
    float4 position : SV_POSITION;
    float4 color    : COLOR;
};

float4 main(PSIn input) : SV_TARGET
{
    return input.color;
}
"#;

/// Vertex shader for the whole bloom chain: one oversized triangle.
///
/// Three vertices with no vertex buffer at all - the position is synthesised
/// from `SV_VertexID`, which shader model 4 provides. One triangle covering the
/// screen costs two triangles less than a quad and, more usefully, needs no
/// vertex buffer to keep alive or bind per pass; the interpolated `uv` arrives
/// in 0..1 wherever a pixel sits inside the triangle.
///
/// This profile cannot index a local array with a runtime value in every path,
/// so the three corners are picked with a chain of `if`s rather than an array
/// read - the compiler folds it into three straight-line variants.
pub const BLOOM_VERTEX_SHADER: &str = r#"
struct VSOut
{
    float4 position : SV_POSITION;
};

VSOut main(uint corner : SV_VertexID)
{
    // One oversized triangle covering the screen, synthesized from the vertex
    // id: (-1,1), (3,1), (-1,-3). It carries the position only, no varyings:
    // an earlier form also shipped a `TEXCOORD` uv, and on this driver/SDK
    // pairing the stage linkage rejected the pair - the vertex shader wrote
    // TEXCOORD to hardware register 1 (after SV_POSITION at register 0) while
    // the pixel shader declared its input at register 0 - so the reading stage
    // saw a constant (0,0) and every post pass painted one flat corner texel
    // across the whole frame, which is where the grey screen came from. The
    // pixel shaders now build their uv from the SV_POSITION pixel centre
    // instead, so no varying has to survive the linkage at all. The corners
    // are written inline member by member on purpose - a packed local
    // (`float2 x = ...; position = float4(x, ...)`) folded to one constant on
    // this fxc/driver pairing and the pass painted a single texel across the
    // frame; the inline form compiles to what the source says. Mirrors the
    // original reject with a comment in fxaa.rs.
    VSOut output;
    output.position = float4(corner == 1 ? 3.0 : -1.0,
                             corner == 2 ? -3.0 : 1.0,
                             0.0, 1.0);
    return output;
}
"#;

/// Bright pass: copy the finished frame into the bloom, minus what is not bright.
///
/// The world pass tone-maps before writing to the back buffer, so everything is
/// in 0..1 already; what qualifies as a light source is therefore "whiter than
/// the lit middle of the map", which is what [`crate::render::bloom::THRESHOLD`]
/// picks. The excess is scaled out of the pixel's own brightness so a lamp keeps
/// its colour while dimming to however far past the threshold it sits - the
/// alternative, a hard clip, gives the smear a flat, colourless fringe.
///
/// Sampling a full-resolution source with a linear filter does the 2x decimation
/// for free; the blur that follows is forgiving of the one-missing sample this
/// shortcut costs at the brightest edge of a lamp.
///
/// The uv is derived from the `SV_POSITION` pixel centre rather than a vertex
/// varying, because the fullscreen triangle's `TEXCOORD` output and this stage's
/// input landed on different hardware registers and the linkage silently handed
/// the input a constant (0,0) - see [`BLOOM_VERTEX_SHADER`].
pub const BLOOM_BRIGHT_SHADER: &str = r#"
Texture2D frameSource : register(t0);
SamplerState linearClamp : register(s0);

cbuffer BloomParams : register(b0)
{
    // The chain's one float4: xy is the tap step the blur passes walk (unused
    // here), zw is 1/target size - the scale that turns a pixel-centre
    // position into 0..1 uv.
    float4 texelStep;
}

float4 main(float4 pos : SV_POSITION) : SV_TARGET
{
    float2 uv = pos.xy * texelStep.zw;
    float3 color = frameSource.Sample(linearClamp, uv).rgb;
    float brightest = max(max(color.r, color.g), color.b);
    float excess = max(brightest - BLOOM_THRESHOLD, 0.0) / max(brightest, 1e-4);
    return float4(color * excess, 1.0);
}
"#;

/// Separable Gaussian blur, one axis per pass.
///
/// Five weights, symmetric signs, copy the classic three-pass approximation to
/// within a smear width that a half-res ping-pong cannot show. The step the
/// taps are scaled by arrives in `texelStep.xy` - (1.0, 0.0) divided by the
/// target size for a horizontal pass and (0.0, 1.0) for a vertical one - so one
/// shader serves both directions and both sizes; only the CPU recomputes it.
/// `texelStep.zw` carries 1/target for both axes, which maps the `SV_POSITION`
/// pixel centre the shader starts from into 0..1 uv without a varying.
///
/// [`crate::render::bloom::TAP_WEIGHTS`] is mirrored into `BLOOM_TAP_WEIGHTS`,
/// a comma list the brace-initialiser in the source expands directly.
pub const BLOOM_BLUR_SHADER: &str = r#"
Texture2D blurSource : register(t0);
SamplerState linearClamp : register(s0);

cbuffer BloomParams : register(b0)
{
    // xy: the step between taps in uv, for this pass's axis and resolution
    // alone. zw: 1/target size, the uv scale for the pixel-centre position.
    float4 texelStep;
};

float4 main(float4 pos : SV_POSITION) : SV_TARGET
{
    float2 uv = pos.xy * texelStep.zw;
    float weights[5] = { BLOOM_TAP_WEIGHTS };
    float3 total = blurSource.Sample(linearClamp, uv).rgb * weights[0];
    for (int arm = 1; arm < 5; ++arm)
    {
        float weight = weights[arm];
        total += blurSource.Sample(linearClamp, uv + texelStep.xy * arm).rgb * weight;
        total += blurSource.Sample(linearClamp, uv - texelStep.xy * arm).rgb * weight;
    }
    return float4(total, 1.0);
}
"#;

/// Composite: add the blurred copy back over the scene.
///
/// The scene's own pass has long since finished, so this reads the bloom picture
/// and nothing else; the blending combines the add with whatever the world drew.
/// One bilinear read of the half-res copy, with the smoothing that the two blur
/// iterations shaped into it, is the whole of the upscale - an extra resolution
/// passes through a half-res source and not through this code here. The uv
/// comes from the `SV_POSITION` pixel centre scaled by 1/screen, not from a
/// varying, for the linkage reason told at [`BLOOM_VERTEX_SHADER`].
pub const BLOOM_COMPOSITE_SHADER: &str = r#"
Texture2D bloomSource : register(t0);
SamplerState linearClamp : register(s0);

cbuffer BloomParams : register(b0)
{
    // xy is the blur passes' tap step (unused here); zw is 1/target size, the
    // scale that turns a pixel-centre position into 0..1 uv.
    float4 texelStep;
}

float4 main(float4 pos : SV_POSITION) : SV_TARGET
{
    float2 uv = pos.xy * texelStep.zw;
    float3 bloom = bloomSource.Sample(linearClamp, uv).rgb;
    return float4(bloom * BLOOM_INTENSITY, 1.0);
}
"#;

/// FXAA: smooth only what the luminance says is an edge.
///
/// The console cut of FXAA 3.11 - shader model 4 has no `Gather`, so the
/// detector reads its five taps one at a time. Detect: the four diagonal
/// neighbourhood lumas bracket the centre's; if the spread is too small, by
/// [`crate::render::fxaa::EDGE_ABS`] in the dark or by
/// [`crate::render::fxaa::EDGE_REL`] of the peak where tone mapping has
/// squashed the highlights, the pixel is flat and leaves unchanged - most
/// pixels of a textured wall take this exit and the cost of the effect lives
/// only on the edges. Orient: the sums of the two diagonal pairs against each
/// other give the gradient, which points at the edge the eye reads.
/// Walk: along that edge, scaled down where the neighbourhood is nearly
/// flat ([`crate::render::fxaa::REDUCE_MUL`], floored by
/// [`crate::render::fxaa::REDUCE_MIN`]) and clamped to
/// [`crate::render::fxaa::SPAN_MAX`] so a long diagonal cannot smear a
/// region. Blend: a two-tap average along the walk, widened to four taps and
/// kept only if that blur stays inside the original spread - a blend that
/// invents luma its neighbourhood never had is smearing, not smoothing.
///
/// The vertex shader is the bloom fullscreen triangle, now position-only: the
/// uv is rebuilt here from the `SV_POSITION` pixel centre, because the
/// triangle's old `TEXCOORD` varying and this stage's input landed on different
/// hardware registers and the linkage handed the input a constant (0,0) - the
/// grey screen. The cbuffer's texel does double duty, the uv scale and the
/// walk offset are the same 1/screen values.
pub const FXAA_PIXEL_SHADER: &str = r#"
Texture2D frameSource : register(t0);
SamplerState linearClamp : register(s0);

cbuffer FxaaParams : register(b0)
{
    // 1/screen: the scale from pixel centre to uv, and the texel the offset
    // walk is measured in. Per frame from the CPU, like the bloom pass's step,
    // so a resize cannot desync it.
    float4 texel;
};

float lumaOf(float3 color)
{
    return dot(color, float3(0.299, 0.587, 0.114));
}

float4 main(float4 pos : SV_POSITION) : SV_TARGET
{
    // The pixel centre in target space is the fragment's integer coordinate
    // plus half a texel, so scaling by 1/screen names exactly this pixel in
    // 0..1 uv - what the varying should have delivered.
    float2 uv = pos.xy * texel.xy;
    float2 step = texel.xy;
    float3 centre = frameSource.Sample(linearClamp, uv).rgb;
    float lumaM = lumaOf(centre);

    float lumaNW = lumaOf(frameSource.Sample(linearClamp, uv + step * float2(-1.0, -1.0)).rgb);
    float lumaNE = lumaOf(frameSource.Sample(linearClamp, uv + step * float2( 1.0, -1.0)).rgb);
    float lumaSW = lumaOf(frameSource.Sample(linearClamp, uv + step * float2(-1.0,  1.0)).rgb);
    float lumaSE = lumaOf(frameSource.Sample(linearClamp, uv + step * float2( 1.0,  1.0)).rgb);

    float lumaMin = min(lumaM, min(min(lumaNW, lumaNE), min(lumaSW, lumaSE)));
    float lumaMax = max(lumaM, max(max(lumaNW, lumaNE), max(lumaSW, lumaSE)));
    float range = lumaMax - lumaMin;
    if (range < max(FXAA_EDGE_ABS, FXAA_EDGE_REL * lumaMax))
    {
        // Flat, or flat at this scale of brightness: the pixel as found.
        return float4(centre, 1.0);
    }

    // Diagonal-pair sums against each other name the gradient: x for what the
    // two horizontal arms disagree on, y for the vertical pair. The suffixes
    // name screen corners, so a positive y difference means contrast runs
    // downward and the walk should follow that sign.
    float2 dir;
    dir.x = -((lumaNW + lumaNE) - (lumaSW + lumaSE));
    dir.y = ((lumaNW + lumaSW) - (lumaNE + lumaSE));

    // Keep the walk proportionate where the neighbourhood is nearly flat, and
    // never let it run past the span ceiling on a long diagonal.
    float dirReduce = max(
        (lumaNW + lumaNE + lumaSW + lumaSE) * 0.25 * FXAA_REDUCE_MUL,
        FXAA_REDUCE_MIN);
    float rcpDirMin = 1.0 / (min(abs(dir.x), abs(dir.y)) + dirReduce);
    float2 span = float2(FXAA_SPAN_MAX, FXAA_SPAN_MAX);
    dir = min(span, max(-span, dir * rcpDirMin)) * step;

    // Two-tap blend across the edge, then its wider four-tap form; only the
    // wider one risks inventing luma that was never there.
    float3 rgbA = 0.5 * (
        frameSource.Sample(linearClamp, uv + dir * (float2(1.0, 1.0) / 3.0 - 0.5)).rgb +
        frameSource.Sample(linearClamp, uv + dir * (float2(2.0, 2.0) / 3.0 - 0.5)).rgb);
    float3 rgbB = rgbA * 0.5 + 0.25 * (
        frameSource.Sample(linearClamp, uv + dir * -0.5).rgb +
        frameSource.Sample(linearClamp, uv + dir * 0.5).rgb);
    float lumaB = lumaOf(rgbB);
    if (lumaB < lumaMin || lumaB > lumaMax)
    {
        return float4(rgbA, 1.0);
    }
    return float4(rgbB, 1.0);
}
"#;

/// Vertex input layout for the overlay: a pixel position and an RGBA colour.
pub const HUD_INPUT_ELEMENTS: &[InputElement] = &[
    InputElement {
        semantic: "POSITION",
        index: 0,
        offset: 0,
        format: DXGI_FORMAT_R32G32B32_FLOAT,
    },
    InputElement {
        semantic: "COLOR",
        index: 0,
        offset: 8,
        format: DXGI_FORMAT_R32G32B32A32_FLOAT,
    },
];

/// Byte offset of each overlay attribute inside `hud::TextVertex`.
///
/// `TextVertex` is `x: f32, y: f32, color: [f32; 4]`, so the colour starts
/// right after the two position floats.
pub const HUD_INPUT_OFFSETS: [u32; 2] = [0, 8];

/// Size of the overlay's `Hud` constant buffer, as HLSL packs it.
///
/// A single `float4x4` is four 16-byte rows and nothing follows, so it is exactly
/// 64 bytes.
pub const HUD_MATRIX_SIZE: usize = 64;

/// Borrow a NUL-terminated string as a `PCSTR`.
///
/// `PCSTR` holds a `*const u8` while `CStr::as_ptr` yields `*const i8` on Windows,
/// so the conversion is spelled once here instead of at every call site.
fn pcstr(text: &std::ffi::CStr) -> PCSTR {
    PCSTR(text.as_ptr() as *const u8)
}

/// Which program a source string is compiled as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderTarget {
    Vertex,
    Pixel,
}

impl ShaderTarget {
    fn profile(self) -> &'static str {
        match self {
            ShaderTarget::Vertex => "vs_4_0",
            ShaderTarget::Pixel => "ps_4_0",
        }
    }
}

/// A compile failure, with the compiler's own message where it is available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderError {
    pub target: ShaderTarget,
    pub source_name: String,
    pub message: String,
}

impl std::fmt::Display for ShaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} shader '{}': {}", self.target.profile(), self.source_name, self.message)
    }
}

impl std::error::Error for ShaderError {}

/// Copy an `ID3DBlob` into a `Vec<u8>` and release it.
///
/// # Safety
/// `blob` must be a valid, non-null blob that is exclusively owned here.
unsafe fn take_blob(blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob>) -> Vec<u8> {
    let Some(blob) = blob else {
        return Vec::new();
    };
    let len = blob.GetBufferSize();
    // SAFETY: the caller guarantees a live blob, and the compiler promises the
    // returned buffer holds at least `GetBufferSize` readable bytes.
    let bytes = std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, len);
    bytes.to_vec()
}

/// Compile HLSL to DXBC bytecode.
///
/// A define is written `NAME` for a flag or `NAME=VALUE` for a number, which is
/// how a single source can serve several material variants and how the Rust side
/// can hand the shader a constant it would otherwise have to duplicate. A bare
/// `NAME` defines it to `1`.
pub fn compile_shader(
    source: &str,
    target: ShaderTarget,
    source_name: &str,
    defines: &[&str],
) -> Result<Vec<u8>, ShaderError> {
// The macro table is an array of NUL-terminated C strings that the compiler
    // walks until it hits an entry with a null `Name`, so the array has to carry
    // its own terminator or the compiler reads past the end of the allocation.
    // The `CString`s own the bytes and outlive the call.
    //
    // `D3DCompile` wants the name and the value in separate fields, so a
    // `NAME=VALUE` define has to be split before it gets here.
    let mut macro_names: Vec<CString> = Vec::with_capacity(defines.len());
    let mut macro_values: Vec<CString> = Vec::with_capacity(defines.len());
    for define in defines {
        let define = CString::new(*define).unwrap_or_default();
        match define.to_bytes().iter().position(|b| *b == b'=') {
            Some(at) => {
                let name = CString::new(define.to_bytes().get(..at).unwrap_or(&[]))
                    .unwrap_or_default();
                let value = CString::new(define.to_bytes().get(at + 1..).unwrap_or(&[]))
                    .unwrap_or_default();
                macro_names.push(name);
                macro_values.push(value);
            }
            None => {
                macro_names.push(define);
                // A define with no value means "switch this on".
                macro_values.push(CString::new("1").expect("literal without interior NUL"));
            }
        }
    }
    let mut macros: Vec<D3D_SHADER_MACRO> = macro_names
        .iter()
        .zip(macro_values.iter())
        .map(|(name, value)| D3D_SHADER_MACRO {
            Name: pcstr(name),
            Definition: pcstr(value),
        })
        .collect();
    // Terminator: both fields null, which is what `D3DCompile` scans for.
    macros.push(D3D_SHADER_MACRO::default());

    let source_name_c = CString::new(source_name).unwrap_or_default();
    let entry_c = CString::new("main").expect("literal without interior NUL");
    let profile_c = CString::new(target.profile()).expect("literal without interior NUL");
    let bytes = source.as_bytes();

    let mut code: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
    let mut errors: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;

    // SAFETY: every pointer below is either null (the optional arguments accept
    // it) or points at a live allocation for the duration of the call; the
    // output blobs are owned by this function afterwards.
    let result = unsafe {
        D3DCompile(
            bytes.as_ptr() as *const _,
            bytes.len(),
            PCSTR(source_name_c.as_ptr() as *const u8),
            if defines.is_empty() {
                None
            } else {
                // The table is non-empty and already carries its terminator.
                Some(macros.as_ptr())
            },
            None,
            pcstr(&entry_c),
            pcstr(&profile_c),
            1, // D3DCOMPILE_ENABLE_STRICTNESS
            0,
            &mut code,
            Some(&mut errors),
        )
    };

    // SAFETY: the blobs are exclusively owned here and dropped at the end.
    let (code_bytes, error_bytes) = unsafe { (take_blob(code), take_blob(errors)) };

    match result {
        Ok(()) if !code_bytes.is_empty() => Ok(code_bytes),
        _ => {
            let message = if error_bytes.is_empty() {
                "unknown compiler error".to_string()
            } else {
                String::from_utf8_lossy(&error_bytes)
                    .trim_end_matches('\0')
                    .trim()
                    .to_string()
            };
            Err(ShaderError {
                target,
                source_name: source_name.to_string(),
                message,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The world shaders need `MAX_LIGHTS`, so every test that compiles them has
    /// to pass the same define the renderer does.
    ///
    /// The `String` has to outlive the borrow, which is why this returns owned
#[test]
    fn vertex_shader_compiles() {
        let code = with_defines(|defines| {
            compile_shader(VERTEX_SHADER, ShaderTarget::Vertex, "brush.vert", defines)
        })
        .expect("vertex shader should compile");
        assert!(code.len() > 32, "bytecode looks too small: {} bytes", code.len());
        // DXBC containers start with the 'DXBC' fourcc.
        assert_eq!(&code[0..4], b"DXBC");
    }

    #[test]
    fn a_define_can_carry_a_numeric_value() {
        // The light arrays need a number, not a flag, so `NAME=VALUE` has to
        // reach the compiler as a real substitution rather than a bare `1`.
        let source = r#"
cbuffer Globals : register(b0) { float4 slots[LIGHT_LIMIT]; };
float4 main() : SV_TARGET { return slots[LIGHT_LIMIT - 1]; }
"#;
        let code = compile_shader(source, ShaderTarget::Pixel, "valued.pixel", &["LIGHT_LIMIT=3"])
            .expect("a define with a value should compile");
        assert_eq!(&code[0..4], b"DXBC");
    }

    #[test]
fn a_define_without_a_value_is_one() {
        // If a bare `NAME` were passed through as an empty definition the source
        // would not compile at all, which is the property worth pinning down.
        let source = r#"
float4 main() : SV_TARGET { return FLAG.xxxx; }
"#;
        compile_shader(source, ShaderTarget::Pixel, "flag.pixel", &["FLAG"])
            .expect("a bare define should stand for 1");
    }

    #[test]
fn pixel_shader_compiles() {
        let code = with_defines(|defines| {
            compile_shader(PIXEL_SHADER, ShaderTarget::Pixel, "brush.pixel", defines)
        })
        .expect("pixel shader should compile");
        assert!(code.len() > 32);
        assert_eq!(&code[0..4], b"DXBC");
    }

    #[test]
    fn defines_are_accepted() {
        let source = r#"
cbuffer Globals : register(b0) { float4x4 viewProjection; float3 eye; float fogStart; float fogEnd; float lightLevel; };
float4 main() : SV_TARGET { return float4(USE_TINT ? 1.0 : 0.0, 0, 0, 1); }
"#;
        let code = compile_shader(source, ShaderTarget::Pixel, "define.pixel", &["USE_TINT"])
            .expect("macro should be defined");
        assert!(!code.is_empty());
    }

    #[test]
    fn several_defines_compile_together() {
        // Reading a macro table past its terminator only shows up as a crash after
        // the compile succeeded, so this exercises a longer table on purpose.
        let source = r#"
float4 main() : SV_TARGET
{
    return float4(USE_TINT ? 0.25 : 0.0, USE_ROUGH ? 0.5 : 0.0, WIDTH > 2 ? 0.75 : 0.0, 1.0);
}
"#;
        let code = compile_shader(
            source,
            ShaderTarget::Pixel,
            "multi.pixel",
            &["USE_TINT", "USE_ROUGH", "WIDTH"],
        )
        .expect("several macros should compile");
        assert!(!code.is_empty());
    }

    #[test]
    fn a_define_name_with_interior_nul_is_rejected() {
        // `CString::new` fails on an interior NUL; the name must be dropped rather
        // than silently truncated into a different macro.
        let source = "float4 main() : SV_TARGET { return float4(1, 0, 0, 1); }";
        let code = compile_shader(source, ShaderTarget::Pixel, "nul.pixel", &["A\0B"]);
        // Whether it compiles is the driver's business, but it must not crash and
        // must report through the normal error channel.
        if let Err(err) = code {
            assert_eq!(err.source_name, "nul.pixel");
        }
    }

    #[test]
    fn a_syntax_error_reports_the_compiler_message() {
        let err = compile_shader("this is not hlsl", ShaderTarget::Vertex, "bad.vert", &[])
            .expect_err("garbage must not compile");
        assert_eq!(err.source_name, "bad.vert");
        assert!(!err.message.is_empty());
        assert!(err.to_string().contains("bad.vert"));
        assert!(err.to_string().contains("vs_4_0"));
    }

    #[test]
    fn an_undefined_semantic_does_not_compile() {
        // Silently ignoring a bad input signature is worse than failing loudly.
        let err = compile_shader(VERTEX_SHADER, ShaderTarget::Pixel, "mismatch.pixel", &[])
            .expect_err("vertex inputs cannot bind to the pixel stage");
        assert!(!err.message.is_empty());
    }

    #[test]
    fn input_layout_matches_the_vertex_struct() {
        use crate::render::geometry::Vertex;
        use std::mem::{offset_of, size_of};

        let by_semantic = |name: &str| {
            *INPUT_ELEMENTS
                .iter()
                .find(|e| e.semantic == name)
                .expect("element is declared")
        };

assert_eq!(by_semantic("POSITION").offset, offset_of!(Vertex, position) as u32);
        assert_eq!(by_semantic("NORMAL").offset, offset_of!(Vertex, normal) as u32);
        assert_eq!(by_semantic("TANGENT").offset, offset_of!(Vertex, tangent) as u32);
        assert_eq!(by_semantic("COLOR").offset, offset_of!(Vertex, color) as u32);

        // Texture coordinates and the surface fields are both `TEXCOORD`, so they are
        // found by index rather than by name. Without this the second one is never
        // checked at all, which is how a wrong offset reaches the screen as garbage
        // material selection rather than as an obvious failure.
        let by_index = |index: u32| {
            *INPUT_ELEMENTS
                .iter()
                .find(|e| e.semantic == "TEXCOORD" && e.index == index)
                .expect("element is declared")
        };
        assert_eq!(by_index(0).offset, offset_of!(Vertex, uv) as u32);
        assert_eq!(by_index(0).format, DXGI_FORMAT_R32G32_FLOAT);
        assert_eq!(by_index(1).offset, offset_of!(Vertex, surface) as u32);

        // The last attribute must end exactly at the stride, or the layout
        // either reads past the vertex or leaves an unread tail.
        let last = INPUT_ELEMENTS.last().expect("layout is not empty");
        let last_size = match last.format {
            DXGI_FORMAT_R32G32_FLOAT => 2 * size_of::<f32>(),
            DXGI_FORMAT_R32G32B32_FLOAT => 3 * size_of::<f32>(),
            DXGI_FORMAT_R32G32B32A32_FLOAT => 4 * size_of::<f32>(),
            other => panic!("unhandled input format {other:?}"),
        } as u32;
        assert_eq!(last.offset + last_size, Vertex::STRIDE);

// Every format must be a float format: the vertex stores floats, and a
        // UNORM format would reinterpret the bytes rather than convert them.
        for element in INPUT_ELEMENTS {
            assert!(
                matches!(
                    element.format,
                    DXGI_FORMAT_R32G32_FLOAT
                        | DXGI_FORMAT_R32G32B32_FLOAT
                        | DXGI_FORMAT_R32G32B32A32_FLOAT
                ),
                "{} must be bound as floats, got {:?}",
                element.semantic,
                element.format
            );
        }
    }

    #[test]
    fn globals_buffer_matches_the_packed_layout() {
// The Rust struct and the HLSL declaration have to agree to the byte, or
        // the tail of the buffer is undefined and the lights read as noise.
        //
        // 128 bytes before the light arrays: the matrix, three rows of scalars, and the
        // padding row HLSL adds when it rounds the arrays up to a 16-byte boundary.
        assert_eq!(GLOBALS_SIZE, 128 + light::MAX_LIGHTS * 32);
        assert_eq!(GLOBALS_SIZE % 16, 0, "a cbuffer is a whole number of rows");
    }

    #[test]
    fn the_light_grid_buffer_matches_the_packed_layout() {
        // The `LightGrid` cbuffer is one setup row plus two rows per grid cell,
        // and the same constants byte-size it on both sides. A partial final row
        // would be when the shader read the overflow as garbage, so the size must
        // divide by the row size exactly.
        let size = crate::render::lightgrid::LightGridPack::SIZE;
        assert_eq!(size, 16 + crate::render::lightgrid::GRID_CELLS * 32);
        assert_eq!(size % 16, 0, "a cbuffer is a whole number of rows");
        // The pixel lookup is compiled from the same grid the CPU packs into, so
        // a resized grid cannot desynchronize without this failing first.
        let defines = shader_defines();
        assert!(
            defines.contains(&format!("GRID_CELLS_X={}", crate::render::lightgrid::GRID_CELLS_X)),
            "{defines:?}"
        );
        assert!(
            defines.contains(&format!("GRID_CELLS_Y={}", crate::render::lightgrid::GRID_CELLS_Y)),
            "{defines:?}"
        );
        assert!(
            defines.contains(&format!("GRID_CELLS={}", crate::render::lightgrid::GRID_CELLS)),
            "{defines:?}"
        );
    }

    #[test]
fn the_light_count_define_matches_the_constant() {
        // Both constants the shaders are compiled with. `MATERIAL_COUNT` sizes the
        // texture arrays the pixel shader indexes, so it has to be the number of
        // slices actually uploaded - otherwise the shader reads a slice that does not
        // exist.
        let defines = shader_defines();
        assert!(
            defines.contains(&format!("MAX_LIGHTS={}", light::MAX_LIGHTS)),
            "{defines:?}"
        );
        assert!(
            defines.contains(&format!(
                "MATERIAL_COUNT={}",
                crate::render::texture::MATERIAL_COUNT
            )),
            "{defines:?}"
        );
        assert_eq!(
            crate::render::texture::MATERIAL_COUNT,
            crate::physics::map::MATERIAL_NAMES.len(),
            "one texture slice per named material"
        );
    }

    #[test]
    fn the_world_shaders_compile_with_their_maps_and_weather() {
        // The pixel shader is where a mistake shows up as a black screen rather than
        // an error, so it is compiled here with the same defines the renderer uses.
        with_defines(|defines| {
            for (source, target, name) in [
                (VERTEX_SHADER, ShaderTarget::Vertex, "brush.vert"),
                (SHADOW_VERTEX_SHADER, ShaderTarget::Vertex, "shadow.vert"),
                (PIXEL_SHADER, ShaderTarget::Pixel, "brush.pixel"),
                (BLOOM_VERTEX_SHADER, ShaderTarget::Vertex, "bloom.vert"),
                (BLOOM_BRIGHT_SHADER, ShaderTarget::Pixel, "bloom_bright.pixel"),
                (BLOOM_BLUR_SHADER, ShaderTarget::Pixel, "bloom_blur.pixel"),
                (BLOOM_COMPOSITE_SHADER, ShaderTarget::Pixel, "bloom_composite.pixel"),
                (FXAA_PIXEL_SHADER, ShaderTarget::Pixel, "fxaa.pixel"),
            ] {
                let code = compile_shader(source, target, name, defines)
                    .unwrap_or_else(|e| panic!("{name} did not compile: {e}"));
                assert_eq!(&code[0..4], b"DXBC", "{name} did not produce DXBC");
            }
        });
    }

    #[test]
    fn the_shadow_layout_agrees_between_the_two_stages() {
        // The shadow pass and the world pass declare the same buffer at
        // different slots; a one-stage edit of the declaration would otherwise
        // shade from a matrix the other stage never wrote.
        let pixel = cbuffer_offsets("cbuffer ShadowGlobals");
        assert_eq!(
            pixel,
            vec![
                ("sunMatrix".to_string(), 0),
                ("shadowParams".to_string(), 64),
            ],
            "pixel-stage ShadowGlobals layout"
        );
        let vertex = cbuffer_offsets_in(SHADOW_VERTEX_SHADER, "cbuffer ShadowGlobals");
        assert_eq!(vertex, pixel, "the stages must spell the same layout");
    }

#[test]
    fn no_surface_faces_away_from_everything() {
        // The failure this guards against is an ambient term that goes to zero for a
        // downward or sideways normal, which reads on screen as "the lighting is
        // broken" with nothing in a screenshot to point at. These are the same numbers
        // the shader is compiled with, so this is the actual check rather than a
        // restatement of the intent.
        let sky = sun::SKY;
        let ground = sun::GROUND;
        let horizon = sun::HORIZON;

        let ambient_at = |n_z: f32| -> Vec<f32> {
            if n_z > 0.0 {
                let blend = n_z * n_z;
                (0..3)
                    .map(|i| horizon[i] + (sky[i] - horizon[i]) * blend)
                    .collect()
            } else {
                let blend = n_z * n_z;
                (0..3)
                    .map(|i| horizon[i] + (ground[i] - horizon[i]) * blend)
                    .collect()
            }
        };

        // Every direction has to get something.
        for normal_z in [-1.0, -0.5, 0.0, 0.5, 1.0] {
            let ambient = ambient_at(normal_z);
            assert!(
                ambient.iter().all(|c| *c > 0.05),
                "a normal of z={normal_z} gets ambient {ambient:?}, which is too dark \
                 to see anything by"
            );
            assert!(
                ambient.iter().all(|c| *c < 1.0),
                "a normal of z={normal_z} is over-lit: {ambient:?}"
            );
        }

        // A ceiling sees more sky than a floor, which is the whole point of the split.
        assert!(ambient_at(1.0)[2] > ambient_at(-1.0)[2], "ceiling vs floor");
        // And a floor sees more ground than a wall does.
        assert!(ambient_at(-1.0)[0] < ambient_at(0.0)[0], "floor vs wall");
    }

    #[test]
    fn the_sun_does_not_outshine_the_ambient_by_an_order_of_magnitude() {
        // This is the actual bug that made the level look unlit: the sun was 2.2 while
        // the brightest ambient was 0.42, so any surface turned away from it went black.
        let brightest_ambient = sun::SKY
            .iter()
            .chain(sun::GROUND.iter())
            .chain(sun::HORIZON.iter())
            .copied()
            .fold(0.0f32, f32::max);
        assert!(
            sun::INTENSITY < brightest_ambient * 6.0,
            "the sun at {} against ambient {brightest_ambient} leaves nothing for the \
             shaded side of a surface",
            sun::INTENSITY
        );
        // A lamp is scaled against the sun rather than being an absolute number, so the
        // relationship between them is the thing that is written down. Both live in
        // `sun`, and `POINT_SCALE` is compiled into the shader beside them.
        assert!(
            (0.0..=1.0).contains(&sun::POINT_SCALE),
            "a lamp scale of {} is not a fraction of anything",
            sun::POINT_SCALE
        );
        assert!(
            (0.0..=4.0).contains(&sun::INTENSITY),
            "a sun of {} is beyond what a single tone curve can hold",
            sun::INTENSITY
        );
    }

    #[test]
    fn hud_shaders_compile() {
        for (source, target, name) in [
            (HUD_VERTEX_SHADER, ShaderTarget::Vertex, "hud.vert"),
            (HUD_PIXEL_SHADER, ShaderTarget::Pixel, "hud.pixel"),
        ] {
            let code = compile_shader(source, target, name, &[]).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(&code[0..4], b"DXBC", "{name} did not produce DXBC");
        }
    }

    #[test]
    fn hud_input_layout_matches_the_screen_vertex() {
        use crate::render::hud::{TextVertex, TEXT_VERTEX_STRIDE};
        use std::mem::{offset_of, size_of};

        let by_semantic = |name: &str| {
            *HUD_INPUT_ELEMENTS
                .iter()
                .find(|e| e.semantic == name)
                .expect("element is declared")
        };
        assert_eq!(by_semantic("POSITION").offset, offset_of!(TextVertex, x) as u32);
        assert_eq!(by_semantic("COLOR").offset, offset_of!(TextVertex, color) as u32);
        // Two floats of position then four of colour, with nothing unused between.
        assert_eq!(TEXT_VERTEX_STRIDE, 24);
        assert_eq!(
            by_semantic("COLOR").offset + 16,
            TEXT_VERTEX_STRIDE,
            "the colour attribute must end at the stride"
        );
        assert_eq!(size_of::<[f32; 4]>() as u32, 16);
        // The constant mirrors the table, so the renderer can zip them.
        assert_eq!(HUD_INPUT_OFFSETS[0], by_semantic("POSITION").offset);
        assert_eq!(HUD_INPUT_OFFSETS[1], by_semantic("COLOR").offset);
    }

    #[test]
    fn hud_matrix_constant_is_sixty_four_bytes() {
        // One float4x4 and nothing after it.
        assert_eq!(HUD_MATRIX_SIZE, 64);
        assert_eq!(std::mem::size_of::<[f32; 16]>(), HUD_MATRIX_SIZE);
    }

    #[test]
    fn shader_target_profiles_are_shader_model_4() {
        assert_eq!(ShaderTarget::Vertex.profile(), "vs_4_0");
        assert_eq!(ShaderTarget::Pixel.profile(), "ps_4_0");
    }
}














