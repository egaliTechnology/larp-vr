//! D3D12 compute pipeline for VIVR's 3-phase depth-based stereo warp (`vrstereo.hlsl`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

const SOURCE: &str = include_str!("vrstereo.hlsl");

const CONSTANTS: u32 = 55;
const SRVS: u32 = 5;
const UAVS: u32 = 4;
const TABLE: u32 = SRVS + UAVS;
const TABLES: u32 = 32;

pub(crate) const F_HDR: u32 = 1 << 0;
pub(crate) const F_HOLE_MIRROR: u32 = 1 << 1;
pub(crate) const F_CATMULL_ROM: u32 = 1 << 2;
pub(crate) const F_DEPTH_INVERTED: u32 = 1 << 3;
#[allow(dead_code)]
pub(crate) const F_HAS_UI: u32 = 1 << 4;
pub(crate) const F_EDGE_GUIDE: u32 = 1 << 5;
pub(crate) const F_FLAT: u32 = 1 << 6;
pub(crate) const F_OUT_LINEAR: u32 = 1 << 7;
pub(crate) const F_AER: u32 = 1 << 8;
pub(crate) const F_RETICLE: u32 = 1 << 9;
pub(crate) const F_HIDE_UI_CENTER: u32 = 1 << 10;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct StereoConstants {
    pub src_w: u32,
    pub src_h: u32,
    pub rw: u32,
    pub rh: u32,
    pub eye_w: u32,
    pub eye_h: u32,
    pub sx: f32,
    pub sy: f32,
    pub near_z: f32,
    pub k: f32,
    pub cap: f32,
    pub tw: f32,
    pub th: f32,
    pub out_l: f32,
    pub in_l: f32,
    pub top_l: f32,
    pub bot_l: f32,
    pub in_r: f32,
    pub out_r: f32,
    pub top_r: f32,
    pub bot_r: f32,
    pub rot: [f32; 9],
    pub sharp: f32,
    pub white_nits: f32,
    pub gamma_lift: f32,
    pub edge_fade: f32,
    pub roll_rad: f32,
    /// Horizontal tangent (`+right`) of the decoupled VR controller aiming reticle (`F_RETICLE`).
    pub reticle_tx: f32,
    pub flags: u32,
    pub tag_hi: u32,
    pub far_z: f32,
    pub conv_px: f32,
    /// PureDark-style 72/90Hz extrapolative ASW translation (metres, camera-local +X right, +Y up, +Z forward)
    /// for Left eye (`asw_l`) and Right eye (`asw_r`).
    pub asw_l: [f32; 3],
    pub asw_stale_eye: u32,
    pub asw_r: [f32; 3],
    /// Relative quaternion `q_conj(q_r_no_roll) * q_l_no_roll` (`[x, y, z, w]`) so Right eye in AER
    /// also performs exact 3-axis 72/90Hz in-shader TimeWarp directly to `head_q`.
    pub asw_qr: [f32; 4],
    /// Vertical tangent (`+up`) of the decoupled VR controller aiming reticle (`F_RETICLE`).
    pub reticle_ty: f32,
    /// Independent horizontal & vertical half-FOV clamp tangents (`<= tw`, `<= th`) for distortion-free FOV reduction.
    pub clamp_tw: f32,
    pub clamp_th: f32,
    /// HUD/UI scale toward FOV center (`0.45..=1.0`, default `0.68` in VR gameplay).
    pub ui_scale: f32,
}
const _: () = assert!(size_of::<StereoConstants>() == CONSTANTS as usize * 4);

struct Shared {
    root: ID3D12RootSignature,
    pso_splat: ID3D12PipelineState,
    pso_warp: ID3D12PipelineState,
    pso_clear: ID3D12PipelineState,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, UAVS, SRVS),
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let (root, views) = unsafe {
            let mut blob = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("vr stereo root signature serialize failed: {e}"))?;
            let blob = blob.ok_or_else(|| "vr stereo root signature blob empty".to_string())?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("vr stereo CreateRootSignature failed: {e}"))?;
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: TABLES * TABLE,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("vr stereo CreateDescriptorHeap failed: {e}"))?;
            (root, heap)
        };

        let make_pso = |entry: windows::core::PCSTR, label: &str| -> Result<ID3D12PipelineState, String> {
            let bc = crate::host::compile(SOURCE, entry, windows::core::s!("cs_5_1"))
                .map_err(|e| format!("vr stereo shader {label} compile failed: {e}"))?;
            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bc.as_ptr().cast(), BytecodeLength: bc.len() },
                ..Default::default()
            };
            let res = unsafe { device.CreateComputePipelineState(&pso_desc) };
            std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature);
            res.map_err(|e| format!("vr stereo PSO {label} failed: {e}"))
        };

        let pso_splat = make_pso(windows::core::s!("CS_Splat"), "CS_Splat")?;
        let pso_warp = make_pso(windows::core::s!("CS_Warp"), "CS_Warp")?;
        let pso_clear = make_pso(windows::core::s!("CS_Clear"), "CS_Clear")?;

        let (cpu, gpu, step) = unsafe {
            (
                views.GetCPUDescriptorHandleForHeapStart().ptr,
                views.GetGPUDescriptorHandleForHeapStart().ptr,
                device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        Ok(Self { root, pso_splat, pso_warp, pso_clear, views, cpu, gpu, step, next: AtomicU32::new(0) })
    }

    fn alloc_table(&self) -> (usize, u64) {
        let idx = self.next.fetch_add(1, Relaxed) % TABLES;
        let off = idx as usize * TABLE as usize * self.step as usize;
        (self.cpu + off, self.gpu + off as u64)
    }
}

