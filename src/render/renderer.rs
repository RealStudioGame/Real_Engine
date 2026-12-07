//! Direct3D 11 device, swap chain and the brush draw path.

use std::ffi::CString;

use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_9_3, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDeviceAndSwapChain, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_DEPTH_STENCIL,
    D3D11_BIND_INDEX_BUFFER, D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA,
    D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BUFFER_DESC, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_CLEAR_DEPTH, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_ALWAYS,
D3D11_COMPARISON_LESS_EQUAL, D3D11_COMPARISON_NEVER, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE,
    D3D11_CULL_NONE, D3D11_CREATE_DEVICE_FLAG, D3D11_DEPTH_STENCILOP_DESC,
    D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_DEPTH_STENCIL_DESC, D3D11_DEPTH_STENCIL_VIEW_DESC, D3D11_DEPTH_STENCIL_VIEW_DESC_0,
    D3D11_DEPTH_WRITE_MASK_ALL, D3D11_DEPTH_WRITE_MASK_ZERO,
    D3D11_DSV_DIMENSION_TEXTURE2D, D3D11_FILTER_ANISOTROPIC, D3D11_FILL_SOLID,
    D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_RTV_DIMENSION_TEXTURE2D,
    D3D11_STENCIL_OP_KEEP, D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_DSV, D3D11_TEXTURE2D_DESC,
D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC_0,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0,
    D3D11_TEX2D_RTV, D3D11_TEX2D_SRV, D3D11_TEXTURE_ADDRESS_BORDER, D3D11_TEXTURE_ADDRESS_WRAP, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_DYNAMIC, D3D11_USAGE_IMMUTABLE, D3D11_USAGE_STAGING, D3D11_VIEWPORT, ID3D11BlendState, ID3D11Buffer,
    ID3D11DepthStencilState, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::{
    Common::{
        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN, DXGI_MODE_DESC, DXGI_MODE_SCALING_UNSPECIFIED,
        DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
    },
    IDXGISwapChain, IDXGISwapChain1, DXGI_PRESENT_DO_NOT_WAIT, DXGI_SWAP_CHAIN_DESC,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use crate::math::{Mat4, Vec3};
use crate::render::bloom;
use crate::render::geometry::{Camera, Mesh, Vertex};
use crate::render::light::{Light, LightSet};
use crate::render::lightgrid::{self, LightGridPack};
use crate::render::shadow;
use crate::render::shader::{
    compile_shader, with_defines, InputElement, ShaderTarget, GLOBALS_SIZE, HUD_INPUT_ELEMENTS,
    HUD_MATRIX_SIZE, HUD_PIXEL_SHADER, HUD_VERTEX_SHADER, INPUT_ELEMENTS, PIXEL_SHADER,
    SHADOW_VERTEX_SHADER, VERTEX_SHADER, BLOOM_BLUR_SHADER, BLOOM_BRIGHT_SHADER,
    BLOOM_COMPOSITE_SHADER, BLOOM_VERTEX_SHADER, FXAA_PIXEL_SHADER,
};

/// The sky, as a linear colour before exposure and the tone curve.
///
/// The clear value used to be written straight into the back buffer, which meant the sky
/// skipped the tone curve the whole rest of the picture goes through. Nothing on screen
/// can then be brighter or darker than the sky, whatever `r_exposure` says, and raising
/// the exposure drags the world up towards a sky that never moves - which reads as "the
/// lighting is stuck" rather than as anything about the sky.
const SKY_LINEAR: [f32; 3] = [0.20, 0.28, 0.42];

/// The sky as the overcast a rainy sky actually is.
const SKY_OVERCAST_LINEAR: [f32; 3] = [0.15, 0.17, 0.20];

/// The sky, ready to clear the back buffer with.
///
/// Exposure then the same Reinhard-and-gamma the pixel shader applies, so the sky and the
/// world are read at the same brightness and a level's horizon can match its fog.
pub fn sky_colour(
    exposure: f32,
    rain: f32,
    sun: crate::physics::map::SunSettings,
) -> [f32; 4] {
    let rain = rain.clamp(0.0, 1.0);
    let exposure = exposure.max(0.01);
    let mut out = [0.0f32; 4];
    for channel in 0..3 {
        // The map's own sky colour, brightened by its ambient strength, rather than a
        // constant here. A map with `light_environment` set to a cold blue gets a cold blue
        // sky, and a map with the sun low gets a dimmer one - which is what makes two
        // levels feel like different places rather than the same place with the weather
        // changed.
        let authored = sun.ambient[channel] * sun.ambient_intensity.clamp(0.0, 2.0);
        let clear = SKY_LINEAR[channel] * (0.35 + authored);
        let linear = clear * (1.0 - rain) + SKY_OVERCAST_LINEAR[channel] * rain;
        // The curve from `PIXEL_SHADER`, spelled out rather than shared: it is four lines
        // of arithmetic, and a second copy that can drift is worse than the duplication.
        let mapped = (linear * exposure) / (1.0 + linear * exposure);
        out[channel] = mapped.powf(1.0 / 2.2);
    }
    out[3] = 1.0;
    out
}

/// Distance fog, in world units.
const FOG_START: f32 = 1024.0;
const FOG_END: f32 = 8192.0;

/// How bright the picture is by default.
///
/// Calibrated rather than guessed: `cargo run --release --example frame_stats --
/// rain_valley` renders the level from six angles in clear weather and rain and prints
/// what each frame measures. This value puts a sunlit surface and a surface in shadow
/// either side of the middle of the range, with nothing crushed to black and nothing
/// clipped to white.
pub const DEFAULT_EXPOSURE: f32 = 1.6;

/// The single-threaded device flag, set explicitly so the threading contract with
/// the message pump is obvious rather than inherited from the default.
const DEVICE_FLAGS: u32 = 1;

/// The `D3D11_*_DESC` structs store bind and access flags as plain `u32` bitmasks,
/// while the bindings expose each individual flag as an `i32`-backed newtype.
/// This converts once, at each description that needs a mask.
///
/// The clear flags passed to `ClearDepthStencilView` are already `u32`-backed, so
/// they are passed through as-is.
const fn mask(flag: i32) -> u32 {
    flag as u32
}

/// The constant buffer shared by the vertex and pixel stages.
///
/// The field order mirrors `cbuffer Globals` in the HLSL, and the *padding* is the whole
/// point: HLSL packs a constant buffer into 16-byte rows, and a `float3` always starts a
/// new one. Rust has no such rule - `repr(C)` only stops the compiler reordering, so a
/// `float3` lands wherever the previous field happened to end.
///
/// Getting that wrong is silent and total. With `sun_direction` four bytes early, every
/// field after it is read from the wrong address: the shader sees the exposure value
/// where the rain amount should be and the elapsed time where the exposure should be.
/// The picture then drifts brighter the longer a level is left running, the rain slider
/// does nothing, and nothing anywhere points at a constant buffer. So the padding is
/// spelled out here and `shader::cbuffer_field_offsets` checks this layout against the
/// HLSL declaration itself rather than against a copy of it.
///
/// Row 0..3 is the matrix. Row 4 is `eye` and the three fog scalars. Row 5 is the sun
/// and the weather. Row 6 onwards is the light arrays, which the compiler would align to
/// a row boundary anyway.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Globals {
    /// Occupies rows 0..3, offsets 0..63.
    view_projection: [f32; 16],
    /// Offsets 64..75, with `fog_start` filling the rest of row 4.
    eye: [f32; 3],
    fog_start: f32,
    /// Offsets 80, 84 and 88, which together finish row 4.
    fog_end: f32,
    light_level: f32,
    light_count: f32,
    /// Offset 92 is where this would land without the padding below. HLSL starts the sun
    /// at 96, because a `float3` cannot share a row with the scalar before it - there is
    /// only one float left in the row and a `float3` needs three.
    _row4_pad: f32,
    /// Offsets 96..107, filling row 5 together with the weather scalars.
    sun_direction: [f32; 3],
    /// Offsets 108, 112, 116 and 120: the rest of row 5.
    rain_amount: f32,
    time_seconds: f32,
    exposure: f32,
    show_textures: f32,
    /// Offset 124. The light arrays start at 128, and a `float4` array must be on a row
    /// boundary, so this is what makes the two sides agree about where they begin.
    _row5_pad: f32,
    /// `position.xyz` with `radius` in `w`.
    light_position_radius: [[f32; 4]; crate::render::light::MAX_LIGHTS],
    /// `color.rgb` with `intensity` in `w`.
    light_color_intensity: [[f32; 4]; crate::render::light::MAX_LIGHTS],
}

impl Default for Globals {
    fn default() -> Self {
        Globals {
            view_projection: crate::math::Mat4::IDENTITY.0,
            eye: [0.0; 3],
            fog_start: FOG_START,
            fog_end: FOG_END,
            light_level: 1.0,
            light_count: 0.0,
            _row4_pad: 0.0,
            light_position_radius: [[0.0; 4]; crate::render::light::MAX_LIGHTS],
            light_color_intensity: [[0.0; 4]; crate::render::light::MAX_LIGHTS],
            // Straight down by default, which is what a fixed key light in a room
            // looks like; the weather system moves this when the sky is visible.
            // Down is negative Z: `sunDirection` is where the light travels, and the
            // shader negates it to face the sun.
            sun_direction: [0.0, 0.0, -1.0],
            rain_amount: 0.0,
            time_seconds: 0.0,
            exposure: 1.0,
            show_textures: 1.0,
            _row5_pad: 0.0,
        }
    }
}

/// The weather the renderer draws, read from cvars every frame.
///
/// A plain struct rather than a cvar read inside the renderer, so the same weather can
/// be described in a test and fed to the renderer without a live console.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weather {
    /// 0 dry, 1 raining hard.
    pub rain: f32,
    /// Multiplied over the final colour before the tone curve.
    pub exposure: f32,
    /// Whether the PBR maps are sampled, or surfaces are flat-coloured.
    ///
    /// Off is the diagnostic: it tells a missing texture apart from bad lighting, which
    /// is otherwise impossible to tell from a screenshot.
    pub textures: bool,
    /// Seconds since the level started, which the rain scrolls by.
    pub time: f32,
    /// The sun and the sky, as the map asked for them.
    ///
    /// Part of the weather rather than a setting because that is what it is: the map's
    /// `env_sun` and `light_environment` describe the weather of the place. A map with
    /// neither gets [`Default`], and every map overwrites the field on load, so a level
    /// can never inherit the sun of the level before it.
    pub sun: crate::physics::map::SunSettings,
}

impl Default for Weather {
    fn default() -> Self {
        Weather {
            rain: 0.0,
            exposure: DEFAULT_EXPOSURE,
            textures: true,
            time: 0.0,
            sun: crate::physics::map::SunSettings::default(),
        }
    }
}

/// The sun and ambient constants the shader reads from `cbuffer Sun`.
///
/// Four `float4`s, which is the whole buffer. The three ambient terms are kept apart
/// because a wall sees the horizon's share of the sky and a floor sees the ground's, and
/// collapsing them into one number is what makes a room look lit from the ceiling.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct SunGlobals {
    /// Sun colour in `rgb`, how much of it arrives in `a`.
    color_intensity: [f32; 4],
    /// Sky colour, and how strong the ambient is.
    ambient_sky: [f32; 4],
    /// What a downward-facing surface sees.
    ambient_ground: [f32; 4],
    /// What a vertical wall sees.
    ambient_horizon: [f32; 4],
}

impl SunGlobals {
    const SIZE: usize = 4 * 4 * 4;

    /// Build the buffer from what the map asked for.
    fn from_settings(sun: crate::physics::map::SunSettings) -> SunGlobals {
        // The map gives one ambient colour; the three directions differ in how much of it
        // they see rather than in what colour it is. Scaled here so a vertical wall ends
        // up with the middle of the range whatever the map asked for.
        let strength = sun.ambient_intensity;
        SunGlobals {
            color_intensity: [
                sun.color.x,
                sun.color.y,
                sun.color.z,
                sun.intensity * crate::render::shader::sun::INTENSITY,
            ],
            ambient_sky: [
                sun.ambient.x,
                sun.ambient.y,
                sun.ambient.z,
                strength * 1.15,
            ],
            ambient_ground: [
                sun.ambient.x,
                sun.ambient.y,
                sun.ambient.z,
                strength * 0.55,
            ],
            ambient_horizon: [
                sun.ambient.x,
                sun.ambient.y,
                sun.ambient.z,
                strength * 0.85,
            ],
        }
    }
}

/// The sun's shadow constants, read from `cbuffer ShadowGlobals` at slots b0
/// (shadow pass) and b3 (world pass).
///
/// `matrix` is the orthographic sun view-projection the shadow pass draws with,
/// and the world pass reads the identical value to look surfaces up in the map.
/// `params: x` carries the depth bias, already normalised to the ortho window
/// and widened in the shader by surface slope; `y` switches shadows off for a
/// frame that has no map to read, though with a sun baked into every map this is
/// the escape hatch rather than the everyday path.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ShadowGlobals {
    matrix: [f32; 16],
    params: [f32; 4],
}

impl ShadowGlobals {
    /// One `float4x4` plus one `float4`: five 16-byte rows, as HLSL packs it.
    const SIZE: usize = 80;

    /// What the shader actually reads this frame for the given sun projection.
    fn from_projection(matrix: &Mat4) -> Self {
        let normalised_bias = shadow::BIAS / (shadow::FAR - shadow::NEAR);
        ShadowGlobals {
            matrix: matrix.0,
            params: [normalised_bias, 1.0, 0.0, 0.0],
        }
    }
}

impl Globals {
    const SIZE: usize = GLOBALS_SIZE;

    /// Fold weather into the GPU constants.
    ///
    /// Here rather than on `Weather` because `Globals` is private to this module: this
    /// is the one place a weather value becomes something the shader reads, and having
    /// it in a single place is what keeps the two sides in step.
    fn apply_weather(&mut self, weather: Weather) {
        self.rain_amount = weather.rain.clamp(0.0, 1.0);
        // The direction comes from the map's `env_sun`, which is the authority on it, and it
        // is normalised here rather than trusted. It is the direction the light *travels*,
        // so an overhead sun arrives with a negative Z.
        let direction = weather.sun.direction.to_array();
        let length =
            (direction[0].powi(2) + direction[1].powi(2) + direction[2].powi(2)).sqrt();
        self.sun_direction = if length > 1e-5 {
            [
                direction[0] / length,
                direction[1] / length,
                direction[2] / length,
            ]
        } else {
            // A zero-length direction would make the shader's `-normalize(...)` a
            // division by zero, which is a NaN that turns the whole screen black. Falling
            // back to straight down rather than straight up keeps a broken map lit from
            // above instead of from its floor.
            [0.0, 0.0, -1.0]
        };
        self.exposure = weather.exposure.max(0.01);
        self.show_textures = if weather.textures { 1.0 } else { 0.0 };
        self.time_seconds = weather.time.max(0.0);
    }

    fn from_camera(camera: &Camera, aspect: f32, lights: &LightSet) -> Self {
        Globals {
            view_projection: camera.view_projection(aspect).0,
            eye: camera.eye.to_array(),
            light_count: lights.count as f32,
            light_position_radius: lights.position_radius,
            light_color_intensity: lights.color_intensity,
            ..Globals::default()
        }
    }
}

