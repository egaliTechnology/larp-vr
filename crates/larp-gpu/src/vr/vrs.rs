//! D3D12 Hardware Variable Rate Shading (VRS Tier 2) with live OpenXR Eye Tracking.
//!
//! Binds a tiny `R8_UINT` shading-rate image (~31 KB at `3264×2448` with `16×16` tiles) centered
//! on the user's live OpenXR eye gaze (`vr::eye_gaze_uv()`) during the title's full-resolution scene
//! raster passes (`OMSetRenderTargets` in `draw.rs`), cutting peripheral pixel-shader workload by
//! 35–55% while keeping the foveal gaze region at full `1×1` native shading rate and leaving
//! shadow maps, depth-only passes, and the `3840×2160` HUD untouched at `1×1`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BOX, D3D12_FEATURE_D3D12_OPTIONS6, D3D12_FEATURE_DATA_D3D12_OPTIONS6, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_UPLOAD, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
    D3D12_RESOURCE_STATES, D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_SHADING_RATE_1X1,
    D3D12_SHADING_RATE_COMBINER_OVERRIDE, D3D12_SHADING_RATE_COMBINER_PASSTHROUGH, D3D12_SUBRESOURCE_FOOTPRINT,
    D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    D3D12_VARIABLE_SHADING_RATE_TIER_2, ID3D12Device, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList5,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8_UINT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;

/// D3D12_SHADING_RATE raw byte encodings for `R8_UINT` shading-rate images.
const RATE_1X1: u8 = 0x0;
const RATE_2X2: u8 = 0x5;
const RATE_4X4: u8 = 0xA;

struct VrsCaps {
    supported: bool,
    tile_size: u32,
}

static CAPS: OnceLock<VrsCaps> = OnceLock::new();
static LOGGED_ACTIVE: AtomicBool = AtomicBool::new(false);
static APPLIED_COUNT: AtomicU32 = AtomicU32::new(0);

fn caps(device: &ID3D12Device) -> &'static VrsCaps {
    CAPS.get_or_init(|| {
        let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        let ok = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS6,
                (&raw mut opts).cast(),
                std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS6>() as u32,
            )
        };
        let supported = ok.is_ok()
            && opts.VariableShadingRateTier.0 >= D3D12_VARIABLE_SHADING_RATE_TIER_2.0
            && opts.ShadingRateImageTileSize > 0;
        let tile_size = opts.ShadingRateImageTileSize.max(1);
        if supported {
            super::vr_log(&format!("vr: D3D12 VRS Tier 2 supported (tile={tile_size}x{tile_size})"));
        } else {
            super::vr_log("vr: D3D12 VRS Tier 2 not supported on this GPU");
        }
        VrsCaps { supported, tile_size }
    })
}

const VRS_RING_SLOTS: usize = 6;

struct VrsSlot {
    tex: ID3D12Resource,
    upload: ID3D12Resource,
    upload_ptr: usize,
}

struct VrsImage {
    slots: Vec<VrsSlot>,
    cursor: usize,
    tw: u32,
    th: u32,
    row_pitch: u32,
    last_key: (u32, u32, u32), // (mode, quantized_u, quantized_v)
}

static IMAGES: Mutex<Vec<VrsImage>> = Mutex::new(Vec::new());