/// Depth SRV format compatible with a depth texture's underlying format.
fn depth_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => {
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        }
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => {
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS
        }
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
        other => other,
    }
}

/// Color SRV format (converting typeless to UNORM where needed).
fn color_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        other => other,
    }
}

/// Per-session GPU working resources for stereo warping (`dmap`, `land`, optional staging eye UAVs).
pub(crate) struct StereoResources {
    pub eye_w: u32,
    pub eye_h: u32,
    pub rw: u32,
    pub rh: u32,
    dmap: ID3D12Resource,
    land: ID3D12Resource,
    land_elems: u32,
    dummy_tex: ID3D12Resource,
    /// Staging UAV eye textures used when OpenXR swapchain images are not UAV-capable.
    staging_eyes: Option<[ID3D12Resource; 2]>,
    tag: u16,
    needs_clear: bool,
}

unsafe impl Send for StereoResources {}

fn create_default_resource(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut out: Option<ID3D12Resource> = None;
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut out) }
        .map_err(|e| format!("vr stereo CreateCommittedResource failed: {e}"))?;
    out.ok_or_else(|| "vr stereo CreateCommittedResource returned None".to_string())
}

impl StereoResources {
    pub fn new(
        device: &ID3D12Device,
        eye_w: u32,
        eye_h: u32,
        rw: u32,
        rh: u32,
        need_staging: bool,
        eye_format: DXGI_FORMAT,
    ) -> Result<Self, String> {
        let dmap = create_default_resource(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: rw.max(1) as u64,
                Height: rh.max(1),
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        let land_elems = 2u32 * eye_w * eye_h;
        let land = create_default_resource(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: land_elems as u64 * 4,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        let dummy_tex = create_default_resource(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 1,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;

        let staging_eyes = if need_staging {
            let uav_fmt = match eye_format {
                DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
                DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
                other => other,
            };
            let make_eye = || {
                create_default_resource(
                    device,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: eye_w as u64,
                        Height: eye_h,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: uav_fmt,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )
            };
            Some([make_eye()?, make_eye()?])
        } else {
            None
        };

        Ok(Self {
            eye_w,
            eye_h,
            rw: rw.max(1),
            rh: rh.max(1),
            dmap,
            land,
            land_elems,
            dummy_tex,
            staging_eyes,
            tag: 1,
            needs_clear: true,
        })
    }

    /// Records the 3-phase VIVR stereo warp into `list`.
    /// `src_color` and `depth` (if `Some`) must be in `NON_PIXEL_SHADER_RESOURCE` state.
    /// `xr_eyes` are the OpenXR swapchain images (in `RENDER_TARGET` state from OpenXR acquire);
    /// on return they are transitioned back to `RENDER_TARGET` for OpenXR release.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        src_color: &ID3D12Resource,
        src_color_r: Option<&ID3D12Resource>,
        depth: Option<&ID3D12Resource>,
        ui_plane: Option<&ID3D12Resource>,
        xr_eyes: [&ID3D12Resource; 2],
        mut constants: StereoConstants,
    ) -> Result<(), String> {
        let sh = shared(device)?;

        // Advance 16-bit pair tag; clear `land` when wrapping back to 1.
        let tag = self.tag;
        self.tag = self.tag.wrapping_add(1);
        if self.tag == 0 {
            self.tag = 1;
            self.needs_clear = true;
        }
        constants.tag_hi = (tag as u32) << 16;

        let (cpu_base, gpu_base) = sh.alloc_table();
        let slot = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu_base + (i * sh.step) as usize };

        let src_desc = unsafe { src_color.GetDesc() };
        let src_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: color_srv_format(src_desc.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(src_color, Some(&src_srv), slot(0)) };

        let dep_res = depth.unwrap_or(&self.dummy_tex);
        let dep_desc = unsafe { dep_res.GetDesc() };
        let dep_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: if depth.is_some() { depth_srv_format(dep_desc.Format) } else { DXGI_FORMAT_R8G8B8A8_UNORM },
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(dep_res, Some(&dep_srv), slot(1)) };

        let ui_res = ui_plane.unwrap_or(&self.dummy_tex);
        let ui_desc = unsafe { ui_res.GetDesc() };
        let ui_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: color_srv_format(ui_desc.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(ui_res, Some(&ui_srv), slot(2)) };

        let dmap_srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(&self.dmap, Some(&dmap_srv_desc), slot(3)) };