/// GPU objects owned by the renderer.
pub struct RenderDevice {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain,
    /// Buffer 0 of `swap_chain`, kept so a frame can be read back. See
    /// [`RenderDevice::read_back_buffer`].
    back_buffer: Option<ID3D11Texture2D>,
    /// The back-buffer view. `None` between a `ResizeBuffers` and the rebuild
    /// that follows it, so nothing can bind a stale view of a freed buffer.
    rtv: Option<ID3D11RenderTargetView>,
    depth: Option<ID3D11Texture2D>,
    depth_view: Option<ID3D11DepthStencilView>,
    width: u32,
    height: u32,
    /// Keeps the frame rate under control. See [`FrameLimiter`].
    ///
    /// Behind a lock because `Present` takes `&self` and the budget is the one thing
    /// that has to be remembered between frames.
    frame_limiter: std::sync::Mutex<FrameLimiter>,
}

impl RenderDevice {
    /// Create a device and swap chain for `hwnd` at the given client size.
    pub fn new(hwnd: HWND, width: u32, height: u32) -> windows::core::Result<RenderDevice> {
        let width = width.max(1);
        let height = height.max(1);

        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: width,
                Height: height,
                RefreshRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
                Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
            },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 1,
            OutputWindow: hwnd,
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: 0,
        };

        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut swap_chain: Option<IDXGISwapChain> = None;
        let mut level = D3D_FEATURE_LEVEL_9_3;

        // SAFETY: every out parameter is a valid `Option` slot, and `desc` stays
        // alive across the call.
        unsafe {
            D3D11CreateDeviceAndSwapChain(
                None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_FLAG(DEVICE_FLAGS),
                None,
                D3D11_SDK_VERSION,
                Some(&desc),
                Some(&mut swap_chain),
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )?;
        }

        let mut out = RenderDevice {
            device: device.expect("device"),
            context: context.expect("context"),
swap_chain: swap_chain.expect("swap chain"),
            back_buffer: None,
            rtv: None,
            depth: None,
            depth_view: None,
            width: 0,
            height: 0,
            frame_limiter: std::sync::Mutex::new(FrameLimiter::new()),
        };
        out.build_targets(width, height)?;
        out.width = width;
        out.height = height;
        Ok(out)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    /// (Re)allocate the swap chain buffers and depth buffer for a new size.
    pub fn resize(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        let width = width.max(1);
        let height = height.max(1);
        if width == self.width && height == self.height && self.depth_view.is_some() {
            return Ok(());
        }

        // SAFETY: the immediate context may hold references to the old buffers,
        // so it must be flushed before ResizeBuffers.
        unsafe { self.context.Flush() };

        // The RTV holds a reference to the back buffer, so it has to go first.
        self.rtv = None;
        self.depth_view = None;
        self.depth = None;

        // SAFETY: no views reference the buffers any more, which is the
        // documented precondition for ResizeBuffers.
        unsafe {
            self.swap_chain.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
        }

        self.build_targets(width, height)?;
        self.width = width;
        self.height = height;
        Ok(())
    }

    /// Create the RTV from the current back buffer plus a matching depth buffer.
    fn build_targets(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        // SAFETY: the swap chain is a live COM object we own, and buffer 0 is
        // valid for the whole life of the chain.
        let back_buffer: ID3D11Texture2D =
            unsafe { self.swap_chain.cast::<IDXGISwapChain1>()?.GetBuffer(0)? };

        let mut rtv = None;
        // SAFETY: `back_buffer` is a live texture of the RTV's format.
        unsafe {
            self.device
                .CreateRenderTargetView(&back_buffer, None, Some(&mut rtv))?;
        }
        self.rtv = rtv;

        // A `D3D11_USAGE_DYNAMIC` texture cannot be bound as a depth-stencil target;
        // that pairing is rejected with `E_INVALIDARG`. Depth testing writes the
        // buffer in fixed-function, not from the CPU, so the default usage is both
        // legal and the fastest choice.
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_D32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: mask(D3D11_BIND_DEPTH_STENCIL.0),
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut depth: Option<ID3D11Texture2D> = None;
        // SAFETY: the description is complete and the out slot is valid.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut depth))? };
        let depth = depth.expect("depth texture");

        let dsv_desc = D3D11_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT_D32_FLOAT,
            ViewDimension: D3D11_DSV_DIMENSION_TEXTURE2D,
            Flags: 0,
            Anonymous: D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_DSV { MipSlice: 0 },
            },
        };
        let mut depth_view = None;
        // SAFETY: `depth` is a live D32 texture of the requested size.
        unsafe {
            self.device
                .CreateDepthStencilView(&depth, Some(&dsv_desc), Some(&mut depth_view))?;
        }

self.depth = Some(depth);
        self.depth_view = depth_view;
        // Kept so a frame can be copied out of it: a rendering bug is invisible in a
        // test that cannot look at a pixel, and the only way to know a frame is too dark
        // or too bright is to read the numbers back.
        self.back_buffer = Some(back_buffer);
        Ok(())
    }

    /// Copy the back buffer out to system memory as tightly packed BGRA rows.
    ///
    /// Top-down: the buffer itself is top-down, and a BMP is bottom-up, so
    /// [`crate::render::capture::write_bmp`] flips the rows on the way out rather than
    /// this pretending to know what the file format wants.
    pub fn read_back_buffer(&self) -> windows::core::Result<FrameImage> {
        let (width, height) = (self.width, self.height);
        let Some(source) = self.back_buffer.as_ref() else {
            // No back buffer means the swap chain was never sized; `E_FAIL` rather than
            // a panic, because a capture is a diagnostic and must not take the process
            // down over a missing frame.
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "no back buffer to read",
            ));
        };

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: mask(D3D11_CPU_ACCESS_READ.0),
            MiscFlags: 0,
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging))? };
        let staging = staging.expect("staging texture");

        // SAFETY: both textures are the same size and format, which is the documented
        // requirement of CopyResource.
        unsafe { self.context.CopyResource(&staging, source) };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE {
            pData: std::ptr::null_mut(),
            RowPitch: 0,
            DepthPitch: 0,
        };
        // SAFETY: a staging texture with CPU read access is the only kind that may be
        // mapped this way. Nothing is mapped if this fails, so there is nothing to
        // unmap on the way out.
        unsafe {
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        // SAFETY: `mapped.pData` is `RowPitch * height` bytes of read-only data until the
        // Unmap below, and the row copy stays inside each row.
        let pixels: Vec<u8> = unsafe {
            let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
            for y in 0..height as usize {
                let start = mapped.pData.add(y * mapped.RowPitch as usize);
                pixels.extend_from_slice(std::slice::from_raw_parts(
                    start.cast::<u8>(),
                    width as usize * 4,
                ));
            }
            self.context.Unmap(&staging, 0);
            pixels
        };

        Ok(FrameImage { width, height, pixels })
    }

/// Present one frame, returning false when the frame should be dropped.
    ///
    /// `max_fps` of zero or less means no limit. Otherwise this refuses to run ahead
    /// of the budget: without a wait of some kind the loop presents as fast as the
    /// device will take frames, and a machine that can manage a thousand frames a
    /// second spends a whole core and the whole GPU making a thousand identical
    /// pictures of the same room. That is what turns a PC into a space heater, and it
    /// is invisible in a frame-time graph because the frames are not late — there are
    /// simply far too many of them.
    ///
    /// Waiting happens here rather than in the swap chain on purpose. `Present(1, 0)`
    /// would tie the simulation to the display refresh, which couples the physics rate
    /// to whatever monitor happens to be plugged in; sleeping here keeps the tick
    /// accumulator independent and lets the limit be a plain number the player can
    /// change from the console.
    pub fn present(&self, max_fps: f32) -> bool {
        let wait = self
            .frame_limiter
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .budget(max_fps);
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        // DO_NOT_WAIT keeps a minimised or occluded window from stalling the
        // whole engine inside a blocking Present.
        // SAFETY: the swap chain is alive for this call.
        unsafe { self.swap_chain.Present(0, DXGI_PRESENT_DO_NOT_WAIT) }.is_ok()
    }
}

/// Decides when the next frame is due, so the engine can stop spinning.
///
/// # Why this exists
///
/// `Present(0, ...)` carries no vsync, and nothing else in the loop sleeps either, so
/// without a limit the engine presents as fast as the device accepts frames. On a
/// machine that can manage a thousand of them that is a whole core and a whole GPU
/// spent drawing the same room over and over, and the machine runs hot for nothing. A
/// frame-time graph does not show it, because the frames are not late: there are
/// simply far too many of them.
///
/// # Why this and not swap-chain vsync
///
/// `Present(1, 0)` would tie the frame rate to whatever refresh rate the monitor
/// happens to be running, which is what makes a game feel different on different
/// machines. Sleeping here keeps the tick accumulator independent of the display and
/// leaves the ceiling as a number the player can type into the console.
///
/// The schedule lives per device rather than in a thread-local because two windows
/// must not share one budget: they would each present at half rate.
#[derive(Debug, Default)]
pub struct FrameLimiter {
    /// When the next frame falls due, if a limit is in force.
    next: Option<std::time::Instant>,
}

impl FrameLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// How long to wait before presenting, and books the frame after this one.
    ///
    /// A `max_fps` of zero or less means no limit, which is a real answer rather than
    /// a missing one: it is what somebody measuring the engine's true speed asks for.
    pub fn budget(&mut self, max_fps: f32) -> std::time::Duration {
        let now = std::time::Instant::now();
        if !(max_fps.is_finite() && max_fps > 0.0) {
            // Forget the schedule, so switching the limit back on starts from now
            // rather than trying to make up for time spent uncapped.
            self.next = None;
            return std::time::Duration::ZERO;
        }
        let interval = std::time::Duration::from_secs_f32(1.0 / max_fps);
        // A frame that ran late resets the schedule rather than trying to catch up:
        // the alternative is a burst of extra presents, which is exactly the load this
        // exists to remove.
        let due = match self.next {
            Some(when) if when > now => when,
            _ => now,
        };
        self.next = Some(due + interval);
        due.saturating_duration_since(now)
    }
}

/// A frame read back off the GPU, as tightly packed BGRA rows top-down.
pub struct FrameImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Owns the NUL-terminated semantic names for one input layout.
///
/// `D3D11_INPUT_ELEMENT_DESC` stores a bare `PCSTR`, so the strings have to live
/// until `CreateInputLayout` has copied them. This is the seam that makes that
/// true without a `static`.
struct InputElementSet {
    /// Kept alive only so the `PCSTR`s inside `descriptors` stay valid; nothing
    /// reads it, which is why the name is underscored.
    _names: Vec<CString>,
    descriptors: Vec<D3D11_INPUT_ELEMENT_DESC>,
}

impl InputElementSet {
    fn new(elements: &[InputElement]) -> Self {
        let names: Vec<CString> = elements
            .iter()
            .map(|element| CString::new(element.semantic).expect("literal without interior NUL"))
            .collect();
        let descriptors = elements
            .iter()
            .zip(&names)
            .map(|(element, name)| D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr() as *const u8),
                SemanticIndex: element.index,
                Format: element.format,
                InputSlot: 0,
                AlignedByteOffset: element.offset,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            })
            .collect();
        InputElementSet { _names: names, descriptors }
    }

    fn descriptors(&self) -> &[D3D11_INPUT_ELEMENT_DESC] {
        &self.descriptors
    }
}

/// Per-frame counters the launcher prints.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderStats {
    pub draw_calls: u32,
    pub triangles: u32,
    pub vertices: u32,
    pub frames: u64,
}

/// Pipeline objects plus the uploaded world mesh.
pub struct Renderer {
    device: RenderDevice,
    vertex_buffer: Option<ID3D11Buffer>,
    index_buffer: Option<ID3D11Buffer>,
    index_count: u32,
    vertex_count: u32,
    globals: Globals,
    /// The sun and sky, from the map's `env_sun` and `light_environment`.
    sun_settings: crate::physics::map::SunSettings,
    /// The same thing as it goes to the GPU, kept so a test can ask what the shader was
    /// actually given rather than what the caller thought.
    sun_globals: SunGlobals,
    /// The sky for this frame, recomputed whenever the constants are uploaded.
    clear_colour: [f32; 4],
    globals_buffer: Option<ID3D11Buffer>,
    /// `cbuffer Sun`, at slot 1. Separate from the world constants because it changes on a
    /// map change rather than per frame, and because the world constants are packed to the
    /// byte and checked against the shader - moving them to make room would break that.
    sun_buffer: Option<ID3D11Buffer>,
    /// The shadow's own state, which is why it gets a block of its own: a depth map,
    /// the views on it, the depth-only vertex shader for the shadow pass, the
    /// comparison-free sampler the pixel stage reads it back with, and the constant
    /// buffer at slot 3 carrying the sun matrix to both stages. The world pass
    /// additionally reads it as `t3`/`s1`/`b3`.
    shadow_texture: Option<ID3D11Texture2D>,
    shadow_dsv: Option<ID3D11DepthStencilView>,
    shadow_srv: Option<ID3D11ShaderResourceView>,
    shadow_vertex_shader: Option<ID3D11VertexShader>,
    shadow_sampler: Option<ID3D11SamplerState>,
    shadow_buffer: Option<ID3D11Buffer>,
    /// The shadows' constant block as it went to the GPU, kept beside `sun_globals`
    /// so a test can ask what the shader was handed rather than what was intended.
    shadow_globals: ShadowGlobals,
    /// Viewport of the shadow pass: the map is square and never resizes with the
    /// window, so it is fixed to [`shadow::MAP_SIZE`] rather than rebuilt each frame.
    shadow_viewport: D3D11_VIEWPORT,
    /// The post-pass bloom chain. One struct for all its parts because they
    /// are rebuilt together on resize and skipped together when one is missing.
    bloom: BloomPipeline,
    /// The anti-aliasing pass over the finished frame, after bloom and before
    /// the overlay so interface text stays above the smoothing.
    fxaa: FxaaPipeline,
    /// `cbuffer LightGrid`, at slot 2: which lamps each screen cell shortlists. Rebuilt
    /// from the camera and the light list every frame, so it lives in its own buffer -
    /// the lamp arrays in `globals_buffer` are packed to a checked layout that has no
    /// room for per-cell bookkeeping, and a per-frame rebuild there would churn a
    /// buffer whose other half barely changes.
    grid_buffer: Option<ID3D11Buffer>,
    vertex_shader: Option<ID3D11VertexShader>,
    pixel_shader: Option<ID3D11PixelShader>,
    input_layout: Option<ID3D11InputLayout>,
depth_state: Option<ID3D11DepthStencilState>,
    raster_state: Option<ID3D11RasterizerState>,
    sampler: Option<ID3D11SamplerState>,
    /// One texture array per map: albedo, normal, ORM. A `ShaderResource`, which is
    /// what a `Texture2DArray` in HLSL binds to.
    ///
    /// Kept on the renderer rather than rebuilt per frame because generating them is
    /// the expensive part and they never change once made.
    material_textures: Option<MaterialTextures>,
    viewport: D3D11_VIEWPORT,
    /// Overlay pass state. The world pipeline and the screen-space pipeline need
    /// different shaders and layouts, so they get their own objects rather than
    /// being re-bound every frame.
    hud: HudPipeline,
    stats: RenderStats,
}

/// The three generated texture arrays, kept alive alongside their views.
///
/// The textures are held as well as the views because a view holds its own reference,
/// but keeping them makes it obvious that the data exists rather than being a view
/// onto something that was dropped.
struct MaterialTextures {
    albedo: Option<ID3D11Texture2D>,
    normal: Option<ID3D11Texture2D>,
    orm: Option<ID3D11Texture2D>,
    views: [Option<ID3D11ShaderResourceView>; 3],
}