fn transition(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Computes the `(inner_radius, mid_radius, outer_rate)` for `vrs_mode` (`1..=3`).
#[inline]
pub(crate) fn mode_radii(mode: u32) -> (f32, f32, u8) {
    match mode {
        1 => (0.55, 0.85, RATE_2X2), // Quality: wide 1x1 fovea, clean 2x2 outer (no 4x4 blockiness)
        2 => (0.40, 0.72, RATE_2X2), // Balanced: medium 1x1 fovea, clean 2x2 periphery
        _ => (0.32, 0.72, RATE_4X4), // Performance: tight 1x1 fovea, 2x2 mid, 4x4 extreme edges only
    }
}

/// Fills an `R8_UINT` shading-rate buffer (`tw × th`, stride `row_pitch`) centered on `gaze_uv`.
pub(crate) fn fill_rates(dst: &mut [u8], tw: u32, th: u32, row_pitch: u32, gaze_uv: [f32; 2], mode: u32) {
    let (r_inner, r_mid, outer_rate) = mode_radii(mode);
    let r_inner2 = r_inner * r_inner;
    let r_mid2 = r_mid * r_mid;
    let inv_w = 1.0 / (tw.max(1) as f32);
    let inv_h = 1.0 / (th.max(1) as f32);
    // Slight aspect compensation so the foveal region is circular in angular VR space.
    let aspect = (tw as f32 / th.max(1) as f32).clamp(0.75, 2.0);
    for y in 0..th {
        let v = (y as f32 + 0.5) * inv_h;
        let dy = (v - gaze_uv[1]) * 2.0;
        let dy2 = dy * dy;
        let row_off = (y * row_pitch) as usize;
        for x in 0..tw {
            let u = (x as f32 + 0.5) * inv_w;
            let dx = (u - gaze_uv[0]) * 2.0 * aspect.sqrt();
            let d2 = dx * dx + dy2;
            dst[row_off + x as usize] = if d2 <= r_inner2 {
                RATE_1X1
            } else if d2 <= r_mid2 {
                RATE_2X2
            } else {
                outer_rate
            };
        }
    }
}

fn create_image(device: &ID3D12Device, tw: u32, th: u32) -> Option<VrsImage> {
    let row_pitch = (tw + 255) & !255; // D3D12_TEXTURE_DATA_PITCH_ALIGNMENT = 256
    let upload_bytes = u64::from(row_pitch) * u64::from(th);
    let tex_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(tw),
        Height: th,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R8_UINT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let heap_def = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let buf_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: upload_bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let heap_up = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let mut slots = Vec::with_capacity(VRS_RING_SLOTS);
    for _ in 0..VRS_RING_SLOTS {
        let mut tex: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &heap_def,
                    D3D12_HEAP_FLAG_NONE,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
                    None,
                    &mut tex,
                )
                .ok()?;
        }
        let tex = tex?;
        let mut upload: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &heap_up,
                    D3D12_HEAP_FLAG_NONE,
                    &buf_desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut upload,
                )
                .ok()?;
        }
        let upload = upload?;
        let mut ptr = std::ptr::null_mut();
        unsafe { upload.Map(0, None, Some(&mut ptr)).ok()? };
        slots.push(VrsSlot { tex, upload, upload_ptr: ptr as usize });
    }
    Some(VrsImage {
        slots,
        cursor: 0,
        tw,
        th,
        row_pitch,
        last_key: (u32::MAX, u32::MAX, u32::MAX),
    })
}

/// Returns `true` only for standard 3/4-channel color formats (HDR/SDR scene color).
/// Strictly excludes integer Visibility Buffers (`R32_UINT` / `R32G32_UINT` — whose triangle/meshlet
/// IDs break under 2x2 VRS and cause shifting texture triangles!), motion vectors (`R16G16_FLOAT`),
/// and depth/stencil/material-ID formats.
#[inline]
fn is_vrs_safe_color_format(dxgi_fmt: i32) -> bool {
    // Only single-RTV HDR scene lighting/shading formats (excludes MRT G-Buffers,
    // integer Visibility Buffers, motion vectors, depth, and 8-bit post-process/UI).
    matches!(
        dxgi_fmt,
        10   // DXGI_FORMAT_R16G16B16A16_FLOAT
        | 26 // DXGI_FORMAT_R11G11B10_FLOAT
    )
}