        let src_r_res = src_color_r.unwrap_or(src_color);
        let src_r_desc = unsafe { src_r_res.GetDesc() };
        let src_r_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: color_srv_format(src_r_desc.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        unsafe { device.CreateShaderResourceView(src_r_res, Some(&src_r_srv), slot(4)) };

        let dmap_uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        unsafe { device.CreateUnorderedAccessView(&self.dmap, None, Some(&dmap_uav_desc), slot(5)) };

        let land_uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: self.land_elems,
                    StructureByteStride: 4,
                    ..Default::default()
                },
            },
        };
        unsafe { device.CreateUnorderedAccessView(&self.land, None, Some(&land_uav_desc), slot(6)) };

        let target_eyes: [&ID3D12Resource; 2] = match &self.staging_eyes {
            Some([l, r]) => [l, r],
            None => xr_eyes,
        };
        for (i, eye_res) in target_eyes.iter().enumerate() {
            let desc = unsafe { eye_res.GetDesc() };
            let uav_fmt = match desc.Format {
                DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
                other => other,
            };
            let eye_uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: uav_fmt,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            unsafe { device.CreateUnorderedAccessView(*eye_res, None, Some(&eye_uav_desc), slot(7 + i as u32)) };
        }

        // If writing directly into OpenXR swapchains, transition RENDER_TARGET -> UNORDERED_ACCESS.
        if self.staging_eyes.is_none() {
            unsafe {
                list.ResourceBarrier(&[
                    transition(xr_eyes[0], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                    transition(xr_eyes[1], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ]);
            }
        }

        let uav_barrier = || D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };

        unsafe {
            list.SetDescriptorHeaps(&[Some(sh.views.clone())]);
            list.SetComputeRootSignature(&sh.root);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, std::ptr::from_ref(&constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_base });

            // Phase 2: Clear `land` if needed.
            if self.needs_clear {
                self.needs_clear = false;
                list.SetPipelineState(&sh.pso_clear);
                list.Dispatch((2 * self.eye_w).div_ceil(8), self.eye_h.div_ceil(8), 1);
                let b = uav_barrier();
                list.ResourceBarrier(&[b]);
            }

            // Phase 0: Splat depth into `dmap` + `land` (skip in flat / True Stereo AER mode).
            if (constants.flags & (F_FLAT | F_AER)) == 0 && constants.k > 0.0 && depth.is_some() {
                list.SetPipelineState(&sh.pso_splat);
                list.Dispatch(constants.rw.div_ceil(8), constants.rh.div_ceil(8), 1);
                list.ResourceBarrier(&[
                    transition(&self.dmap, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    uav_barrier(),
                ]);
            } else {
                list.ResourceBarrier(&[transition(
                    &self.dmap,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }

            // Phase 1: Stereo warp into both eye textures.
            list.SetPipelineState(&sh.pso_warp);
            list.Dispatch((2 * self.eye_w).div_ceil(8), self.eye_h.div_ceil(8), 1);

            // Restore `dmap` to UAV for the next frame.
            list.ResourceBarrier(&[transition(
                &self.dmap,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);

            if let Some([sl, sr]) = &self.staging_eyes {
                list.ResourceBarrier(&[
                    transition(sl, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(sr, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(xr_eyes[0], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
                    transition(xr_eyes[1], D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(xr_eyes[0], sl);
                list.CopyResource(xr_eyes[1], sr);
                list.ResourceBarrier(&[
                    transition(sl, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                    transition(sr, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                    transition(xr_eyes[0], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET),
                    transition(xr_eyes[1], D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET),
                ]);
            } else {
                list.ResourceBarrier(&[
                    transition(xr_eyes[0], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_RENDER_TARGET),
                    transition(xr_eyes[1], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_RENDER_TARGET),
                ]);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vrstereo_hlsl_compiles_all_three_entry_points() {
        for (entry, name) in [
            (windows::core::s!("CS_Splat"), "CS_Splat"),
            (windows::core::s!("CS_Warp"), "CS_Warp"),
            (windows::core::s!("CS_Clear"), "CS_Clear"),
        ] {
            let bc = crate::host::compile(SOURCE, entry, windows::core::s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("vrstereo.hlsl {name} failed to compile: {e}"));
            assert!(!bc.is_empty(), "{name} produced empty bytecode");
        }
    }
}