/// Everything the screen-space overlay pass needs.
struct HudPipeline {
    vertex_buffer: Option<ID3D11Buffer>,
    index_buffer: Option<ID3D11Buffer>,
    index_count: u32,
    matrix: [f32; 16],
    matrix_buffer: Option<ID3D11Buffer>,
    vertex_shader: Option<ID3D11VertexShader>,
    pixel_shader: Option<ID3D11PixelShader>,
    input_layout: Option<ID3D11InputLayout>,
    blend_state: Option<ID3D11BlendState>,
    raster_state: Option<ID3D11RasterizerState>,
    depth_state: Option<ID3D11DepthStencilState>,
}

impl HudPipeline {
    fn new() -> Self {
        HudPipeline {
            vertex_buffer: None,
            index_buffer: None,
            index_count: 0,
            matrix: crate::math::Mat4::IDENTITY.0,
            matrix_buffer: None,
            vertex_shader: None,
            pixel_shader: None,
            input_layout: None,
            blend_state: None,
            raster_state: None,
            depth_state: None,
        }
    }
}

/// The post-pass bloom chain: shaders, states, and the targets it blurs through.
///
/// Kept as one struct rather than fields on `Renderer` because the whole chain
/// lives or dies together - a resize rebuilds the targets, and a missing member
/// anywhere simply skips the effect rather than failing the frame. The pass
/// order is copy, bright, then two ping-pong blur runs, then the composite:
/// documented at [`crate::render::bloom`] and spelled again at
/// [`Renderer::run_bloom_passes`], which is the only caller.
struct BloomPipeline {
    vertex_shader: Option<ID3D11VertexShader>,
    bright_shader: Option<ID3D11PixelShader>,
    blur_shader: Option<ID3D11PixelShader>,
    composite_shader: Option<ID3D11PixelShader>,
    sampler: Option<ID3D11SamplerState>,
    blend_state: Option<ID3D11BlendState>,
    /// Depth testing off for the whole chain: it draws quads over a finished
    /// frame, and a depth view bound beside a half-res target would be reading
    /// a window-sized buffer the pass never wrote.
    depth_state: Option<ID3D11DepthStencilState>,
    /// `cbuffer BloomParams`, slot b0 of the blur shader: the texel step it
    /// walks per pass. Cheap to rebuild per frame and rewritten per pass.
    param_buffer: Option<ID3D11Buffer>,
    /// The finished frame, copied whole before the passes read from it. The
    /// back buffer itself cannot be sampled, so the copy is where the chain
    /// begins.
    source: Option<ID3D11Texture2D>,
    source_view: Option<ID3D11ShaderResourceView>,
    /// The half-resolution ping-pong pair, each with its own target and source
    /// views. Two of them because a pass cannot read and write one texture.
    ping: Option<ID3D11Texture2D>,
    ping_target: Option<ID3D11RenderTargetView>,
    ping_view: Option<ID3D11ShaderResourceView>,
    pong: Option<ID3D11Texture2D>,
    pong_target: Option<ID3D11RenderTargetView>,
    pong_view: Option<ID3D11ShaderResourceView>,
    /// Half the screen, rebuilt on resize with the targets.
    viewport: D3D11_VIEWPORT,
}

impl BloomPipeline {
    fn new(width: u32, height: u32) -> Self {
        BloomPipeline {
            vertex_shader: None,
            bright_shader: None,
            blur_shader: None,
            composite_shader: None,
            sampler: None,
            blend_state: None,
            depth_state: None,
            param_buffer: None,
            source: None,
            source_view: None,
            ping: None,
            ping_target: None,
            ping_view: None,
            pong: None,
            pong_target: None,
            pong_view: None,
            viewport: Self::viewport(width, height),
        }
    }

    /// The half-resolution viewport the blur passes draw into.
    fn viewport(width: u32, height: u32) -> D3D11_VIEWPORT {
        D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: (width / 2).max(1) as f32,
            Height: (height / 2).max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }
    }
}

/// The screen-space anti-aliasing pass: shader, sampler, states, and the full-res
/// copy it smooths from.
///
/// One struct for the same reason as [`BloomPipeline`]: the pass is skipped
/// whole when any member is missing, and the copy target is the only part that
/// follows the window size. The shader reuses the bloom chain's fullscreen
/// triangle on the GPU, but compiles its own binary here so each post-pass
/// stays independent of the others' lifetime.
struct FxaaPipeline {
    vertex_shader: Option<ID3D11VertexShader>,
    pixel_shader: Option<ID3D11PixelShader>,
    sampler: Option<ID3D11SamplerState>,
    depth_state: Option<ID3D11DepthStencilState>,
    /// `cbuffer FxaaParams` at slot b0: 1/screen, the texel the inset walk is
    /// measured in. Rewritten per frame like the bloom pass's step.
    param_buffer: Option<ID3D11Buffer>,
    /// The finished frame - world, then bloom - copied whole before the pass
    /// draws over the back buffer, which cannot read and write itself.
    source: Option<ID3D11Texture2D>,
    source_view: Option<ID3D11ShaderResourceView>,
    viewport: D3D11_VIEWPORT,
}

impl FxaaPipeline {
    fn new(width: u32, height: u32) -> Self {
        FxaaPipeline {
            vertex_shader: None,
            pixel_shader: None,
            sampler: None,
            depth_state: None,
            param_buffer: None,
            source: None,
            source_view: None,
            viewport: Self::viewport(width, height),
        }
    }

    /// The fullscreen viewport the pass draws over - it smooths the whole
    /// frame, unlike the bloom chain's half-res viewports.
    fn viewport(width: u32, height: u32) -> D3D11_VIEWPORT {
        D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width.max(1) as f32,
            Height: height.max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }
    }
}

impl Renderer {
    /// Compile the shaders and create all fixed-function state.
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Renderer, String> {
        let device = RenderDevice::new(hwnd, width, height).map_err(|e| e.to_string())?;
        // Both shaders are compiled inside one call because the define list is owned,
        // and a borrowed slice of it cannot outlive that.
        let (vs, ps) = with_defines(|defines| {
            let vs = compile_shader(VERTEX_SHADER, ShaderTarget::Vertex, "brush.vert", defines);
            let ps = compile_shader(PIXEL_SHADER, ShaderTarget::Pixel, "brush.pixel", defines);
            (vs, ps)
        });
        let vs = vs.map_err(|e| e.to_string())?;
        let ps = ps.map_err(|e| e.to_string())?;

        // The shadow pass needs its own tiny vertex shader, compiled with the
        // same defines so a shared constant cannot drift between the two lists.
        let shadow_vs = with_defines(|defines| {
            compile_shader(SHADOW_VERTEX_SHADER, ShaderTarget::Vertex, "shadow.vert", defines)
        });
        let shadow_vs = shadow_vs.map_err(|e| e.to_string())?;

        // The bloom chain compiles as one set for the same reason: single
        // define list, one point of failure, all four binaries into one call.
        let (bloom_vs, bright_ps, blur_ps, composite_ps) = with_defines(|defines| {
            (
                compile_shader(BLOOM_VERTEX_SHADER, ShaderTarget::Vertex, "bloom.vert", defines),
                compile_shader(
                    BLOOM_BRIGHT_SHADER,
                    ShaderTarget::Pixel,
                    "bloom_bright.pixel",
                    defines,
                ),
                compile_shader(BLOOM_BLUR_SHADER, ShaderTarget::Pixel, "bloom_blur.pixel", defines),
                compile_shader(
                    BLOOM_COMPOSITE_SHADER,
                    ShaderTarget::Pixel,
                    "bloom_composite.pixel",
                    defines,
                ),
            )
        });
        let bloom_vs = bloom_vs.map_err(|e| e.to_string())?;
        let bright_ps = bright_ps.map_err(|e| e.to_string())?;
        let blur_ps = blur_ps.map_err(|e| e.to_string())?;
        let composite_ps = composite_ps.map_err(|e| e.to_string())?;

        // The anti-aliasing pass compiles against the same define list as the
        // bloom chain - its thresholds mirror `crate::render::fxaa` and must
        // not drift from that copy any more than the blur does.
        let fxaa_ps = with_defines(|defines| {
            compile_shader(FXAA_PIXEL_SHADER, ShaderTarget::Pixel, "fxaa.pixel", defines)
        });
        let fxaa_ps = fxaa_ps.map_err(|e| e.to_string())?;

        // Semantic names are read as NUL-terminated C strings, so each one is
        // owned by the `InputElementSet` and freed after the layout is created.
        let elements = InputElementSet::new(INPUT_ELEMENTS);
        let elements = elements.descriptors();

        let mut renderer = Renderer {
            device,
            vertex_buffer: None,
            index_buffer: None,
            index_count: 0,
            vertex_count: 0,
            globals: Globals::default(),
            clear_colour: sky_colour(
                Globals::default().exposure,
                0.0,
                crate::physics::map::SunSettings::default(),
            ),
            globals_buffer: None,
            sun_buffer: None,
            grid_buffer: None,
            shadow_texture: None,
            shadow_dsv: None,
            shadow_srv: None,
            shadow_vertex_shader: None,
            shadow_sampler: None,
            shadow_buffer: None,
            shadow_globals: ShadowGlobals { matrix: Mat4::IDENTITY.0, params: [0.0; 4] },
            shadow_viewport: D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: shadow::MAP_SIZE as f32,
                Height: shadow::MAP_SIZE as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            },
            bloom: BloomPipeline::new(width, height),
            fxaa: FxaaPipeline::new(width, height),
            sun_settings: crate::physics::map::SunSettings::default(),
            sun_globals: SunGlobals::from_settings(crate::physics::map::SunSettings::default()),
            vertex_shader: None,
            pixel_shader: None,
            input_layout: None,
depth_state: None,
            raster_state: None,
            sampler: None,
            material_textures: None,
            viewport: D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width.max(1) as f32,
                Height: height.max(1) as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            },
            hud: HudPipeline::new(),
            stats: RenderStats::default(),
        };

        // SAFETY: every call writes into a valid `Option` slot on a live device,
        // and all descriptions are fully initialised.
        renderer
            .create_pipeline(&vs, &ps, elements)
            .map_err(|e| e.to_string())?;