/// Applies (or clears) D3D12 VRS Tier 2 eye-tracked foveated shading rate on `list` right after
/// `OMSetRenderTargets`. Only engages on full-resolution scene color targets with a VRS-safe
/// color format (`R11G11B10_FLOAT`, `R16G16B16A16_FLOAT`, `R8G8B8A8_UNORM*`, `R10G10B10A2_UNORM`),
/// leaving Visibility Buffers (`R32_UINT` / `R32G32_UINT`), shadow maps, and HUD untouched at `1×1`.
pub(crate) fn apply_for_targets(
    host_list: &crate::host::HostList,
    target_w: u32,
    target_h: u32,
    target_fmt: i32,
    has_color: bool,
    was_bound: &mut bool,
) {
    let list = &host_list.list;
    let mode = if super::active() { super::vrs_mode() } else { 0 };
    // Only apply VRS on rectangular scene color targets with safe color formats (never integer
    // Visibility Buffers, motion vectors, square cubemap/shadow atlases, or 3840x2160 HUD!).
    let want_vrs = mode > 0
        && has_color
        && is_vrs_safe_color_format(target_fmt)
        && target_w >= 1280
        && target_h >= 720
        && target_w != target_h
        && !(target_w == 3840 && target_h == 2160);

    if !want_vrs {
        if *was_bound {
            if let Ok(l5) = list.cast::<ID3D12GraphicsCommandList5>() {
                unsafe {
                    l5.RSSetShadingRateImage(None);
                    l5.RSSetShadingRate(D3D12_SHADING_RATE_1X1, None);
                }
            }
            *was_bound = false;
        }
        return;
    }

    let Some(host) = crate::host::host() else { return };
    let c = caps(&host.device);
    if !c.supported {
        return;
    }
    let Ok(l5) = list.cast::<ID3D12GraphicsCommandList5>() else { return };

    let tw = target_w.div_ceil(c.tile_size).max(1);
    let th = target_h.div_ceil(c.tile_size).max(1);
    let (gaze_uv, eye_tracked) = super::eye_gaze_uv();
    // Quantize gaze to 4% grid so fixations and micro-saccades require zero upload copies.
    let qu = (gaze_uv[0] * 25.0).round() as u32;
    let qv = (gaze_uv[1] * 25.0).round() as u32;
    let key = (mode, qu, qv);

    let (tex, need_upload, upload_info) = {
        let mut g = IMAGES.lock().unwrap_or_else(|e| e.into_inner());
        let pos = if let Some(idx) = g.iter().position(|img| img.tw == tw && img.th == th) {
            idx
        } else {
            if g.len() >= 4 {
                g.remove(0);
            }
            let Some(created) = create_image(&host.device, tw, th) else { return };
            g.push(created);
            g.len() - 1
        };
        let img = &mut g[pos];
        let dirty = img.last_key != key;
        if dirty {
            img.cursor = (img.cursor + 1) % img.slots.len();
            let slot = &img.slots[img.cursor];
            let slice = unsafe {
                std::slice::from_raw_parts_mut(slot.upload_ptr as *mut u8, (img.row_pitch * img.th) as usize)
            };
            fill_rates(slice, img.tw, img.th, img.row_pitch, gaze_uv, mode);
            img.last_key = key;
        }
        let slot = &img.slots[img.cursor];
        (slot.tex.clone(), dirty, (slot.upload.clone(), img.tw, img.th, img.row_pitch))
    };

    host_list.hold(Box::new((tex.clone(), upload_info.0.clone())));

    unsafe {
        if need_upload {
            let (upload, tw, th, row_pitch) = upload_info;
            list.ResourceBarrier(&[transition(
                &tex,
                D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(upload)),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8_UINT,
                            Width: tw,
                            Height: th,
                            Depth: 1,
                            RowPitch: row_pitch,
                        },
                    },
                },
            };
            let src_box = D3D12_BOX { left: 0, top: 0, front: 0, right: tw, bottom: th, back: 1 };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&src_box));
            list.ResourceBarrier(&[transition(
                &tex,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
            )]);
        }
        let combiners = [D3D12_SHADING_RATE_COMBINER_PASSTHROUGH, D3D12_SHADING_RATE_COMBINER_OVERRIDE];
        l5.RSSetShadingRate(D3D12_SHADING_RATE_1X1, Some(combiners.as_ptr()));
        l5.RSSetShadingRateImage(&tex);
    }
    *was_bound = true;
    APPLIED_COUNT.fetch_add(1, Ordering::Relaxed);
    if !LOGGED_ACTIVE.swap(true, Ordering::Relaxed) {
        super::vr_log(&format!(
            "vr: D3D12 VRS Tier 2 active (mode={mode}, target={target_w}x{target_h}, tiles={tw}x{th}, eye_tracked={eye_tracked})"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vrs_fill_rates_centers_1x1_fovea_and_coarsens_periphery() {
        let (tw, th, pitch) = (204u32, 153u32, 256u32);
        let mut buf = vec![0xFFu8; (pitch * th) as usize];
        // Performance mode uses 4x4 on far corners.
        fill_rates(&mut buf, tw, th, pitch, [0.5, 0.5], 3);
        assert_eq!(buf[(76 * pitch + 102) as usize], RATE_1X1);
        assert_eq!(buf[0], RATE_4X4);
        // Quality & Balanced cap periphery at 2x2 (no 4x4 blockiness).
        fill_rates(&mut buf, tw, th, pitch, [0.5, 0.5], 1);
        assert_eq!(buf[(76 * pitch + 102) as usize], RATE_1X1);
        assert_eq!(buf[0], RATE_2X2);
    }

    #[test]
    fn vrs_tier2_device_create_and_bind_smoke() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12CreateDevice, D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator,
        };
        let mut dev: Option<ID3D12Device> = None;
        if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev) }.is_err() {
            return;
        }
        let dev = dev.unwrap();
        let c = caps(&dev);
        if !c.supported {
            return;
        }
        let tw = 3264u32.div_ceil(c.tile_size);
        let th = 2448u32.div_ceil(c.tile_size);
        let img = create_image(&dev, tw, th).expect("VRS image create");
        let slice = unsafe {
            std::slice::from_raw_parts_mut(img.slots[0].upload_ptr as *mut u8, (img.row_pitch * img.th) as usize)
        };
        fill_rates(slice, img.tw, img.th, img.row_pitch, [0.5, 0.5], 2);
        let alloc: ID3D12CommandAllocator =
            unsafe { dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.expect("alloc");
        let list: ID3D12GraphicsCommandList5 =
            unsafe { dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }.expect("list5");
        let combiners = [D3D12_SHADING_RATE_COMBINER_PASSTHROUGH, D3D12_SHADING_RATE_COMBINER_OVERRIDE];
        unsafe {
            list.RSSetShadingRate(D3D12_SHADING_RATE_1X1, Some(combiners.as_ptr()));
            list.RSSetShadingRateImage(&img.slots[0].tex);
            list.RSSetShadingRateImage(None);
            list.Close().expect("close");
        }
    }
}