renderer
            .create_globals_buffer()
            .map_err(|e| e.to_string())?;
        renderer
            .create_shadow_map(&shadow_vs)
            .map_err(|e| format!("creating the shadow map: {e}"))?;
        renderer
            .create_bloom_pipeline(&bloom_vs, &bright_ps, &blur_ps, &composite_ps)
            .map_err(|e| format!("building the bloom chain: {e}"))?;
        renderer
            .resize_bloom_targets()
            .map_err(|e| format!("sizing the bloom targets: {e}"))?;
        renderer
            .create_fxaa_pipeline(&bloom_vs, &fxaa_ps)
            .map_err(|e| format!("building the anti-alias pass: {e}"))?;
        renderer
            .resize_fxaa_targets()
            .map_err(|e| format!("sizing the anti-alias target: {e}"))?;
        // Generated rather than loaded, so the engine has real surfaces with no art
        // files to ship. Failing here is fatal: an engine whose shader expects three
        // texture arrays and has none would draw a black screen.
        renderer
            .create_material_textures()
            .map_err(|e| format!("generating material textures: {e}"))?;
        renderer.create_hud_pipeline().map_err(|e| e.to_string())?;
        Ok(renderer)
    }

    /// Generate and upload the PBR texture arrays.
    /// Generate and upload the PBR texture arrays.
    ///
    /// Public because the staged loader in [`crate::loading`] calls it once
    /// the material list is complete; keeping it private would force the loader
    /// to redo the work or to be given a second, duplicated upload path.
    pub fn create_material_textures(&mut self) -> windows::core::Result<()> {
        let maps = crate::render::texture::MaterialMaps::all();
        self.upload_material_maps(&maps)
    }

    /// Generate and upload the PBR texture arrays, using the map's own art.
    ///
    /// `material_names` names the texture behind each renderer slot; a slot
    /// whose `.vmt`/`.vtf` cannot be found keeps its procedural surface.
    pub fn create_material_textures_for(
        &mut self,
        material_names: &[String],
    ) -> windows::core::Result<()> {
        let maps = crate::render::texture::all_for_map(material_names);
        self.upload_material_maps(&maps)
    }

    fn upload_material_maps(
        &mut self,
        maps: &[crate::render::texture::MaterialMaps],
    ) -> windows::core::Result<()> {
        // SAFETY: each texture is created from a description matching the data handed
        // to `UpdateSubresource`, and every out slot is a live `Option`.
        unsafe {
            let d = &self.device.device;
            let device: ID3D11Device = d.clone();

            let mut textures = MaterialTextures {
                albedo: None,
                normal: None,
                orm: None,
                views: [None, None, None],
            };

            for (index, upload) in crate::render::texture::arrays_for_upload(maps)
                .into_iter()
                .enumerate()
            {
                let mip_count = upload.mip_count();
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: crate::render::texture::TILE_SIZE,
                    Height: crate::render::texture::TILE_SIZE,
                    // The whole chain, down to 1x1. Without it a minified surface can
                    // only ever sample the top level, and a floor at a grazing angle
                    // aliases into crawling static - the loudest artefact in the picture,
                    // and the one that survives every lighting fix.
                    MipLevels: mip_count,
                    ArraySize: crate::render::texture::MATERIAL_COUNT as u32,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: mask(D3D11_BIND_SHADER_RESOURCE.0),
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut texture: Option<ID3D11Texture2D> = None;
                // Created empty, then filled a level at a time.
                //
                // Passing the whole array in one `CreateTexture2D` call is documented
                // but rejected in practice on a texture array of this shape, and the
                // error names no field. Filling slice by slice avoids the ambiguity and
                // has the side benefit of making the per-slice pitch explicit, which is
                // the part that is easy to get wrong.
                device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                let texture = texture.expect("the out slot takes the texture");

                // One call per mip, each covering every material's slice for that level.
                // `UpdateSubresource` takes the mip index rather than a region, so the
                // box stays the whole level and the pitch halves with it.
                for (mip, bytes) in upload.levels.iter().enumerate() {
                    let side = crate::render::texture::TILE_SIZE >> mip;
                    let region = D3D11_BOX {
                        left: 0,
                        top: 0,
                        right: side,
                        bottom: side,
                        front: 0,
                        back: 1,
                    };
                    let pitch = side * 4;
                    let initial = D3D11_SUBRESOURCE_DATA {
                        pSysMem: bytes.as_ptr() as *const _,
                        SysMemPitch: pitch,
                        SysMemSlicePitch: 0,
                    };
                    // `UpdateSubresource` is on the immediate context, not the device: a
                    // texture update goes through the context so it is ordered against
                    // the draw calls rather than being submitted on its own.
                    self.device.context.UpdateSubresource(
                        &texture,
                        mip as u32,
                        Some(&region),
                        initial.pSysMem as *const _,
                        pitch,
                        0,
                    );
                }

                // `None` for the description means every mip of every slice, which is
                // what lets the shader pick a level itself.
                let mut view = None;
                device.CreateShaderResourceView(&texture, None, Some(&mut view))?;
                let view = view.expect("the out slot takes the view");
                textures.views[index] = Some(view);

                match index {
                    0 => textures.albedo = Some(texture),
                    1 => textures.normal = Some(texture),
                    _ => textures.orm = Some(texture),
                }
            }
            self.material_textures = Some(textures);
        }
        Ok(())
    }

    /// Compile the overlay shaders and their fixed-function state.
    fn create_hud_pipeline(&mut self) -> windows::core::Result<()> {
        let vs = compile_shader(HUD_VERTEX_SHADER, ShaderTarget::Vertex, "hud.vert", &[])
            .map_err(|e| windows::core::Error::new(windows::core::HRESULT(0x80004005u32 as i32), e.to_string()))?;
        let ps = compile_shader(HUD_PIXEL_SHADER, ShaderTarget::Pixel, "hud.pixel", &[])
            .map_err(|e| windows::core::Error::new(windows::core::HRESULT(0x80004005u32 as i32), e.to_string()))?;

        let set = InputElementSet::new(HUD_INPUT_ELEMENTS);
        let device = &self.device.device;

        // SAFETY: every out parameter is a live `Option` slot; `set` keeps the
        // semantic strings alive across `CreateInputLayout`.
        unsafe {
            let mut layout = None;
            device.CreateInputLayout(set.descriptors(), &vs, Some(&mut layout))?;
            self.hud.input_layout = layout;

            let mut vs_out = None;
            device.CreateVertexShader(&vs, None, Some(&mut vs_out))?;
            self.hud.vertex_shader = vs_out;

            let mut ps_out = None;
            device.CreatePixelShader(&ps, None, Some(&mut ps_out))?;
            self.hud.pixel_shader = ps_out;

            // Straight alpha blending, so the console backdrop darkens the world
            // behind it rather than replacing it. The description carries one
            // slot per render target; only slot 0 exists here, so the rest are
            // left disabled.
            let mut targets = [D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_SRC_ALPHA,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            }; 8];
            // Unused slots must not blend, or D3D11 rejects the state outright.
            for slot in &mut targets[1..] {
                slot.BlendEnable = false.into();
            }
            let blend_desc = D3D11_BLEND_DESC {
                AlphaToCoverageEnable: false.into(),
                IndependentBlendEnable: false.into(),
                RenderTarget: targets,
            };
            let mut blend = None;
            device.CreateBlendState(&blend_desc, Some(&mut blend))?;
            self.hud.blend_state = blend;

            // No culling: overlay quads must be visible from either winding.
            let raster_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: false.into(),
                ScissorEnable: false.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut raster = None;
            device.CreateRasterizerState(&raster_desc, Some(&mut raster))?;
            self.hud.raster_state = raster;

            // Depth testing off: the overlay is always on top of the world.
            let depth_desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: false.into(),
                DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO,
                DepthFunc: D3D11_COMPARISON_ALWAYS,
                StencilEnable: false.into(),
                StencilReadMask: 0,
                StencilWriteMask: 0,
                FrontFace: D3D11_DEPTH_STENCILOP_DESC {
                    StencilFailOp: D3D11_STENCIL_OP_KEEP,
                    StencilDepthFailOp: D3D11_STENCIL_OP_KEEP,
                    StencilPassOp: D3D11_STENCIL_OP_KEEP,
                    StencilFunc: D3D11_COMPARISON_ALWAYS,
                },
                BackFace: D3D11_DEPTH_STENCILOP_DESC {
                    StencilFailOp: D3D11_STENCIL_OP_KEEP,
                    StencilDepthFailOp: D3D11_STENCIL_OP_KEEP,
                    StencilPassOp: D3D11_STENCIL_OP_KEEP,
                    StencilFunc: D3D11_COMPARISON_ALWAYS,
                },
            };
            let mut depth = None;
            device.CreateDepthStencilState(&depth_desc, Some(&mut depth))?;
            self.hud.depth_state = depth;

            // The overlay matrix is rewritten every frame, so it is dynamic.
            let matrix_desc = D3D11_BUFFER_DESC {
                ByteWidth: HUD_MATRIX_SIZE as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: mask(D3D11_BIND_CONSTANT_BUFFER.0),
                CPUAccessFlags: mask(D3D11_CPU_ACCESS_WRITE.0),
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut matrix_buffer = None;
            device.CreateBuffer(&matrix_desc, None, Some(&mut matrix_buffer))?;
            self.hud.matrix_buffer = matrix_buffer;
        }
        Ok(())
    }

    /// Compile the fixed-function state that the draw path binds every frame.
    ///
    /// # Safety contract
    /// `vs` and `ps` must be the DXBC blobs for the shaders `elements` was built
    /// from; `D3D11` validates the input layout against the vertex signature and
    /// reports a mismatch itself.
    fn create_pipeline(
        &mut self,
        vs: &[u8],
        ps: &[u8],
        elements: &[D3D11_INPUT_ELEMENT_DESC],
    ) -> windows::core::Result<()> {
        // SAFETY: every call writes into a valid `Option` slot on a live device,
        // and all descriptions are fully initialised.
        unsafe {
            let d = &self.device.device;

            let mut vs_out = None;
            d.CreateVertexShader(vs, None, Some(&mut vs_out))?;
            self.vertex_shader = vs_out;

            let mut ps_out = None;
            d.CreatePixelShader(ps, None, Some(&mut ps_out))?;
            self.pixel_shader = ps_out;

            let mut layout = None;
            d.CreateInputLayout(elements, vs, Some(&mut layout))?;
            self.input_layout = layout;

            // Stencil testing is off, so the face descriptions only need to be
            // well formed; `KEEP` preserves the (unused) stencil buffer.
            let keep = D3D11_STENCIL_OP_KEEP;
            let stencil_face = D3D11_DEPTH_STENCILOP_DESC {
                StencilFailOp: keep,
                StencilDepthFailOp: keep,
                StencilPassOp: keep,
                StencilFunc: D3D11_COMPARISON_ALWAYS,
            };
            let depth_desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D11_COMPARISON_LESS_EQUAL,
                StencilEnable: false.into(),
                StencilReadMask: 0,
                StencilWriteMask: 0,
                FrontFace: stencil_face,
                BackFace: stencil_face,
            };
            let mut depth_state = None;
            d.CreateDepthStencilState(&depth_desc, Some(&mut depth_state))?;
            self.depth_state = depth_state;

            // Culling stays off until the winding convention is confirmed on
            // screen: guessing wrong would make the whole world invisible, which
            // is a far worse failure than the extra fill cost.
            let raster_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: true.into(),
                ScissorEnable: false.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut raster_state = None;
            d.CreateRasterizerState(&raster_desc, Some(&mut raster_state))?;
            self.raster_state = raster_state;

// Wrapping rather than clamping, because world-space texture coordinates
            // run past 0 and 1 by design - a 512 unit wall puts its far corner at 4.0.
            // Anisotropic filtering at 16: the ground is the most common thing on
            // screen and is nearly always seen at a grazing angle, which is exactly
            // where a single sample turns a floor into a field of sparkle.
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_ANISOTROPIC,
                AddressU: D3D11_TEXTURE_ADDRESS_WRAP,
                AddressV: D3D11_TEXTURE_ADDRESS_WRAP,
                AddressW: D3D11_TEXTURE_ADDRESS_WRAP,
                // Slightly sharper than the computed level. Anisotropic filtering takes
                // the *long* axis of the footprint into account, which leaves a floor at
                // a grazing angle looking out of focus; biasing half a level back costs a
                // little aliasing at the far end of a floor and buys back the texture
                // detail where the eye actually is.
                MipLODBias: -0.5,
                MaxAnisotropy: 16,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            let mut sampler = None;
            d.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            self.sampler = sampler;
        }
        Ok(())
    }

pub fn device(&self) -> &RenderDevice {
        &self.device
    }

    /// Copy the last rendered frame back into system memory.
    ///
    /// A thin forward to the device that owns the swap chain, so a caller holding a
    /// [`Renderer`] does not have to reach through it.
    pub fn read_back_buffer(&self) -> windows::core::Result<FrameImage> {
        self.device.read_back_buffer()
    }

    pub fn stats(&self) -> RenderStats {
        self.stats
    }

    /// Reallocate the back buffers for a new client size.
    pub fn resize(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        self.device.resize(width, height)?;
        self.viewport.Width = self.device.width() as f32;
        self.viewport.Height = self.device.height() as f32;
        // The bloom targets follow the window: the half-res pair isn't usable at
        // the old size, and a stale full-res copy would smear over a frame the
        // world has outgrown. Shaders and states survive; only targets rebuild.
        self.resize_bloom_targets()?;
        // The anti-alias pass's copy follows for the same reason: its full-res
        // texture must match the back buffer to the pixel, or `CopyResource`
        // would be comparing mismatched sizes next frame.
        self.resize_fxaa_targets()?;
        Ok(())
    }

fn create_globals_buffer(&mut self) -> windows::core::Result<()> {
        // All three buffers at once: they are created together because a frame that could
        // bind one and not the others would light the world with a sun that belongs to another
        // map, or shade lampless cells, and the failure would be a picture that is subtly
        // wrong rather than an error anybody could see.
        for (size, slot) in [
            (Globals::SIZE, 0usize),
            (SunGlobals::SIZE, 1usize),
            (LightGridPack::SIZE, 2usize),
            (ShadowGlobals::SIZE, 3usize),
        ] {
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: size as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: mask(D3D11_BIND_CONSTANT_BUFFER.0),
                CPUAccessFlags: mask(D3D11_CPU_ACCESS_WRITE.0),
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut buffer: Option<ID3D11Buffer> = None;
            // SAFETY: the description is complete; the out slot is a live `Option`.
            unsafe { self.device.device.CreateBuffer(&desc, None, Some(&mut buffer))? };
            match slot {
                0 => self.globals_buffer = buffer,
                1 => self.sun_buffer = buffer,
                2 => self.grid_buffer = buffer,
                _ => self.shadow_buffer = buffer,
            }
        }
        Ok(())
    }

    /// Create the shadow map and everything bound beside it.
    ///
    /// `vs` is the compiled [`SHADOW_VERTEX_SHADER`]; it is handed in rather than
    /// compiled here because compilation needs the shared define list, which is
    /// owned by the caller.
    fn create_shadow_map(&mut self, vs: &[u8]) -> windows::core::Result<()> {
        // SAFETY: every call writes into a live `Option` slot with a complete
        // description, on the same device that will consume these resources.
        unsafe {
            let d = &self.device.device;

            // A depth texture that is also readable as a shader resource. The
            // allocation must be typeless - bind flags ask for both a depth
            // target and a shader resource, and a resource created as
            // `D32_FLOAT` directly is rejected for exactly that combination.
            // Typeless keeps the plane recyclable: the depth view is read as
            // `D32_FLOAT`, the shader view as `R32_FLOAT`, both view formats
            // from the R32 family. Sharing one allocation rather than copying
            // depth across keeps the shadow pass a straight record of what the
            // sun sees.
            let desc = D3D11_TEXTURE2D_DESC {
                Width: shadow::MAP_SIZE,
                Height: shadow::MAP_SIZE,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R32_TYPELESS,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: mask(D3D11_BIND_DEPTH_STENCIL.0 | D3D11_BIND_SHADER_RESOURCE.0),
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            d.CreateTexture2D(&desc, None, Some(&mut texture))?;
            self.shadow_texture = texture;
            let texture = self.shadow_texture.as_ref().expect("shadow texture");

            let dsv_desc = D3D11_DEPTH_STENCIL_VIEW_DESC {
                Format: DXGI_FORMAT_D32_FLOAT,
                ViewDimension: D3D11_DSV_DIMENSION_TEXTURE2D,
                Flags: 0,
                Anonymous: D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_DSV { MipSlice: 0 },
                },
            };
            let mut dsv = None;
            d.CreateDepthStencilView(texture, Some(&dsv_desc), Some(&mut dsv))?;
            self.shadow_dsv = dsv;

            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_FLOAT,
                ViewDimension: windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    // One mip, like the texture it wraps. `MipLevels` counts
                    // levels, so a map with one level needs exactly one here.
                    Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                },
            };
            let mut srv = None;
            d.CreateShaderResourceView(texture, Some(&srv_desc), Some(&mut srv))?;
            self.shadow_srv = srv;

            // Linear, with a border that answers *lit*: the map covers a box
            // around the camera and everything outside it is by definition not
            // measured, so a pixel whose lookup wanders past the edge keeps the
            // sun rather than joining an unmapped border to the shadow.
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                AddressU: D3D11_TEXTURE_ADDRESS_BORDER,
                AddressV: D3D11_TEXTURE_ADDRESS_BORDER,
                AddressW: D3D11_TEXTURE_ADDRESS_BORDER,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [1.0, 1.0, 1.0, 1.0],
                MinLOD: 0.0,
                MaxLOD: 0.0,
            };
            let mut sampler = None;
            d.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            self.shadow_sampler = sampler;

            let mut shadow_vs = None;
            d.CreateVertexShader(vs, None, Some(&mut shadow_vs))?;
            self.shadow_vertex_shader = shadow_vs;
        }
        Ok(())
    }

    /// Build the bloom chain's shaders, states and the parameter buffer.
    ///
    /// Targets are separate ([`Self::resize_bloom_targets`]) because they are
    /// the only pieces that follow the window size; this half survives a resize.
    fn create_bloom_pipeline(
        &mut self,
        vs: &[u8],
        bright: &[u8],
        blur: &[u8],
        composite: &[u8],
    ) -> windows::core::Result<()> {
        // SAFETY: same contract as `create_pipeline`: complete descriptions
        // into live `Option` slots on the device that consumes them.
        unsafe {
            let d = &self.device.device;
            let mut pipeline = std::mem::replace(
                &mut self.bloom,
                BloomPipeline::new(self.device.width(), self.device.height()),
            );

            let mut vertex_shader = None;
            d.CreateVertexShader(vs, None, Some(&mut vertex_shader))?;
            pipeline.vertex_shader = vertex_shader;

            let mut bright_shader = None;
            d.CreatePixelShader(bright, None, Some(&mut bright_shader))?;
            pipeline.bright_shader = bright_shader;

            let mut blur_shader = None;
            d.CreatePixelShader(blur, None, Some(&mut blur_shader))?;
            pipeline.blur_shader = blur_shader;

            let mut composite_shader = None;
            d.CreatePixelShader(composite, None, Some(&mut composite_shader))?;
            pipeline.composite_shader = composite_shader;

            // Clamp, not wrap: blur samples at the edge of the content must not
            // wrap around and read bright pixels off the other screen edge -
            // a wrapping sampler would smear one edge of a lit room into the
            // opposite side when the copy is smaller than the draw.
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: 0.0,
            };
            let mut sampler = None;
            d.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            pipeline.sampler = sampler;

            // Additive, so the composite adds light rather than replacing it.
            // ONE/ONE across all four channels; alpha of the bloom quads is not
            // a transparency mask here, and leaving it out would darken the
            // alpha channel for later readers of the back buffer.
            let blend_desc = D3D11_BLEND_DESC {
                AlphaToCoverageEnable: false.into(),
                IndependentBlendEnable: false.into(),
                RenderTarget: {
                    let mut targets = [D3D11_RENDER_TARGET_BLEND_DESC {
                        BlendEnable: false.into(),
                        SrcBlend: D3D11_BLEND_ONE,
                        DestBlend: D3D11_BLEND_ONE,
                        BlendOp: D3D11_BLEND_OP_ADD,
                        SrcBlendAlpha: D3D11_BLEND_ONE,
                        DestBlendAlpha: D3D11_BLEND_ONE,
                        BlendOpAlpha: D3D11_BLEND_OP_ADD,
                        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                    }; 8];
                    targets[0].BlendEnable = true.into();
                    targets
                },
            };
            let mut blend = None;
            d.CreateBlendState(&blend_desc, Some(&mut blend))?;
            pipeline.blend_state = blend;

            // Depth off in the same way the overlay's is: there is no depth view
            // bound for any of these passes, and a depth test cannot run without
            // one, so the default would fail loudly instead.
            let keep = D3D11_STENCIL_OP_KEEP;
            let stencil_face = D3D11_DEPTH_STENCILOP_DESC {
                StencilFailOp: keep,
                StencilDepthFailOp: keep,
                StencilPassOp: keep,
                StencilFunc: D3D11_COMPARISON_ALWAYS,
            };
            let depth_desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: false.into(),
                DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO,
                DepthFunc: D3D11_COMPARISON_ALWAYS,
                StencilEnable: false.into(),
                StencilReadMask: 0,
                StencilWriteMask: 0,
                FrontFace: stencil_face,
                BackFace: stencil_face,
            };
            let mut depth_state = None;
            d.CreateDepthStencilState(&depth_desc, Some(&mut depth_state))?;
            pipeline.depth_state = depth_state;

            // One float4 of per-pass parameters, rewritten between passes.
            let param_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: mask(D3D11_BIND_CONSTANT_BUFFER.0),
                CPUAccessFlags: mask(D3D11_CPU_ACCESS_WRITE.0),
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut param_buffer = None;
            d.CreateBuffer(&param_desc, None, Some(&mut param_buffer))?;
            pipeline.param_buffer = param_buffer;

            self.bloom = pipeline;
        }
        Ok(())
    }

    /// (Re)allocate the bloom copy and the half-res ping-pong pair.
    ///
    /// Called from `new` and from `resize`; the old targets are replaced rather
    /// than freed explicitly, so a stale view can never outlive its texture.
    fn resize_bloom_targets(&mut self) -> windows::core::Result<()> {
        let (width, height) = (self.device.width().max(1), self.device.height().max(1));
        // SAFETY: complete descriptions into live `Option` slots; the views are
        // created from the textures created in this same block.
        unsafe {
            let d = &self.device.device;

            // The full-res copy needs to be readable, never renderable: nothing
            // draws into it, so `CopyResource` is its only writer.
            let source_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: mask(D3D11_BIND_SHADER_RESOURCE.0),
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut source = None;
            d.CreateTexture2D(&source_desc, None, Some(&mut source))?;
            self.bloom.source = source;
            let source = self.bloom.source.as_ref().expect("bloom source");

            let source_view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ViewDimension: windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                },
            };
            let mut source_view = None;
            d.CreateShaderResourceView(source, Some(&source_view_desc), Some(&mut source_view))?;
            self.bloom.source_view = source_view;

            // The half-res pair: renderable and readable, one per blur pass.
            let half_desc = D3D11_TEXTURE2D_DESC {
                Width: (width / 2).max(1),
                Height: (height / 2).max(1),
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: mask(D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0),
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            // Two identical allocations, differing only in which half of the
            // pair they land in; written explicitly rather than through a
            // slot-indexed helper because the fields are distinct `Option`s.
            // The body runs inside this block's own `unsafe` frame, the
            // closure only sees already-live handles.
            let half = |bloom: &mut BloomPipeline,
                        d: &ID3D11Device,
                        desc: &D3D11_TEXTURE2D_DESC|
             -> windows::core::Result<()> {
                let mut texture = None;
                d.CreateTexture2D(desc, None, Some(&mut texture))?;
                let texture = texture.expect("half-res bloom texture");
                let rtv_desc = D3D11_RENDER_TARGET_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 },
                    },
                };
                let mut target = None;
                d.CreateRenderTargetView(&texture, Some(&rtv_desc), Some(&mut target))?;
                let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension:
                        windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                    },
                };
                let mut view = None;
                d.CreateShaderResourceView(&texture, Some(&srv_desc), Some(&mut view))?;
                // First call fills the ping half, second the pong half.
                if bloom.ping.is_none() {
                    bloom.ping = Some(texture.clone());
                    bloom.ping_target = target.clone();
                    bloom.ping_view = view.clone();
                } else {
                    bloom.pong = Some(texture);
                    bloom.pong_target = target;
                    bloom.pong_view = view;
                }
                Ok(())
            };
            half(&mut self.bloom, d, &half_desc)?;
            half(&mut self.bloom, d, &half_desc)?;
        }
        self.bloom.viewport = BloomPipeline::viewport(width, height);
        Ok(())
    }

    /// Build the anti-alias pass's shaders, sampler, states and parameter buffer.
    ///
    /// Same split as the bloom chain: this half survives a resize, and the
    /// fullscreen copy target in [`Self::resize_fxaa_targets`] is the only
    /// piece that follows the window. The vertex shader is compiled from the
    /// bloom triangle's binary - a fullscreen triangle is a fullscreen
    /// triangle - but as its own object so neither pass can break the other.
    fn create_fxaa_pipeline(&mut self, vs: &[u8], ps: &[u8]) -> windows::core::Result<()> {
        // SAFETY: complete descriptions into live `Option` slots on the device
        // that consumes them, as in `create_pipeline`.
        unsafe {
            let d = &self.device.device;
            let mut pipeline = std::mem::replace(
                &mut self.fxaa,
                FxaaPipeline::new(self.device.width(), self.device.height()),
            );

            let mut vertex_shader = None;
            d.CreateVertexShader(vs, None, Some(&mut vertex_shader))?;
            pipeline.vertex_shader = vertex_shader;

            let mut pixel_shader = None;
            d.CreatePixelShader(ps, None, Some(&mut pixel_shader))?;
            pipeline.pixel_shader = pixel_shader;

            // The same clamp sampler the bloom chain uses: the inset walk
            // samples sub-texel offsets, and wrapping at an edge would drag the
            // opposite border's brightness into the smoothing there.
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: 0.0,
            };
            let mut sampler = None;
            d.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            pipeline.sampler = sampler;

            // Depth off in exactly the bloom chain's way: this pass reads one
            // texture and covers the screen, and has nothing to ask a depth
            // view it would not also have to unbind for its own target.
            let keep = D3D11_STENCIL_OP_KEEP;
            let stencil_face = D3D11_DEPTH_STENCILOP_DESC {
                StencilFailOp: keep,
                StencilDepthFailOp: keep,
                StencilPassOp: keep,
                StencilFunc: D3D11_COMPARISON_ALWAYS,
            };
            let depth_desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: false.into(),
                DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO,
                DepthFunc: D3D11_COMPARISON_ALWAYS,
                StencilEnable: false.into(),
                StencilReadMask: 0,
                StencilWriteMask: 0,
                FrontFace: stencil_face,
                BackFace: stencil_face,
            };
            let mut depth_state = None;
            d.CreateDepthStencilState(&depth_desc, Some(&mut depth_state))?;
            pipeline.depth_state = depth_state;

            // One float4: 1/screen, rewritten per frame so a resize can never
            // leave the walk measuring against last frame's texel size.
            let param_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: mask(D3D11_BIND_CONSTANT_BUFFER.0),
                CPUAccessFlags: mask(D3D11_CPU_ACCESS_WRITE.0),
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut param_buffer = None;
            d.CreateBuffer(&param_desc, None, Some(&mut param_buffer))?;
            pipeline.param_buffer = param_buffer;

            self.fxaa = pipeline;
        }
        Ok(())
    }

    /// (Re)allocate the fullscreen copy the pass smooths from.
    fn resize_fxaa_targets(&mut self) -> windows::core::Result<()> {
        let (width, height) = (self.device.width().max(1), self.device.height().max(1));
        // SAFETY: complete descriptions into live `Option` slots; the view is
        // created from the texture created in this same block.
        unsafe {
            let d = &self.device.device;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                // Readable, never renderable: the pass draws its answer straight
                // onto the back buffer, and `CopyResource` is the copy's only
                // writer.
                BindFlags: mask(D3D11_BIND_SHADER_RESOURCE.0),
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut source = None;
            d.CreateTexture2D(&desc, None, Some(&mut source))?;
            self.fxaa.source = source;

            let source = self.fxaa.source.as_ref().expect("fxaa source");
            let view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ViewDimension: windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
                },
            };
            let mut view = None;
            d.CreateShaderResourceView(source, Some(&view_desc), Some(&mut view))?;
            self.fxaa.source_view = view;
        }
        self.fxaa.viewport = FxaaPipeline::viewport(width, height);
        Ok(())
    }

    /// Run the whole bloom chain over the just-drawn frame.///
    /// Called from `render` after the world pass and before the overlay: the
    /// chain works on the finished picture, and the overlay must stay crisp
    /// above whatever light smear it sits on. Returns how many draws it made so
    /// the stats can count them like any other pass.
    ///
    /// The order is the one the module comment names: copy the back buffer,
    /// bright-pass it into ping, run `bloom::BLUR_ITERATIONS` horizontal and
    /// vertical pairs through the ping-pong pair, then composite ping back over
    /// the screen additively. An even iteration count is load-bearing - it ends
    /// with the blurred picture back in ping, which is what the composite reads.
    fn run_bloom_passes(&mut self) -> windows::core::Result<u32> {
        // The chain needs every one of its members; if any is missing - a failed
        // resize, an earlier creation error - the effect is skipped rather than
        // the frame failing over it. Presence is checked by collecting the
        // handles into locals first, which also settles the borrows before the
        // unsafe block below instead of arguing with the borrow checker inside
        // it. The tuple order is shader-first so the match below lines up.
        let Some(rtv) = self.device.rtv.clone() else {
            return Ok(0);
        };
        let handles_of = |pipeline: &BloomPipeline| {
            (
                pipeline.vertex_shader.clone(),
                pipeline.bright_shader.clone(),
                pipeline.blur_shader.clone(),
                pipeline.composite_shader.clone(),
                pipeline.sampler.clone(),
                pipeline.blend_state.clone(),
                pipeline.depth_state.clone(),
                pipeline.param_buffer.clone(),
                pipeline.source.clone(),
                pipeline.source_view.clone(),
                pipeline.ping_target.clone(),
                pipeline.ping_view.clone(),
                pipeline.pong_target.clone(),
                pipeline.pong_view.clone(),
                pipeline.viewport.clone(),
            )
        };
        let (
            vertex_shader,
            bright_shader,
            blur_shader,
            composite_shader,
            sampler,
            blend_state,
            depth_state,
            param_buffer,
            source,
            source_view,
            ping_target,
            ping_view,
            pong_target,
            pong_view,
            half_viewport,
        ) = match handles_of(&self.bloom) {
            (
                Some(vs),
                Some(bright),
                Some(blur),
                Some(composite),
                Some(sampler),
                Some(blend),
                Some(depth),
                Some(params),
                Some(source),
                Some(source_view),
                Some(ping_target),
                Some(ping_view),
                Some(pong_target),
                Some(pong_view),
                viewport,
            ) => (
                vs,
                bright,
                blur,
                composite,
                sampler,
                blend,
                depth,
                params,
                source,
                source_view,
                ping_target,
                ping_view,
                pong_target,
                pong_view,
                viewport,
            ),
            _ => return Ok(0),
        };
        // The copy needs the back-buffer texture itself; the view alone cannot
        // be a `CopyResource` source.
        let Some(back_buffer) = self.device.back_buffer.clone() else {
            return Ok(0);
        };
        let screen_viewport = self.viewport.clone();

        // SAFETY: every handle was created in `create_bloom_pipeline` or
        // `resize_bloom_targets` and lives on `self`; the views and targets
        // handed to the device here describe themselves, and each pass binds
        // only one target at slot 0, replacing the previous pass's binding so a
        // texture is never simultaneously source and destination.
        unsafe {
            let ctx = &self.device.context;

            // A trivial per-pass parameter write: one float4, the tap step this
            // walk's axis uses plus 1/target size for both axes. The pixel
            // shaders start from the SV_POSITION pixel centre and scale by zw
            // into uv, so the scale has to be current at every pass, bright and
            // composite included. Mapped and unmapped inline because the value
            // changes between the passes and never leaves this frame.
            let set_params = |ctx: &ID3D11DeviceContext,
                              buffer: &ID3D11Buffer,
                              step_x: f32,
                              step_y: f32,
                              scale_x: f32,
                              scale_y: f32|
             -> windows::core::Result<()> {
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    ctx.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
                    if !mapped.pData.is_null() {
                        let params = [step_x, step_y, scale_x, scale_y];
                        std::ptr::copy_nonoverlapping(
                            params.as_ptr(),
                            mapped.pData as *mut f32,
                            params.len(),
                        );
                    }
                    ctx.Unmap(buffer, 0);
                    Ok(())
                };

            // Drop the world pass's texture bindings before the copy: the source
            // texture is written by `CopyResource` on the GPU right after, and a
            // resource that is both a shader input and a copy destination is a
            // hazard the debug layer flags and the runtime leaves undefined.
            let unbound: [Option<ID3D11ShaderResourceView>; 8] =
                std::array::from_fn(|_| None);
            ctx.PSSetShaderResources(0, Some(&unbound));

            // Copy the finished frame whole. The back buffer is only read from
            // here, never sampled itself - it cannot be, while still the render
            // target - so the chain begins from this private copy.
            ctx.CopyResource(&source, &back_buffer);

            // Chain-wide input assembly: no buffers at all, the fullscreen
            // triangle is synthesised from `SV_VertexID`; whatever layout the
            // world pass left bound would otherwise be validating quads
            // against a vertex list these shaders never read.
            ctx.IASetInputLayout(None);
            ctx.IASetVertexBuffers(0, 0, None, None, None);
            ctx.IASetIndexBuffer(None, DXGI_FORMAT_UNKNOWN, 0);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(Some(&vertex_shader), None);
            ctx.PSSetSamplers(0, Some(std::slice::from_ref(&Some(sampler))));
            // Bound for the whole chain although only the blur shader reads it:
            // rebinding per pass costs nothing and reads worse.
            ctx.PSSetConstantBuffers(0, Some(std::slice::from_ref(&Some(param_buffer.clone()))));
            // Depth state off, and the depth view unbound with it: these passes
            // draw over a finished frame and have nothing to ask its depth.
            ctx.OMSetDepthStencilState(Some(&depth_state), 0);
            ctx.RSSetViewports(Some(std::slice::from_ref(&half_viewport)));
            ctx.PSSetShaderResources(0, Some(&[Some(source_view)]));

            // Bright pass into ping, at half res. Blending stays off until the
            // composite: the intermediate halves must hold the processed pixels
            // themselves, not add them to last frame's leftovers in the same
            // target. The parameter scale is 1/half: the pass draws at half
            // resolution and its pixel centres must map onto 0..1 uv.
            let half_w = half_viewport.Width.max(1.0);
            let half_h = half_viewport.Height.max(1.0);
            set_params(ctx, &param_buffer, 0.0, 0.0, 1.0 / half_w, 1.0 / half_h)?;
            ctx.PSSetShader(Some(&bright_shader), None);
            ctx.OMSetRenderTargets(Some(&[Some(ping_target.clone())]), None);
            ctx.Draw(3, 0);

            // The blur: one axes-per-pass shader walking ping and pong. Each
            // iteration is horizontal then vertical, so an even count ends back
            // in ping; the composite below knows that and samples ping alone.
            // xy carries the step for the axis being blurred, zw is the same
            // 1/half size the bright pass used, both targets share it.
            ctx.PSSetShader(Some(&blur_shader), None);
            for _ in 0..bloom::BLUR_ITERATIONS {
                // Horizontal, ping into pong.
                set_params(ctx, &param_buffer, 1.0 / half_w, 0.0, 1.0 / half_w, 1.0 / half_h)?;
                ctx.OMSetRenderTargets(Some(&[Some(pong_target.clone())]), None);
                ctx.PSSetShaderResources(0, Some(&[Some(ping_view.clone())]));
                ctx.Draw(3, 0);
                // Vertical, pong back into ping: the pair closes each
                // iteration, leaving the composite's input in one place.
                set_params(ctx, &param_buffer, 0.0, 1.0 / half_h, 1.0 / half_w, 1.0 / half_h)?;
                ctx.OMSetRenderTargets(Some(&[Some(ping_target.clone())]), None);
                ctx.PSSetShaderResources(0, Some(&[Some(pong_view.clone())]));
                ctx.Draw(3, 0);
            }

            // Composite over the frame itself: back to the screen viewport, the
            // depth view and blend state it needs. The additive blend is the
            // one pass state on this chain, because everything before it built
            // the picture it is adding. The scale switches to 1/screen: this
            // pass draws at full resolution again.
            let screen_w = screen_viewport.Width.max(1.0);
            let screen_h = screen_viewport.Height.max(1.0);
            set_params(ctx, &param_buffer, 0.0, 0.0, 1.0 / screen_w, 1.0 / screen_h)?;
            ctx.PSSetShader(Some(&composite_shader), None);
            ctx.RSSetViewports(Some(std::slice::from_ref(&screen_viewport)));
            ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            ctx.OMSetBlendState(Some(&blend_state), None, 0xffff_ffff);
            ctx.PSSetShaderResources(0, Some(&[Some(ping_view)]));
            ctx.Draw(3, 0);
        }
        // Four scissor-free fullscreen draws and one copy, every frame the
        // world drew at all.
        Ok(4)
    }

    /// Anti-alias the finished frame in place.
    ///
    /// Runs after bloom: it must read the picture at its final colours, or it
    /// smooths edges whose contrast the bloom pass would have moved again. The
    /// copy of the back buffer is what makes "draw over itself" legal - the
    /// pass samples the copy and renders its answer straight over the screen.
    /// Returns the draw count for the frame stats.
    fn run_fxaa_pass(&mut self) -> windows::core::Result<u32> {
        // Same presence-collect as the bloom chain: any missing member skips
        // the pass rather than failing the frame, and the handles are settled
        // into locals before the unsafe block borrows the context.
        let Some(rtv) = self.device.rtv.clone() else {
            return Ok(0);
        };
        let handles_of = |pipeline: &FxaaPipeline| {
            (
                pipeline.vertex_shader.clone(),
                pipeline.pixel_shader.clone(),
                pipeline.sampler.clone(),
                pipeline.depth_state.clone(),
                pipeline.param_buffer.clone(),
                pipeline.source.clone(),
                pipeline.source_view.clone(),
                pipeline.viewport.clone(),
            )
        };
        let (vertex_shader, pixel_shader, sampler, depth_state, param_buffer, source, source_view, viewport) =
            match handles_of(&self.fxaa) {
                (
                    Some(vs),
                    Some(pixel),
                    Some(sampler),
                    Some(depth),
                    Some(params),
                    Some(source),
                    Some(view),
                    viewport,
                ) => (vs, pixel, sampler, depth, params, source, view, viewport),
                _ => return Ok(0),
            };
        let Some(back_buffer) = self.device.back_buffer.clone() else {
            return Ok(0);
        };

        // SAFETY: every handle was created in `create_fxaa_pipeline` or
        // `resize_fxaa_targets` and lives on `self`. The copy reads the back
        // buffer, which is bound as a target but never as a source, and the
        // pass binds its own copy as the lone shader input, never a target.
        unsafe {
            let ctx = &self.device.context;

            // The pass is one draw and one copy; the world's rasteriser and
            // blend are harmless here, the depth view is unbound along with the
            // target switch, and the shader depends on nothing else.
            ctx.CopyResource(&source, &back_buffer);

            // Per-frame parameter: (1/w, 1/h) - 1/screen, the scale the shader
            // turns its pixel-centre position into uv with, and the texel the
            // walk measures in. Mapped inline because it changes with the
            // viewport every frame.
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&param_buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                let texel = [
                    1.0 / viewport.Width,
                    1.0 / viewport.Height,
                    0.0,
                    0.0,
                ];
                std::ptr::copy_nonoverlapping(
                    texel.as_ptr(),
                    mapped.pData as *mut f32,
                    texel.len(),
                );
            }
            ctx.Unmap(&param_buffer, 0);

            ctx.IASetInputLayout(None);
            ctx.IASetVertexBuffers(0, 0, None, None, None);
            ctx.IASetIndexBuffer(None, DXGI_FORMAT_UNKNOWN, 0);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(Some(&vertex_shader), None);
            ctx.PSSetShader(Some(&pixel_shader), None);
            ctx.PSSetSamplers(0, Some(std::slice::from_ref(&Some(sampler))));
            ctx.PSSetConstantBuffers(0, Some(std::slice::from_ref(&Some(param_buffer))));
            ctx.PSSetShaderResources(0, Some(&[Some(source_view)]));
            ctx.OMSetDepthStencilState(Some(&depth_state), 0);
            ctx.RSSetViewports(Some(std::slice::from_ref(&viewport)));
            // The answer replaces the frame wholesale: no blending, every pixel
            // of the smoothed picture is the pixel that will be presented.
            ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            ctx.OMSetBlendState(None, None, 0xffff_ffff);
            ctx.Draw(3, 0);
        }
        Ok(1)
    }

    /// Tell the renderer which sun to light this map with.
    ///
    /// Called on a map change and once at startup. Until it is called the engine's default
    /// is in use, which is what a map with no `env_sun` gets anyway.
    pub fn set_sun(&mut self, sun: crate::physics::map::SunSettings) {
        self.sun_settings = sun;
        // Applied immediately rather than at the next frame, so the very first frame of a
        // level is already lit by that level's sun. Otherwise a level loads, paints one
        // frame with the previous map's light, and the change is visible as a flash.
        let _ = self.upload_sun();
        // The sky comes from the same place the sun does, so it moves with it.
        self.clear_colour = sky_colour(self.globals.exposure, self.globals.rain_amount, sun);
    }

    /// The sun this renderer is currently lighting with.
    pub fn sun(&self) -> crate::physics::map::SunSettings {
        self.sun_settings
    }

    /// Upload the static world mesh, replacing whatever was there.
    pub fn upload_mesh(&mut self, mesh: &Mesh) -> windows::core::Result<()> {
        if mesh.is_empty() {
            // Keep an empty world drawable rather than leaving the previous map's
            // geometry on screen.
            self.index_count = 0;
            self.vertex_count = 0;
            return Ok(());
        }

        let vertex_desc = D3D11_BUFFER_DESC {
            ByteWidth: (mesh.vertices.len() * std::mem::size_of::<Vertex>()) as u32,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: mask(D3D11_BIND_VERTEX_BUFFER.0),
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let initial = D3D11_SUBRESOURCE_DATA {
            pSysMem: mesh.vertices.as_ptr() as *const _,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut vb: Option<ID3D11Buffer> = None;
        // SAFETY: `mesh.vertices` outlives the call, is `Vertex`-aligned, and the
        // byte width matches its length.
        unsafe {
            self.device
                .device
                .CreateBuffer(&vertex_desc, Some(&initial), Some(&mut vb))?;
        }
        self.vertex_buffer = vb;
        self.vertex_count = mesh.vertices.len() as u32;

        let index_desc = D3D11_BUFFER_DESC {
            ByteWidth: (mesh.indices.len() * std::mem::size_of::<u32>()) as u32,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: mask(D3D11_BIND_INDEX_BUFFER.0),
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let initial = D3D11_SUBRESOURCE_DATA {
            pSysMem: mesh.indices.as_ptr() as *const _,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut ib: Option<ID3D11Buffer> = None;
        // SAFETY: `mesh.indices` is a `u32` array, which is exactly what a
        // 4-byte-stride index buffer expects.
        unsafe {
            self.device
                .device
                .CreateBuffer(&index_desc, Some(&initial), Some(&mut ib))?;
        }
        self.index_buffer = ib;
        self.index_count = mesh.indices.len() as u32;
        Ok(())
    }

/// Write the sun and ambient constants.
    ///
    /// Separate from [`Self::upload_globals`] because these change when the map changes
    /// rather than every frame, and because they live in their own buffer so that the
    /// world constants' offsets - which are already packed to the byte and checked against
    /// the shader - do not have to move to make room.
    fn upload_sun(&mut self) -> windows::core::Result<()> {
        let Some(buffer) = &self.sun_buffer else {
            return Ok(());
        };
        let sun = SunGlobals::from_settings(self.sun_settings);
        self.sun_globals = sun;
        // SAFETY: the buffer was created as DYNAMIC with CPU write access, and
        // WRITE_DISCARD makes the previous contents irrelevant.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.device
                .context
                .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                std::ptr::copy_nonoverlapping(
                    &sun as *const SunGlobals as *const u8,
                    mapped.pData as *mut u8,
                    SunGlobals::SIZE,
                );
            }
            self.device.context.Unmap(buffer, 0);
        }
        Ok(())
    }

    /// Write this frame's cell list into the mapped grid buffer.
    ///
    /// Kept apart from [`Self::upload_globals`] because its input comes from a
    /// different assembly line: the globals are a `Globals` struct with checked
    /// offsets, while the grid is rebuilt on the CPU from the camera and the raw
    /// light list and arrives whole.
    fn upload_light_grid(&mut self, grid: &LightGridPack) -> windows::core::Result<()> {
        let Some(buffer) = &self.grid_buffer else {
            return Ok(());
        };
        // SAFETY: the buffer was created as DYNAMIC with CPU write access, and
        // WRITE_DISCARD makes the previous contents irrelevant.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.device
                .context
                .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                std::ptr::copy_nonoverlapping(
                    grid as *const LightGridPack as *const u8,
                    mapped.pData as *mut u8,
                    LightGridPack::SIZE,
                );
            }
            self.device.context.Unmap(buffer, 0);
        }
        Ok(())
    }

    /// Write the sun's projection into the shadow constant buffer.
    ///
    /// Kept apart from [`Self::upload_globals`] because the matrix is recomputed
    /// here rather than carried in `Globals`: both the shadow pass and the world
    /// pass read the same value, but neither of them reads it from the same
    /// buffer, and the shadow pass runs before the world's constants are even
    /// needed.
    fn upload_shadow(&mut self, matrix: &Mat4) -> windows::core::Result<()> {
        let globals = ShadowGlobals::from_projection(matrix);
        let Some(buffer) = &self.shadow_buffer else {
            return Ok(());
        };
        self.shadow_globals = globals;
        // SAFETY: the buffer was created as DYNAMIC with CPU write access, and
        // WRITE_DISCARD makes the previous contents irrelevant.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.device
                .context
                .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                std::ptr::copy_nonoverlapping(
                    &globals as *const ShadowGlobals as *const u8,
                    mapped.pData as *mut u8,
                    ShadowGlobals::SIZE,
                );
            }
            self.device.context.Unmap(buffer, 0);
        }
        Ok(())
    }

    /// Draw the shadow pass: the whole world, depth only, from the sun.
    ///
    /// Called before [`Self::begin_pass`] clears the screen, because the two
    /// passes want different output bindings and the shadow pass would otherwise
    /// have to unbind the back buffer, draw, and bind it straight back.
    fn draw_shadow_pass(&mut self, matrix: &Mat4) -> windows::core::Result<()> {
        self.upload_shadow(matrix)?;
        let Some(dsv) = self.shadow_dsv.as_ref() else {
            return Ok(());
        };
        let Some(vertex_shader) = self.shadow_vertex_shader.as_ref() else {
            return Ok(());
        };
        // SAFETY: all pipeline state was created in `new` and kept alive on
        // `self`; the map's depth view and the world vertex buffers were
        // validated when their resources were created or uploaded.
        unsafe {
            let ctx = &self.device.context;

            // Slot 3 may still hold the shadow map from the previous frame's
            // world pass; writing to a texture while it is bound as a source is
            // a hazard D3D11 does not silently fix, so the read is dropped
            // before the write.
            let unbound: [Option<ID3D11ShaderResourceView>; 1] = [None];
            ctx.PSSetShaderResources(3, Some(&unbound));
            ctx.PSSetShaderResources(0, Some(&[None, None, None]));

            // Depth only: no render target, so no pixel stage runs at all.
            ctx.OMSetRenderTargets(None, Some(dsv));
            ctx.ClearDepthStencilView(dsv, D3D11_CLEAR_DEPTH.0, 1.0, 0);
            ctx.RSSetState(self.raster_state.as_ref());
            ctx.RSSetViewports(Some(std::slice::from_ref(&self.shadow_viewport)));
            ctx.OMSetDepthStencilState(self.depth_state.as_ref(), 0);
            ctx.VSSetShader(Some(vertex_shader), None);
            ctx.PSSetShader(None, None);
            // The shadow vertex shader reads the matrix at its own b0, which is
            // the same slot the world pass uses for `Globals` - the two passes
            // never run concurrently, so the slot is rewritten per pass.
            ctx.VSSetConstantBuffers(0, Some(std::slice::from_ref(&self.shadow_buffer)));
            ctx.IASetInputLayout(self.input_layout.as_ref());
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);

            // The same vertex and index buffers the world pass draws, from the
            // sun's point of view. Culling stays off, matching the world pass:
            // a back face cast away from the sun is still a caster's depth.
            let vertex_buffers: [Option<ID3D11Buffer>; 1] = [self.vertex_buffer.clone()];
            let strides = [Vertex::STRIDE];
            let offsets = [0u32];
            ctx.IASetVertexBuffers(
                0,
                1,
                Some(vertex_buffers.as_ptr()),
                Some(strides.as_ptr()),
                Some(offsets.as_ptr()),
            );
            ctx.IASetIndexBuffer(self.index_buffer.as_ref(), DXGI_FORMAT_R32_UINT, 0);
            ctx.DrawIndexed(self.index_count, 0, 0);
        }
        Ok(())
    }

    /// Write this frame's constants into the mapped constant buffer.
    fn upload_globals(&mut self, globals: &Globals) -> windows::core::Result<()> {
        self.globals = *globals;
        // The clear colour is part of the frame's constants, not a constant of the
        // renderer: it has to go through the same exposure and tone curve as everything
        // else, or the sky stays put while the world moves. And it comes from the same
        // place the sky does, so a map with a different `light_environment` gets a
        // different sky rather than the same sky over a differently lit world.
        self.clear_colour = sky_colour(globals.exposure, globals.rain_amount, self.sun_settings);
        // The sun buffer is written here for the same reason and at the same time: it is
        // another set of this frame's numbers, and splitting it out of the world constants
        // is only because the map's sun changes on a map change rather than per frame.
        self.upload_sun()?;
        let Some(buffer) = &self.globals_buffer else {
            return Ok(());
        };
        // SAFETY: the buffer was created as DYNAMIC with CPU write access, and
        // WRITE_DISCARD makes the previous contents irrelevant.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.device
                .context
                .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                std::ptr::copy_nonoverlapping(
                    globals as *const Globals as *const u8,
                    mapped.pData as *mut u8,
                    Globals::SIZE,
                );
            }
            self.device.context.Unmap(buffer, 0);
        }
        Ok(())
    }

/// Draw one frame of the uploaded world from `camera`.
///
/// `lights` is packed into the constant buffer every frame, so a light can be
/// moved, added or removed between frames without touching the vertex data.
pub fn render(
    &mut self,
    camera: &Camera,
    lights: &[Light],
    weather: Weather,
) -> windows::core::Result<()> {
    let aspect = self.device.width() as f32 / self.device.height().max(1) as f32;
    // The frame's lighting is packed here rather than in `upload_globals`,
    // because packing needs the screen size and the camera together: the cells
    // are a screen-space answer to which lamps this window can see, and the
    // caller's list is only the lamps that exist.
    let frame = lightgrid::pack_frame(
        camera,
        self.device.width().max(1) as f32,
        self.device.height().max(1) as f32,
        lights,
    );
    let mut globals = Globals::from_camera(camera, aspect, &frame.lights);
    globals.apply_weather(weather);
    // The grid arrives before the globals so a frame never draws with a cell
    // list naming slots the globals buffer has not been given yet.
    self.upload_light_grid(&frame.grid)?;
    self.upload_globals(&globals)?;

    // The shadow pass runs before the screen pass, so its output binding does
    // not have to be stripped and handed straight back: `begin_pass` replaces
    // the whole output section anyway. The matrix follows the sun the map
    // actually asked for, normalised in `apply_weather`, chasing the camera eye.
    if self.index_count > 0 {
        let travel = Vec3 {
            x: globals.sun_direction[0],
            y: globals.sun_direction[1],
            z: globals.sun_direction[2],
        };
        let sun_matrix = shadow::view_projection(camera.eye, travel);
        self.draw_shadow_pass(&sun_matrix)?;
    }
    if !self.begin_pass() {
        return Ok(());
    }

        if self.index_count == 0 {
            // Nothing uploaded: the clear from `begin_pass` is the whole frame.
            return Ok(());
        }

        // SAFETY: all pipeline state was created in `new` and kept alive on
        // `self`; the buffers were validated when uploaded.
        unsafe {
            let ctx = &self.device.context;
            ctx.VSSetShader(self.vertex_shader.as_ref(), None);
            ctx.PSSetShader(self.pixel_shader.as_ref(), None);
ctx.VSSetConstantBuffers(0, Some(std::slice::from_ref(&self.globals_buffer)));
            ctx.PSSetConstantBuffers(0, Some(std::slice::from_ref(&self.globals_buffer)));
            // Slot 1 is the sun. Both stages: the vertex shader does not read it yet, but
            // binding it in one place means a future sky drawn as geometry gets it without
            // anyone having to remember.
            ctx.VSSetConstantBuffers(1, Some(std::slice::from_ref(&self.sun_buffer)));
            ctx.PSSetConstantBuffers(1, Some(std::slice::from_ref(&self.sun_buffer)));
            // Slot 2 is the light grid, pixel stage only: only the lamp loop
            // reads cells, and the vertex stage has nothing to ask a screen cell.
            ctx.PSSetConstantBuffers(2, Some(std::slice::from_ref(&self.grid_buffer)));
            // Slot 3 is the shadow: the map a pixel is looked up in and the same
            // sun matrix the shadow pass wrote with. The two agreeing is what
            // makes a shadow land where its caster was drawn.
            ctx.PSSetConstantBuffers(3, Some(std::slice::from_ref(&self.shadow_buffer)));
            let shadow_resource: [Option<ID3D11ShaderResourceView>; 1] = [self.shadow_srv.clone()];
            ctx.PSSetShaderResources(3, Some(&shadow_resource));
            ctx.PSSetSamplers(1, Some(std::slice::from_ref(&self.shadow_sampler)));
            ctx.IASetInputLayout(self.input_layout.as_ref());
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
ctx.PSSetSamplers(0, Some(std::slice::from_ref(&self.sampler)));

            // The three texture arrays, in the order the shader declares them: albedo,
            // normal, then ORM. Bound before the draw because a sampler left over from
            // the overlay pass would be filtering them with the wrong state.
            if let Some(materials) = &self.material_textures {
                ctx.PSSetShaderResources(0, Some(&materials.views));
            }

            // `IASetVertexBuffers` takes raw pointer arrays rather than slices, so
            // the single-slot arrays below must outlive the call; they do, being
            // locals of this frame.
            let vertex_buffers: [Option<ID3D11Buffer>; 1] = [self.vertex_buffer.clone()];
            let strides = [Vertex::STRIDE];
            let offsets = [0u32];
            ctx.IASetVertexBuffers(
                0,
                1,
                Some(vertex_buffers.as_ptr()),
                Some(strides.as_ptr()),
                Some(offsets.as_ptr()),
            );
            ctx.IASetIndexBuffer(self.index_buffer.as_ref(), DXGI_FORMAT_R32_UINT, 0);
            ctx.DrawIndexed(self.index_count, 0, 0);
        }

        // Two draws (shadow, then world) whenever there is a world to draw; the
        // shadow pass runs first and does not touch the counters beyond this one.
        // Bloom runs over the finished frame and adds its own draws on top - the
        // copy is not a draw and is not counted.
        let mut draw_calls = 2;
        self.stats.vertices = self.vertex_count;
        self.stats.triangles = self.index_count / 3;
        match self.run_bloom_passes() {
            Ok(passes) => draw_calls += passes,
            // A failed bloom pass must not lose the frame the world already
            // drew; the effect dims next frame instead.
            Err(_) => {}
        }
        // Anti-aliasing reads the frame at its final colours, so it is the last
        // screen pass before the overlay: the overlay then draws crisp text
        // above everything the smoothing touched.
        match self.run_fxaa_pass() {
            Ok(passes) => draw_calls += passes,
            Err(_) => {}
        }
        self.stats.draw_calls = draw_calls;
        Ok(())
    }

    /// Bind the pipeline and clear the target and depth buffer.
    ///
    /// Returns false when there is no back buffer to draw into, which only
    /// happens if a resize failed; the caller should then skip the frame instead
    /// of binding a view to nothing.
    fn begin_pass(&self) -> bool {
        let Some(rtv) = self.device.rtv.as_ref() else {
            return false;
        };
        // SAFETY: same state objects as `render`.
        unsafe {
            let ctx = &self.device.context;
            // The render-target array is a list of optional slots; slot 0 is the
            // one back buffer this swap chain has.
            let targets = [Some(rtv.clone())];
            ctx.RSSetState(self.raster_state.as_ref());
            ctx.RSSetViewports(Some(std::slice::from_ref(&self.viewport)));
            ctx.OMSetDepthStencilState(self.depth_state.as_ref(), 0);
            ctx.OMSetRenderTargets(Some(&targets), self.device.depth_view.as_ref());
            ctx.OMSetBlendState(None, None, 0xffff_ffff);
            ctx.ClearRenderTargetView(rtv, &self.clear_colour);
            if let Some(depth) = &self.device.depth_view {
                ctx.ClearDepthStencilView(depth, D3D11_CLEAR_DEPTH.0, 1.0, 0);
            }
        }
        true
    }

    /// Draw a screen-space overlay on top of the world.
    ///
    /// Must be called after [`Renderer::render`], with no depth clear in between:
    /// the overlay shares the back buffer and blends over whatever the world pass
    /// left there. An empty batch is a no-op, so a closed console costs nothing.
    pub fn draw_overlay(&mut self, batch: &crate::render::hud::TextBatch) -> windows::core::Result<()> {
        self.hud.index_count = 0;
        if batch.is_empty() {
            return Ok(());
        }
        if self.device.rtv.is_none() {
            return Ok(());
        }

        self.upload_overlay_vertices(&batch.vertices)?;
        self.upload_overlay_indices(&batch.indices)?;

        let (width, height) = (self.device.width() as f32, self.device.height() as f32);
        self.upload_hud_matrix(screen_matrix(width, height))?;

        // SAFETY: every object here was created in `create_hud_pipeline` and is
        // kept alive on `self`; the buffers were just filled.
        unsafe {
            let ctx = &self.device.context;
            let targets = [self.device.rtv.clone()];
            ctx.RSSetState(self.hud.raster_state.as_ref());
            ctx.OMSetDepthStencilState(self.hud.depth_state.as_ref(), 0);
            ctx.OMSetRenderTargets(Some(&targets), None);
            ctx.OMSetBlendState(self.hud.blend_state.as_ref(), None, 0xffff_ffff);
            ctx.VSSetShader(self.hud.vertex_shader.as_ref(), None);
            ctx.PSSetShader(self.hud.pixel_shader.as_ref(), None);
            ctx.VSSetConstantBuffers(0, Some(std::slice::from_ref(&self.hud.matrix_buffer)));
            ctx.IASetInputLayout(self.hud.input_layout.as_ref());
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);

            let vertices = [self.hud.vertex_buffer.clone()];
            let strides = [crate::render::hud::TEXT_VERTEX_STRIDE];
            let offsets = [0u32];
            ctx.IASetVertexBuffers(
                0,
                1,
                Some(vertices.as_ptr()),
                Some(strides.as_ptr()),
                Some(offsets.as_ptr()),
            );
            ctx.IASetIndexBuffer(self.hud.index_buffer.as_ref(), DXGI_FORMAT_R32_UINT, 0);
            ctx.DrawIndexed(self.hud.index_count, 0, 0);
        }
        Ok(())
    }

    /// Upload the overlay vertex buffer, growing it only when needed.
    fn upload_overlay_vertices(
        &mut self,
        vertices: &[crate::render::hud::TextVertex],
    ) -> windows::core::Result<()> {
let needed = std::mem::size_of_val(vertices).max(1) as u32;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: needed,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: mask(D3D11_BIND_VERTEX_BUFFER.0),
            CPUAccessFlags: mask(D3D11_CPU_ACCESS_WRITE.0),
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        // A dynamic buffer can always be rewritten, so it is reused as-is; it is
        // only recreated if the batch outgrew it.
        let must_recreate = match &self.hud.vertex_buffer {
            None => true,
            Some(buffer) => {
                let mut existing = D3D11_BUFFER_DESC::default();
                // SAFETY: the out slot is a live local.
                unsafe { buffer.GetDesc(&mut existing) };
                existing.ByteWidth < needed
            }
        };
        if must_recreate {
            let mut buffer = None;
            // SAFETY: the description is complete and the out slot is valid.
            unsafe { self.device.device.CreateBuffer(&desc, None, Some(&mut buffer))? };
            self.hud.vertex_buffer = buffer;
        }
        let Some(buffer) = &self.hud.vertex_buffer else {
            return Ok(());
        };
        // SAFETY: the buffer is DYNAMIC with CPU write access.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.device
                .context
                .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                std::ptr::copy_nonoverlapping(
                    vertices.as_ptr() as *const u8,
                    mapped.pData as *mut u8,
                    needed as usize,
                );
            }
            self.device.context.Unmap(buffer, 0);
        }
        Ok(())
    }

    /// Upload the overlay index buffer.
    fn upload_overlay_indices(&mut self, indices: &[u32]) -> windows::core::Result<()> {
        let needed = std::mem::size_of_val(indices).max(1) as u32;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: needed,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: mask(D3D11_BIND_INDEX_BUFFER.0),
            CPUAccessFlags: mask(D3D11_CPU_ACCESS_WRITE.0),
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let must_recreate = match &self.hud.index_buffer {
            None => true,
            Some(buffer) => {
                let mut existing = D3D11_BUFFER_DESC::default();
                // SAFETY: the out slot is a live local.
                unsafe { buffer.GetDesc(&mut existing) };
                existing.ByteWidth < needed
            }
        };
        if must_recreate {
            let mut buffer = None;
            // SAFETY: the description is complete and the out slot is valid.
            unsafe { self.device.device.CreateBuffer(&desc, None, Some(&mut buffer))? };
            self.hud.index_buffer = buffer;
        }
        let Some(buffer) = &self.hud.index_buffer else {
            return Ok(());
        };
        // SAFETY: the buffer is DYNAMIC with CPU write access.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.device
                .context
                .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                std::ptr::copy_nonoverlapping(
                    indices.as_ptr() as *const u8,
                    mapped.pData as *mut u8,
                    needed as usize,
                );
            }
            self.device.context.Unmap(buffer, 0);
        }
        self.hud.index_count = indices.len() as u32;
        Ok(())
    }

    /// Write the overlay's screen matrix into its constant buffer.
    fn upload_hud_matrix(&mut self, matrix: [f32; 16]) -> windows::core::Result<()> {
        self.hud.matrix = matrix;
        let Some(buffer) = &self.hud.matrix_buffer else {
            return Ok(());
        };
        // SAFETY: the buffer is DYNAMIC with CPU write access.
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.device
                .context
                .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
            if !mapped.pData.is_null() {
                std::ptr::copy_nonoverlapping(
                    matrix.as_ptr() as *const u8,
                    mapped.pData as *mut u8,
                    HUD_MATRIX_SIZE,
                );
            }
            self.device.context.Unmap(buffer, 0);
        }
        Ok(())
    }

/// Present the finished frame, counting it in the stats.
    ///
    /// `max_fps` is the frame ceiling, or zero for none. See
    /// [`Device::present`] for why the wait lives here.
    pub fn present(&mut self, max_fps: f32) -> bool {
        self.stats.frames = self.stats.frames.wrapping_add(1);
        self.device.present(max_fps)
    }
}

/// Matrix mapping client pixels to clip space, with Y growing downwards.
///
/// `Mat4` multiplies row vectors, so the basis and the translation occupy the
/// columns the way `translation` does: x scales by `2/width`, y by `-2/height`
/// because clip Y is up while window Y is down, and the translation centres the
/// origin at the top-left corner.
pub fn screen_matrix(width: f32, height: f32) -> [f32; 16] {
    let width = width.max(1.0);
    let height = height.max(1.0);
    [
        2.0 / width,
        0.0,
        0.0,
        0.0, //
        0.0,
        -2.0 / height,
        0.0,
        0.0, //
        0.0,
        0.0,
        1.0,
        0.0, //
        -1.0,
        1.0,
        0.0,
        1.0,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{Mat4, Vec3};

/// The Rust `Globals` and the HLSL `cbuffer` are two halves of one contract.
    ///
    /// Nothing checks this at runtime, and a mismatch does not crash: the shader simply
    /// reads misaligned floats. When the sun was four bytes early every weather value was
    /// read from the wrong address, so the exposure the shader used was the level's
    /// elapsed time and the picture brightened the longer the level was left open, while
    /// the rain control did nothing at all.
    ///
    /// The offsets are therefore checked against the shader source itself, rather than
    /// against a list written out beside it - a list is just the same mistake with more
    /// steps.
    #[test]
    fn globals_matches_the_packed_constant_buffer() {
        use std::mem::{offset_of, size_of};

        let hlsl = crate::render::shader::cbuffer_field_offsets();
        let rust: Vec<(&str, usize)> = vec![
            ("viewProjection", offset_of!(Globals, view_projection)),
            ("eye", offset_of!(Globals, eye)),
            ("fogStart", offset_of!(Globals, fog_start)),
            ("fogEnd", offset_of!(Globals, fog_end)),
            ("lightLevel", offset_of!(Globals, light_level)),
            ("lightCount", offset_of!(Globals, light_count)),
            ("sunDirection", offset_of!(Globals, sun_direction)),
            ("rainAmount", offset_of!(Globals, rain_amount)),
            ("timeSeconds", offset_of!(Globals, time_seconds)),
            ("exposure", offset_of!(Globals, exposure)),
            ("showTextures", offset_of!(Globals, show_textures)),
            (
                "lightPositionRadius",
                offset_of!(Globals, light_position_radius),
            ),
            (
                "lightColorIntensity",
                offset_of!(Globals, light_color_intensity),
            ),
        ];

        for (name, expected) in &rust {
            let found = hlsl
                .iter()
                .find(|(field, _)| field == name)
                .unwrap_or_else(|| panic!("the shader no longer declares {name}"))
                .1;
            assert_eq!(found, *expected, "{name} is at the wrong offset");
        }
        assert_eq!(hlsl.len(), rust.len(), "the shader and the struct disagree");

        // And the sun buffer, which is the one that carries the map's `env_sun`. Same
        // treatment: it was written in a second place and then packed by hand, which is how
        // a shader ends up reading the ambient strength where it wanted the colour.
        let sun = crate::render::shader::cbuffer_offsets("cbuffer Sun");
        let rust_sun: Vec<(&str, usize)> = vec![
            ("sunColorIntensity", offset_of!(SunGlobals, color_intensity)),
            ("ambientSky", offset_of!(SunGlobals, ambient_sky)),
            ("ambientGround", offset_of!(SunGlobals, ambient_ground)),
            ("ambientHorizon", offset_of!(SunGlobals, ambient_horizon)),
        ];
        for (name, expected) in &rust_sun {
            let found = sun
                .iter()
                .find(|(field, _)| field == name)
                .unwrap_or_else(|| panic!("the shader no longer declares {name}"))
                .1;
            assert_eq!(found, *expected, "{name} is at the wrong offset");
        }
        assert_eq!(size_of::<SunGlobals>(), SunGlobals::SIZE);

        // And the shadow buffer, read by two stages at two different slots. The
        // offsets are checked against the pixel shader's declaration and the
        // vertex shader's is compared in `shader.rs`; here the Rust struct is
        // what matters, since a matrix misalignment would shade from a projection
        // the shadow pass never used.
        let shadow_layout = crate::render::shader::cbuffer_offsets_in(
            crate::render::shader::SHADOW_VERTEX_SHADER,
            "cbuffer ShadowGlobals",
        );
        let rust_shadow: Vec<(&str, usize)> = vec![
            ("sunMatrix", offset_of!(ShadowGlobals, matrix)),
            ("shadowParams", offset_of!(ShadowGlobals, params)),
        ];
        for (name, expected) in &rust_shadow {
            let found = shadow_layout
                .iter()
                .find(|(field, _)| field == name)
                .unwrap_or_else(|| panic!("the shadow shader no longer declares {name}"))
                .1;
            assert_eq!(found, *expected, "{name} is at the wrong offset");
        }
        assert_eq!(size_of::<ShadowGlobals>(), ShadowGlobals::SIZE);
        assert_eq!(ShadowGlobals::SIZE, 80, "four matrix rows plus one of params");
        // The bias the shader widens for slope is written in normalised depth
        // units; a value outside 0..1 would mean the constants disagree about
        // where the depth window ends.
        let bias = ShadowGlobals::from_projection(&Mat4::IDENTITY).params[0];
        assert!(bias > 0.0 && bias < 0.01, "bias looks wrong: {bias}");

        assert_eq!(offset_of!(Globals, view_projection), 0);
        assert_eq!(offset_of!(Globals, eye), 64);
        // The sun cannot share a row with the scalar before it: one float is left and a
        // float3 needs three, so it starts a row of its own at 96.
        assert_eq!(offset_of!(Globals, sun_direction), 96);
        assert_eq!(offset_of!(Globals, exposure), 116);
        assert_eq!(
            offset_of!(Globals, light_position_radius),
            128,
            "the light arrays have to start on a row boundary"
        );
        assert_eq!(
            offset_of!(Globals, light_color_intensity),
            128 + size_of::<[f32; 4]>() * crate::render::light::MAX_LIGHTS
        );
        assert_eq!(size_of::<Globals>(), GLOBALS_SIZE);
        assert_eq!(GLOBALS_SIZE, 128 + crate::render::light::MAX_LIGHTS * 32);
    }

    #[test]
    fn the_light_count_reaches_the_shader_from_the_light_set() {
        let camera = Camera {
            eye: Vec3::ZERO,
            ..Camera::default()
        };
        let lights = LightSet::from_lights(&[
            Light::new(Vec3::new(1.0, 2.0, 3.0), 128.0),
            Light::new(Vec3::new(4.0, 5.0, 6.0), 128.0),
        ]);
        let globals = Globals::from_camera(&camera, 1.0, &lights);
        assert_eq!(globals.light_count, 2.0, "the loop count must be uploaded");
        assert_eq!(globals.light_position_radius[0], [1.0, 2.0, 3.0, 128.0]);
        assert_eq!(globals.light_position_radius[1][0], 4.0);
    }

    #[test]
    fn no_lights_leaves_the_count_at_zero() {
        let globals = Globals::from_camera(&Camera::default(), 1.0, &LightSet::empty());
        assert_eq!(globals.light_count, 0.0);
    }

    /// Top-left of the client area should land at clip (-1, +1).
    #[test]
    fn screen_matrix_maps_the_top_left_corner() {
        let m = Mat4(screen_matrix(800.0, 600.0));
        let seen = m.transform_point(Vec3::ZERO);
        assert!((seen.x + 1.0).abs() < 1e-4, "x was {}", seen.x);
        assert!((seen.y - 1.0).abs() < 1e-4, "y was {}", seen.y);
    }

    #[test]
    fn screen_matrix_maps_the_bottom_right_corner() {
        let m = Mat4(screen_matrix(800.0, 600.0));
        let seen = m.transform_point(Vec3::new(800.0, 600.0, 0.0));
        assert!((seen.x - 1.0).abs() < 1e-4, "x was {}", seen.x);
        assert!((seen.y + 1.0).abs() < 1e-4, "y was {}", seen.y);
    }

    #[test]
    fn screen_matrix_centre_is_the_middle_of_clip_space() {
        let m = Mat4(screen_matrix(800.0, 600.0));
        let seen = m.transform_point(Vec3::new(400.0, 300.0, 0.0));
        assert!(seen.x.abs() < 1e-4 && seen.y.abs() < 1e-4, "{seen:?}");
    }

    #[test]
    fn screen_matrix_y_grows_downwards() {
        // Screen Y grows down but clip Y grows up, so a lower point must have the
        // smaller clip Y; a HUD drawn with this matrix is not upside down.
        let m = Mat4(screen_matrix(800.0, 600.0));
        let top = m.transform_point(Vec3::new(0.0, 0.0, 0.0));
        let bottom = m.transform_point(Vec3::new(0.0, 600.0, 0.0));
        assert!(top.y > bottom.y);
    }

    #[test]
    fn a_degenerate_client_size_still_produces_a_finite_matrix() {
        let m = Mat4(screen_matrix(0.0, 0.0));
        assert!(m.0.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn a_maps_own_sky_colours_the_clear_colour() {
        // The bug this exists for: every map was cleared to the same blue, so a level with
        // a cold `light_environment` looked like a level with a warm one until you found a
        // wall to see the bounce off.
        let default = crate::physics::map::SunSettings::default();
        let plain = sky_colour(1.6, 0.0, default);

        let mut cold = default;
        cold.ambient = Vec3::new(0.35, 0.50, 0.95);
        cold.ambient_intensity = 1.0;
        let cold_sky = sky_colour(1.6, 0.0, cold);
        assert!(
            cold_sky[2] > cold_sky[0],
            "a blue sky should stay blue after the tone curve: {cold_sky:?}"
        );
        assert!(
            (cold_sky[2] - plain[2]).abs() > 0.01,
            "the map's ambient should be able to move the sky: {cold_sky:?} vs {plain:?}"
        );

        let mut dim = default;
        dim.ambient_intensity = 0.25;
        let dim_sky = sky_colour(1.6, 0.0, dim);
        let brightness = |c: [f32; 4]| c[0] + c[1] + c[2];
        assert!(
            brightness(dim_sky) < brightness(plain),
            "a dimmer ambient should give a dimmer sky"
        );
        assert!(dim_sky.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn a_frame_limit_of_zero_means_no_wait_at_all() {
        // Somebody measuring the engine's true speed asks for this, so it has to be an
        // answer rather than being silently replaced by the default.
        let mut limiter = FrameLimiter::new();
        for _ in 0..64 {
            assert_eq!(limiter.budget(0.0), std::time::Duration::ZERO);
        }
        assert_eq!(limiter.budget(-5.0), std::time::Duration::ZERO);
        assert_eq!(
            limiter.budget(f32::NAN),
            std::time::Duration::ZERO,
            "a broken cvar should not turn into an unlimited sleep"
        );
    }

    #[test]
    fn a_frame_limit_schedules_relative_to_the_frame_due_not_to_the_call() {
        // The wait is the distance from now to the frame's due time, which shrinks as
        // the frame is drawn. Read from a limiter whose schedule is known rather than
        // timed: a sleeping test would only prove the machine was slow.
        let mut limiter = FrameLimiter::new();
        let interval = std::time::Duration::from_secs_f32(0.01);
        let due = std::time::Instant::now() + interval;
        // A schedule in the future means the next wait is what is left of that gap.
        limiter.next = Some(due);
        let wait = limiter.budget(100.0);
        assert!(
            wait <= interval,
            "waited {wait:?} with a {interval:?} gap left"
        );
        // The frame after this one is one interval on from the same due time, so two
        // asks a microsecond apart still come from one budget rather than stacking.
        let second = limiter.budget(100.0);
        assert!(
            second >= wait || second.is_zero(),
            "the second ask ({second:?}) should be the same budget seen a moment later"
        );
    }

    #[test]
    fn a_frame_limit_paces_a_loop_that_draws_faster_than_the_ceiling() {
        // The whole point, measured end to end: a loop drawing nothing at all must not
        // manage more frames than the limit allows.
        let ceiling = 120.0f32;
        let frames = 24u32;
        let mut limiter = FrameLimiter::new();
        let started = std::time::Instant::now();
        for _ in 0..frames {
            let wait = limiter.budget(ceiling);
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        let measured = frames as f32 / started.elapsed().as_secs_f32();
        assert!(
            measured <= ceiling * 1.15,
            "an empty loop managed {measured:.0} fps against a {ceiling} ceiling"
        );
    }

    #[test]
    fn a_frame_limit_holds_its_rate_over_many_frames() {
        // The property the cvar exists for: the loop must not present faster than the
        // ceiling. Measured rather than asserted from the arithmetic, because the
        // arithmetic is the easy half.
        let target = 200.0f32;
        let frames = 40u32;
        let mut limiter = FrameLimiter::new();
        let started = std::time::Instant::now();
        for _ in 0..frames {
            let wait = limiter.budget(target);
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        let elapsed = started.elapsed().as_secs_f32();
        let allowed = frames as f32 / target;
        assert!(
            elapsed >= allowed * 0.8,
            "{frames} frames at {target} fps took {elapsed:.3}s, which is faster than \
             the {allowed:.3}s the limit allows"
        );
    }

    #[test]
    fn a_late_frame_resets_the_schedule_instead_of_bursting() {
        let mut limiter = FrameLimiter::new();
        let _ = limiter.budget(100.0);
        // Simulate a long stall by taking the whole budget and then some before asking
        // again: catching up would mean presenting a burst, which is the load this
        // exists to prevent.
        std::thread::sleep(std::time::Duration::from_millis(60));
        let after_stall = limiter.budget(100.0);
        assert!(
            after_stall <= std::time::Duration::from_secs_f32(0.01),
            "after a 60ms stall it waited {after_stall:?}, which would add a burst"
        );
    }

    #[test]
    fn removing_the_limit_and_putting_it_back_does_not_accrue_a_debt() {
        let mut limiter = FrameLimiter::new();
        let _ = limiter.budget(100.0);
        // Uncapped for a while, which is what the console edit does.
        for _ in 0..100 {
            let _ = limiter.budget(0.0);
        }
        // Turning it back on must start from now, not try to make up the uncapped time
        // by sleeping through it.
        let back_on = limiter.budget(100.0);
        assert!(
            back_on <= std::time::Duration::from_secs_f32(0.02),
            "it slept {back_on:?} to catch up on time that was never owed"
        );
    }

    #[test]
    fn rain_washes_the_sky_towards_grey_whatever_the_map_asked_for() {
        // A map's sky colour is the clear-weather sky. In rain the sky is cloud, and a
        // level that kept its own colour under the rain looked lit from the wrong side of
        // the weather.
        let hot = crate::physics::map::SunSettings {
            ambient: Vec3::new(1.0, 0.2, 0.2),
            ambient_intensity: 1.5,
            ..crate::physics::map::SunSettings::default()
        };
        let clear = sky_colour(1.6, 0.0, hot);
        let wet = sky_colour(1.6, 1.0, hot);
        let spread = |c: [f32; 4]| (c[0] - c[2]).abs();
        assert!(
            spread(wet) < spread(clear),
            "rain should desaturate the sky: {wet:?} vs {clear:?}"
        );
        assert!(wet.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn a_sun_with_a_zero_direction_does_not_produce_a_nan() {
        // The shader negates and normalises this, and a zero vector there is a NaN that
        // turns the whole screen black. Handled in `apply_weather`, checked here.
        let weather = Weather {
            sun: crate::physics::map::SunSettings {
                direction: Vec3::ZERO,
                ..crate::physics::map::SunSettings::default()
            },
            ..Weather::default()
        };
        let mut globals = Globals::from_camera(&Camera::default(), 1.0, &LightSet::empty());
        globals.apply_weather(weather);
        assert!(
            globals.sun_direction.iter().all(|v| v.is_finite()),
            "{:?}",
            globals.sun_direction
        );
        assert!(
            (globals.sun_direction[0].abs() + globals.sun_direction[1].abs()
                + globals.sun_direction[2].abs()
                - 1.0)
                .abs()
                < 1e-4,
            "and it should still be a unit vector: {:?}",
            globals.sun_direction
        );
        // A broken map falls back to straight down rather than straight up, so it is lit
        // from above instead of from its own floor.
        assert!(
            globals.sun_direction[2] < 0.0,
            "the fallback should travel downwards: {:?}",
            globals.sun_direction
        );
    }

    /// Where the sun is, as the shader sees it: the negated travel direction.
    fn shader_sun(weather: Weather) -> Vec3 {
        let mut globals = Globals::from_camera(&Camera::default(), 1.0, &LightSet::empty());
        globals.apply_weather(weather);
        Vec3::from(globals.sun_direction) * -1.0
    }

    #[test]
    fn a_floor_is_lit_by_the_default_sun_and_a_ceiling_is_not() {
        // The property that actually matters, and the one the sign got wrong. `sunDirection`
        // is where the light travels; the shader faces `-sunDirection`, which is the way
        // to the sun. With the default pointing up, every surface with an upward normal
        // was the unlit one - floors dark, ceilings bright, which is exactly backwards.
        let towards = shader_sun(Weather::default());
        let floor_normal = Vec3::new(0.0, 0.0, 1.0);
        let ceiling_normal = Vec3::new(0.0, 0.0, -1.0);
        assert!(
            towards.dot(floor_normal) > 0.0,
            "the default sun should be above a floor: dot = {}",
            towards.dot(floor_normal)
        );
        assert!(
            towards.dot(ceiling_normal) < 0.0,
            "and below a ceiling: dot = {}",
            towards.dot(ceiling_normal)
        );
    }

    #[test]
    fn an_env_sun_overhead_lights_the_floor_the_same_way() {
        // The map's own sun has to agree with the engine default about the sign, or a map
        // that specifies its sun looks worse lit than one that does not.
        let overhead = Weather {
            sun: crate::physics::map::SunSettings {
                direction: Vec3::new(0.0, 0.0, -1.0),
                ..crate::physics::map::SunSettings::default()
            },
            ..Weather::default()
        };
        let towards = shader_sun(overhead);
        assert!(
            towards.dot(Vec3::new(0.0, 0.0, 1.0)) > 0.99,
            "a sun straight overhead should face straight up: {towards:?}"
        );
    }

    #[test]
    fn globals_are_unlit_until_the_weather_has_been_applied() {
        // `Globals::default` is what a buffer holds before anything is drawn with it, so
        // its sun has to already point downwards rather than waiting to be overwritten.
        assert!(
            Globals::default().sun_direction[2] < 0.0,
            "the default globals should light downwards, got {:?}",
            Globals::default().sun_direction
        );
    }

}







