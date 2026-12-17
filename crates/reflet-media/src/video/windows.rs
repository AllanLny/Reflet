//! Windows hardware HEVC decoding through Media Foundation.
//!
//! The HEVC decoder MFT is driven synchronously with a Direct3D 11 device
//! manager so the GPU performs the decoding (DXVA). Output buffers are NV12;
//! they are converted to RGBA with the shared BT.709 tables from `hevc.rs`.
//! When no Media Foundation decoder is present the caller falls back to the
//! portable `rust_h265` decoder.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr::null_mut;
use std::sync::OnceLock;

use reflet_core::video_frame::VideoFrame;
use windows::core::{IUnknown, Interface};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType,
    IMFSample, IMFTransform, MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFGetService, MFMediaType_Video, MFStartup, MFTEnumEx,
    MFT_FRIENDLY_NAME_Attribute, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFSTARTUP_LITE, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_ALL, MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MF_VERSION, MR_BUFFER_SERVICE,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};

use super::{DecodeError, VideoConfig, VideoDecoder};
use crate::hevc::{nv12_to_rgba, YuvTables};

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

thread_local! {
    static COM_GUARD: ComGuard = ComGuard::new();
}

fn ensure_com() {
    COM_GUARD.with(|_| {});
}

fn ensure_media_foundation() -> Result<(), DecodeError> {
    static READY: OnceLock<Result<(), String>> = OnceLock::new();
    let ready = READY.get_or_init(|| unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|error| error.to_string())
    });
    ready
        .as_ref()
        .map(|_| ())
        .map_err(|error| DecodeError::Backend(format!("MFStartup failed: {error}")))
}

fn mf_error(context: &str, error: windows::core::Error) -> DecodeError {
    DecodeError::Backend(format!("{context}: {error}"))
}

struct D3dContext {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    manager: IMFDXGIDeviceManager,
}

fn create_d3d() -> Result<D3dContext, String> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|error| format!("D3D11CreateDevice failed: {error}"))?;
        let device = device.ok_or_else(|| "D3D11 returned no device".to_string())?;
        let context = context.ok_or_else(|| "D3D11 returned no context".to_string())?;
        if let Ok(multithread) = device.cast::<ID3D10Multithread>() {
            let _ = multithread.SetMultithreadProtected(true);
        }
        let mut reset_token = 0_u32;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut reset_token, &mut manager)
            .map_err(|error| format!("MFCreateDXGIDeviceManager failed: {error}"))?;
        let manager = manager.ok_or_else(|| "no DXGI device manager".to_string())?;
        manager
            .ResetDevice(&device, reset_token)
            .map_err(|error| format!("DXGI ResetDevice failed: {error}"))?;
        Ok(D3dContext {
            device,
            context,
            manager,
        })
    }
}

struct StagingTexture {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

struct ConfiguredTypes {
    output_info: MFT_OUTPUT_STREAM_INFO,
    provides_samples: bool,
    width: u32,
    height: u32,
    stride: i32,
}

/// Hardware HEVC decoder backed by a Media Foundation decoder MFT.
pub struct MediaFoundationDecoder {
    transform: IMFTransform,
    tables: YuvTables,
    width: u32,
    height: u32,
    extradata: Vec<u8>,
    output_info: MFT_OUTPUT_STREAM_INFO,
    provides_samples: bool,
    #[allow(dead_code)]
    d3d_active: bool,
    output_stride: i32,
    first_input: bool,
    last_pts_us: u64,
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    /// Keeps the DXGI device manager alive while the transform references it.
    _manager: Option<IMFDXGIDeviceManager>,
    staging: Option<StagingTexture>,
}

// The decoder is owned by the single video worker thread at a time. Media
// Foundation transforms and D3D11 devices are thread-safe in MTA.
unsafe impl Send for MediaFoundationDecoder {}

impl MediaFoundationDecoder {
    /// Creates and configures the best available HEVC decoder MFT.
    pub(crate) fn open(config: &VideoConfig) -> Result<Self, DecodeError> {
        ensure_com();
        ensure_media_foundation()?;
        if config.width == 0 || config.height == 0 {
            return Err(DecodeError::Backend("stream resolution is empty".into()));
        }
        if config.extradata.is_empty() {
            return Err(DecodeError::Backend(
                "Media Foundation needs VPS/SPS/PPS extradata".into(),
            ));
        }
        let profile = hevc_profile_idc(&config.extradata);
        if profile == 2 {
            return Err(DecodeError::Backend(
                "Media Foundation path only handles 8-bit HEVC".into(),
            ));
        }
        match create_d3d() {
            Ok(d3d) => match Self::create(config, Some(d3d)) {
                Ok(decoder) => return Ok(decoder),
                Err(error) => eprintln!("video: Media Foundation D3D11 path failed: {error:?}"),
            },
            Err(error) => eprintln!("video: D3D11 unavailable: {error}"),
        }
        Self::create(config, None)
    }

    fn create(config: &VideoConfig, d3d: Option<D3dContext>) -> Result<Self, DecodeError> {
        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_HEVC,
        };
        let output_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let mut activates: *mut Option<IMFActivate> = null_mut();
        let mut count = 0_u32;
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_DECODER,
                MFT_ENUM_FLAG(MFT_ENUM_FLAG_ALL.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
                Some(&input_info),
                Some(&output_info),
                &mut activates,
                &mut count,
            )
            .map_err(|error| mf_error("MFTEnumEx", error))?;
        }
        let result = Self::try_activates(config, d3d, activates, count);
        unsafe { release_activates(activates, count) };
        result
    }

    fn try_activates(
        config: &VideoConfig,
        mut d3d: Option<D3dContext>,
        activates: *mut Option<IMFActivate>,
        count: u32,
    ) -> Result<Self, DecodeError> {
        if activates.is_null() || count == 0 {
            return Err(DecodeError::Backend(
                "no HEVC decoder MFT is available".into(),
            ));
        }
        let mut last_error = DecodeError::Backend("no HEVC decoder MFT configured".into());
        for index in 0..count as usize {
            let activate = unsafe {
                let entry = &*activates.add(index);
                let Some(activate) = entry.as_ref() else {
                    continue;
                };
                activate.clone()
            };
            let name = mft_name(&activate);
            let transform = match unsafe { activate.ActivateObject::<IMFTransform>() } {
                Ok(transform) => transform,
                Err(error) => {
                    last_error = mf_error("ActivateObject", error);
                    continue;
                }
            };
            let attributes = unsafe { transform.GetAttributes().ok() };
            let is_async = attributes
                .as_ref()
                .and_then(|attributes| unsafe { attributes.GetUINT32(&MF_TRANSFORM_ASYNC).ok() })
                .unwrap_or(0)
                != 0;
            if is_async {
                last_error = DecodeError::Backend(format!("{name} is an asynchronous MFT"));
                continue;
            }
            let d3d_aware = attributes
                .as_ref()
                .and_then(|attributes| unsafe { attributes.GetUINT32(&MF_SA_D3D11_AWARE).ok() })
                .unwrap_or(0)
                != 0;
            let mut active_d3d = d3d.is_some() && d3d_aware;
            if active_d3d {
                if let Some(d3d) = &d3d {
                    let manager = Interface::as_raw(&d3d.manager) as usize;
                    if unsafe { transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager) }
                        .is_err()
                    {
                        active_d3d = false;
                    }
                }
            }
            let mut configured = configure_media_types(&transform, config);
            if configured.is_err() && active_d3d {
                unsafe {
                    let _ = transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                    let _ = transform.SetOutputType(0, None::<&IMFMediaType>, 0);
                    let _ = transform.SetInputType(0, None::<&IMFMediaType>, 0);
                }
                active_d3d = false;
                configured = configure_media_types(&transform, config);
            }
            let types = match configured {
                Ok(types) => types,
                Err(error) => {
                    last_error = error;
                    continue;
                }
            };
            if let Err(error) = unsafe {
                transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                    .map_err(|error| mf_error("BEGIN_STREAMING", error))
                    .and_then(|_| {
                        transform
                            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                            .map_err(|error| mf_error("START_OF_STREAM", error))
                    })
            } {
                last_error = error;
                continue;
            }
            let tables = YuvTables::new(8)?;
            eprintln!("video: Media Foundation decoder {name} (d3d11={active_d3d})");
            let owned = d3d.take();
            let (device, context, manager) = match (active_d3d, owned) {
                (true, Some(d3d)) => (Some(d3d.device), Some(d3d.context), Some(d3d.manager)),
                _ => (None, None, None),
            };
            return Ok(Self {
                transform,
                tables,
                width: types.width,
                height: types.height,
                extradata: config.extradata.clone(),
                output_info: types.output_info,
                provides_samples: types.provides_samples,
                d3d_active: active_d3d,
                output_stride: types.stride,
                first_input: true,
                last_pts_us: 0,
                device,
                context,
                _manager: manager,
                staging: None,
            });
        }
        Err(last_error)
    }

    fn renegotiate_output(&mut self) -> Result<(), DecodeError> {
        let mut chosen: Option<IMFMediaType> = None;
        for index in 0..16 {
            let available = match unsafe { self.transform.GetOutputAvailableType(0, index) } {
                Ok(media_type) => media_type,
                Err(_) => break,
            };
            if unsafe { available.GetGUID(&MF_MT_SUBTYPE).ok() } == Some(MFVideoFormat_NV12) {
                chosen = Some(available);
                break;
            }
        }
        let media_type = chosen.ok_or_else(|| {
            DecodeError::Backend("decoder did not offer an NV12 output type".into())
        })?;
        unsafe { self.transform.SetOutputType(0, &media_type, 0) }
            .map_err(|error| mf_error("SetOutputType (stream change)", error))?;
        self.output_info = unsafe { self.transform.GetOutputStreamInfo(0) }
            .map_err(|error| mf_error("GetOutputStreamInfo", error))?;
        self.provides_samples =
            self.output_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        if !self.provides_samples && self.output_info.cbSize == 0 {
            return Err(DecodeError::Backend(
                "decoder output buffer size is zero".into(),
            ));
        }
        let (width, height, stride) =
            current_output_geometry(&self.transform, self.width, self.height);
        self.width = width;
        self.height = height;
        self.output_stride = stride;
        Ok(())
    }

    fn drain_outputs(&mut self, frames: &mut Vec<VideoFrame>) -> Result<(), DecodeError> {
        loop {
            let provided = if self.provides_samples {
                None
            } else {
                Some(create_output_sample(self.output_info.cbSize)?)
            };
            let mut output = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(provided.clone()),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            let mut status = 0_u32;
            let result = unsafe {
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut output), &mut status)
            };
            let returned = unsafe { ManuallyDrop::take(&mut output.pSample) };
            let events = unsafe { ManuallyDrop::take(&mut output.pEvents) };
            drop(events);
            drop(provided);
            match result {
                Ok(()) => {
                    let sample = returned.ok_or_else(|| {
                        DecodeError::Backend("decoder returned no output sample".into())
                    })?;
                    frames.push(self.extract_frame(&sample)?);
                }
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.renegotiate_output()?;
                }
                Err(error) => return Err(mf_error("ProcessOutput", error)),
            }
        }
        Ok(())
    }

    fn extract_frame(&mut self, sample: &IMFSample) -> Result<VideoFrame, DecodeError> {
        let pts_us = unsafe {
            match sample.GetSampleTime() {
                Ok(time) if time >= 0 => (time / 10) as u64,
                _ => self.last_pts_us,
            }
        };
        let buffer = unsafe {
            sample.GetBufferByIndex(0).or_else(|error| {
                sample
                    .ConvertToContiguousBuffer()
                    .map_err(|_| mf_error("GetBufferByIndex", error))
            })
        }?;
        let width = self.width;
        let height = self.height;
        let pixels = unsafe {
            if let Some(result) = nv12_from_2d_buffer(&buffer, width, height, &self.tables) {
                result?
            } else if let Some(pixels) = self.nv12_from_texture(&buffer)? {
                pixels
            } else if let Some(result) =
                nv12_from_locked_buffer(&buffer, width, height, self.output_stride, &self.tables)
            {
                result?
            } else {
                return Err(DecodeError::Backend(
                    "decoder output buffer cannot be read".into(),
                ));
            }
        };
        VideoFrame::new(width, height, pixels)
            .map(|frame| frame.with_pts(pts_us))
            .ok_or_else(|| DecodeError::Backend("decoded frame size mismatch".into()))
    }

    unsafe fn nv12_from_texture(
        &mut self,
        buffer: &IMFMediaBuffer,
    ) -> Result<Option<Vec<u8>>, DecodeError> {
        let (Some(device), Some(context)) = (self.device.clone(), self.context.clone()) else {
            return Ok(None);
        };
        let texture = if let Ok(dxgi_buffer) = buffer.cast::<IMFDXGIBuffer>() {
            let mut pointer = null_mut::<c_void>();
            if dxgi_buffer
                .GetResource(&ID3D11Texture2D::IID, &mut pointer)
                .is_ok()
                && !pointer.is_null()
            {
                let texture = ID3D11Texture2D::from_raw(pointer);
                let subresource = dxgi_buffer.GetSubresourceIndex().unwrap_or(0);
                Some((texture, subresource))
            } else {
                None
            }
        } else if let Ok(unknown) = buffer.cast::<IUnknown>() {
            let mut pointer = null_mut::<c_void>();
            if MFGetService(
                &unknown,
                &MR_BUFFER_SERVICE,
                &ID3D11Texture2D::IID,
                &mut pointer,
            )
            .is_ok()
                && !pointer.is_null()
            {
                Some((ID3D11Texture2D::from_raw(pointer), 0))
            } else {
                None
            }
        } else {
            None
        };
        let Some((texture, subresource)) = texture else {
            return Ok(None);
        };
        let mut description = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut description);
        if description.Width == 0
            || description.Height == 0
            || description.Format != DXGI_FORMAT_NV12
        {
            return Ok(None);
        }
        let needs_staging = self.staging.as_ref().is_none_or(|staging| {
            staging.width != description.Width
                || staging.height != description.Height
                || staging.format != description.Format
        });
        if needs_staging {
            let staging_description = D3D11_TEXTURE2D_DESC {
                Width: description.Width,
                Height: description.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: description.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut created: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(&staging_description, None, Some(&mut created))
                .map_err(|error| mf_error("CreateTexture2D", error))?;
            let created = created
                .ok_or_else(|| DecodeError::Backend("no staging texture was created".into()))?;
            self.staging = Some(StagingTexture {
                texture: created,
                width: description.Width,
                height: description.Height,
                format: description.Format,
            });
        }
        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| DecodeError::Backend("staging texture missing".into()))?;
        context.CopySubresourceRegion(&staging.texture, 0, 0, 0, 0, &texture, subresource, None);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(&staging.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|error| mf_error("Map staging texture", error))?;
        let outcome = if mapped.pData.is_null() || mapped.RowPitch == 0 {
            Err(DecodeError::Backend(
                "staging texture map returned no data".into(),
            ))
        } else {
            let rows = description.Height as usize + (description.Height as usize).div_ceil(2);
            let length = mapped.RowPitch as usize * rows;
            let data = std::slice::from_raw_parts(mapped.pData as *const u8, length);
            nv12_to_rgba(
                data,
                self.width as usize,
                self.height as usize,
                mapped.RowPitch as i32,
                &self.tables,
            )
        };
        context.Unmap(&staging.texture, 0);
        outcome.map(Some)
    }
}

impl VideoDecoder for MediaFoundationDecoder {
    fn name(&self) -> &'static str {
        "hevc-mf"
    }

    fn configure(&mut self, _config: &VideoConfig) -> Result<(), DecodeError> {
        Ok(())
    }

    fn decode(&mut self, unit: &[u8]) -> Result<Vec<VideoFrame>, DecodeError> {
        self.decode_timed(unit, 0)
    }

    fn decode_timed(&mut self, unit: &[u8], pts_us: u64) -> Result<Vec<VideoFrame>, DecodeError> {
        ensure_com();
        if unit.is_empty() {
            return Err(DecodeError::InvalidData);
        }
        let prepend = self.first_input || has_irap(unit);
        self.first_input = false;
        let data = if prepend {
            let mut data = Vec::with_capacity(self.extradata.len() + unit.len());
            data.extend_from_slice(&self.extradata);
            data.extend_from_slice(unit);
            data
        } else {
            unit.to_vec()
        };
        let sample = unsafe { create_input_sample(&data, pts_us)? };
        let mut frames = Vec::new();
        let mut result = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        if let Err(error) = &result {
            if error.code() == MF_E_NOTACCEPTING {
                self.drain_outputs(&mut frames)?;
                result = unsafe { self.transform.ProcessInput(0, &sample, 0) };
            }
        }
        result.map_err(|error| mf_error("ProcessInput", error))?;
        self.last_pts_us = pts_us;
        self.drain_outputs(&mut frames)?;
        Ok(frames)
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>, DecodeError> {
        ensure_com();
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(|error| mf_error("DRAIN", error))?;
        }
        let mut frames = Vec::new();
        self.drain_outputs(&mut frames)?;
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        Ok(frames)
    }
}

fn configure_media_types(
    transform: &IMFTransform,
    config: &VideoConfig,
) -> Result<ConfiguredTypes, DecodeError> {
    unsafe {
        let input_type =
            MFCreateMediaType().map_err(|error| mf_error("MFCreateMediaType", error))?;
        input_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|error| mf_error("input major type", error))?;
        input_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_HEVC)
            .map_err(|error| mf_error("input subtype", error))?;
        input_type
            .SetUINT32(&MF_MT_MPEG2_PROFILE, hevc_profile_idc(&config.extradata))
            .map_err(|error| mf_error("input profile", error))?;
        input_type
            .SetUINT64(&MF_MT_FRAME_SIZE, pack_ratio(config.width, config.height))
            .map_err(|error| mf_error("input frame size", error))?;
        input_type
            .SetUINT64(&MF_MT_FRAME_RATE, pack_ratio(60, 1))
            .map_err(|error| mf_error("input frame rate", error))?;
        input_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_ratio(1, 1))
            .map_err(|error| mf_error("input aspect ratio", error))?;
        input_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|error| mf_error("input interlace mode", error))?;
        input_type
            .SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &config.extradata)
            .map_err(|error| mf_error("input sequence header", error))?;
        transform
            .SetInputType(0, &input_type, 0)
            .map_err(|error| mf_error("SetInputType", error))?;

        let output_type =
            MFCreateMediaType().map_err(|error| mf_error("MFCreateMediaType", error))?;
        output_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|error| mf_error("output major type", error))?;
        output_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|error| mf_error("output subtype", error))?;
        output_type
            .SetUINT64(&MF_MT_FRAME_SIZE, pack_ratio(config.width, config.height))
            .map_err(|error| mf_error("output frame size", error))?;
        output_type
            .SetUINT64(&MF_MT_FRAME_RATE, pack_ratio(60, 1))
            .map_err(|error| mf_error("output frame rate", error))?;
        output_type
            .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_ratio(1, 1))
            .map_err(|error| mf_error("output aspect ratio", error))?;
        output_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|error| mf_error("output interlace mode", error))?;
        output_type
            .SetUINT32(&MF_MT_DEFAULT_STRIDE, config.width)
            .map_err(|error| mf_error("output stride", error))?;
        transform
            .SetOutputType(0, &output_type, 0)
            .map_err(|error| mf_error("SetOutputType", error))?;

        let output_info = transform
            .GetOutputStreamInfo(0)
            .map_err(|error| mf_error("GetOutputStreamInfo", error))?;
        let provides_samples =
            output_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        if !provides_samples && output_info.cbSize == 0 {
            return Err(DecodeError::Backend(
                "decoder output buffer size is zero".into(),
            ));
        }
        let (width, height, stride) =
            current_output_geometry(transform, config.width, config.height);
        Ok(ConfiguredTypes {
            output_info,
            provides_samples,
            width,
            height,
            stride,
        })
    }
}

fn current_output_geometry(
    transform: &IMFTransform,
    fallback_width: u32,
    fallback_height: u32,
) -> (u32, u32, i32) {
    let Ok(media_type) = (unsafe { transform.GetOutputCurrentType(0) }) else {
        return (fallback_width, fallback_height, fallback_width as i32);
    };
    let size = unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0) };
    let (width, height) = if size != 0 {
        (
            ((size >> 32) as u32).max(1),
            ((size & 0xffff_ffff) as u32).max(1),
        )
    } else {
        (fallback_width, fallback_height)
    };
    let mut stride = unsafe {
        media_type
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|value| value as i32)
            .unwrap_or(width as i32)
    };
    if stride == 0 || stride.unsigned_abs() < width {
        stride = if stride < 0 {
            -(width as i32)
        } else {
            width as i32
        };
    }
    (width, height, stride)
}

fn pack_ratio(first: u32, second: u32) -> u64 {
    (u64::from(first) << 32) | u64::from(second)
}

fn mft_name(activate: &IMFActivate) -> String {
    let mut buffer = [0_u16; 256];
    let mut length = 0_u32;
    match unsafe {
        activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buffer, Some(&mut length))
    } {
        Ok(()) => {
            let length = (length as usize).min(buffer.len());
            let name = String::from_utf16_lossy(&buffer[..length]);
            if name.is_empty() {
                "Media Foundation HEVC decoder".to_string()
            } else {
                name
            }
        }
        Err(_) => "Media Foundation HEVC decoder".to_string(),
    }
}

unsafe fn release_activates(activates: *mut Option<IMFActivate>, count: u32) {
    if activates.is_null() {
        return;
    }
    for index in 0..count as usize {
        let slot = unsafe { &mut *activates.add(index) };
        drop(slot.take());
    }
    unsafe { CoTaskMemFree(Some(activates as *const _)) };
}

unsafe fn create_input_sample(data: &[u8], pts_us: u64) -> Result<IMFSample, DecodeError> {
    let buffer = unsafe { MFCreateMemoryBuffer(data.len() as u32) }
        .map_err(|error| mf_error("MFCreateMemoryBuffer", error))?;
    let mut pointer = null_mut::<u8>();
    unsafe { buffer.Lock(&mut pointer, None, None) }
        .map_err(|error| mf_error("Lock input buffer", error))?;
    if pointer.is_null() {
        let _ = unsafe { buffer.Unlock() };
        return Err(DecodeError::Backend(
            "decoder input buffer lock returned null".into(),
        ));
    }
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), pointer, data.len()) };
    unsafe { buffer.Unlock() }.map_err(|error| mf_error("Unlock input buffer", error))?;
    unsafe { buffer.SetCurrentLength(data.len() as u32) }
        .map_err(|error| mf_error("SetCurrentLength", error))?;
    let sample = unsafe { MFCreateSample() }.map_err(|error| mf_error("MFCreateSample", error))?;
    unsafe { sample.AddBuffer(&buffer) }.map_err(|error| mf_error("AddBuffer", error))?;
    let time = pts_us.saturating_mul(10).min(i64::MAX as u64) as i64;
    unsafe { sample.SetSampleTime(time) }.map_err(|error| mf_error("SetSampleTime", error))?;
    Ok(sample)
}

fn create_output_sample(size: u32) -> Result<IMFSample, DecodeError> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(size.max(1))
            .map_err(|error| mf_error("MFCreateMemoryBuffer", error))?;
        let sample = MFCreateSample().map_err(|error| mf_error("MFCreateSample", error))?;
        sample
            .AddBuffer(&buffer)
            .map_err(|error| mf_error("AddBuffer", error))?;
        Ok(sample)
    }
}

unsafe fn nv12_from_2d_buffer(
    buffer: &IMFMediaBuffer,
    width: u32,
    height: u32,
    tables: &YuvTables,
) -> Option<Result<Vec<u8>, DecodeError>> {
    let buffer_2d: IMF2DBuffer = buffer.cast().ok()?;
    let contiguous = unsafe { buffer_2d.IsContiguousFormat() }
        .map(|value| value.as_bool())
        .unwrap_or(false);
    if !contiguous {
        return None;
    }
    let mut pointer = null_mut::<u8>();
    let mut pitch = 0_i32;
    if unsafe { buffer_2d.Lock2D(&mut pointer, &mut pitch) }.is_err() {
        return None;
    }
    let result = if pointer.is_null() || pitch == 0 {
        Err(DecodeError::Backend(
            "2D buffer lock returned no data".into(),
        ))
    } else {
        let rows = height as usize + (height as usize).div_ceil(2);
        let needed = pitch.unsigned_abs() as usize * rows;
        let length = unsafe { buffer_2d.GetContiguousLength() }
            .map(|value| value as usize)
            .unwrap_or(0);
        let length = if length == 0 { needed } else { length };
        let data = unsafe { std::slice::from_raw_parts(pointer, length) };
        nv12_to_rgba(data, width as usize, height as usize, pitch, tables)
    };
    let _ = unsafe { buffer_2d.Unlock2D() };
    Some(result)
}

unsafe fn nv12_from_locked_buffer(
    buffer: &IMFMediaBuffer,
    width: u32,
    height: u32,
    stride: i32,
    tables: &YuvTables,
) -> Option<Result<Vec<u8>, DecodeError>> {
    let mut pointer = null_mut::<u8>();
    let mut length = 0_u32;
    if unsafe { buffer.Lock(&mut pointer, None, Some(&mut length)) }.is_err() {
        return None;
    }
    let result = if pointer.is_null() || length == 0 {
        Err(DecodeError::Backend(
            "media buffer lock returned no data".into(),
        ))
    } else {
        let data = unsafe { std::slice::from_raw_parts(pointer, length as usize) };
        let effective_stride = if stride != 0 { stride } else { width as i32 };
        nv12_to_rgba(
            data,
            width as usize,
            height as usize,
            effective_stride,
            tables,
        )
    };
    let _ = unsafe { buffer.Unlock() };
    Some(result)
}

fn hevc_profile_idc(extradata: &[u8]) -> u32 {
    for nal in annex_b_nals(extradata) {
        if nal.len() >= 3 && (nal[0] >> 1) & 0x3f == 33 {
            return u32::from(nal[2] & 0x1f).max(1);
        }
    }
    1
}

fn has_irap(unit: &[u8]) -> bool {
    annex_b_nals(unit).into_iter().any(|nal| {
        nal.first()
            .is_some_and(|first| (16..=21).contains(&((first >> 1) & 0x3f)))
    })
}

fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut index = 0;
    let mut start = None;
    while index + 3 <= data.len() {
        let prefix = if index + 4 <= data.len() && data[index..index + 4] == [0, 0, 0, 1] {
            4
        } else if data[index..index + 3] == [0, 0, 1] {
            3
        } else {
            0
        };
        if prefix != 0 {
            if let Some(begin) = start {
                let mut end = index;
                while end > begin && data[end - 1] == 0 {
                    end -= 1;
                }
                if end > begin {
                    nals.push(&data[begin..end]);
                }
            }
            index += prefix;
            start = Some(index);
        } else {
            index += 1;
        }
    }
    if let Some(begin) = start {
        let mut end = data.len();
        while end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            nals.push(&data[begin..end]);
        }
    }
    nals
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../../tests/fixtures/hevc_64x64.h265");

    fn split_fixture(data: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut extradata = Vec::new();
        let mut units: Vec<Vec<u8>> = Vec::new();
        let mut current = Vec::new();
        for nal in annex_b_nals(data) {
            let nal_type = (nal[0] >> 1) & 0x3f;
            if matches!(nal_type, 32..=34) {
                extradata.extend_from_slice(&[0, 0, 0, 1]);
                extradata.extend_from_slice(nal);
            } else if nal_type < 32 {
                current.extend_from_slice(&[0, 0, 0, 1]);
                current.extend_from_slice(nal);
                units.push(std::mem::take(&mut current));
            } else if !current.is_empty() {
                current.extend_from_slice(&[0, 0, 0, 1]);
                current.extend_from_slice(nal);
            }
        }
        (extradata, units)
    }

    fn decode_frames(mut decoder: MediaFoundationDecoder, units: &[Vec<u8>]) -> Vec<VideoFrame> {
        let mut frames = Vec::new();
        for (index, unit) in units.iter().enumerate() {
            frames.extend(
                decoder
                    .decode_timed(unit, index as u64 * 16_666)
                    .expect("decode unit"),
            );
        }
        frames.extend(decoder.flush().expect("flush"));
        frames
    }

    fn assert_matches_software(frames: &[VideoFrame]) {
        let mut software = crate::hevc::HevcDecoder::new();
        let mut reference = software.decode(FIXTURE).expect("software decode");
        reference.extend(software.flush().expect("software flush"));
        assert_eq!(frames.len(), reference.len());
        for (frame, expected) in frames.iter().zip(reference.iter()) {
            assert_eq!((frame.width, frame.height), (64, 64));
            assert_eq!(frame.pixels.len(), 64 * 64 * 4);
            let (actual_pixels, _) = frame.pixels.as_chunks::<4>();
            let (wanted_pixels, _) = expected.pixels.as_chunks::<4>();
            let difference: u64 = actual_pixels
                .iter()
                .zip(wanted_pixels.iter())
                .map(|(actual, wanted)| {
                    (0..3)
                        .map(|channel| u64::from(actual[channel].abs_diff(wanted[channel])))
                        .sum::<u64>()
                })
                .sum();
            let mean_difference = difference as f64 / (frame.pixels.len() / 4 * 3) as f64;
            assert!(
                mean_difference < 2.0,
                "mean pixel difference {mean_difference}"
            );
        }
    }

    fn require_decoder() -> bool {
        std::env::var_os("REFLET_E2E_REQUIRE_DECODER").is_some()
    }

    fn assert_frame_pts(frames: &[VideoFrame]) {
        for (index, frame) in frames.iter().enumerate() {
            assert_eq!(
                frame.pts_us,
                index as u64 * 16_666,
                "unexpected pts for frame {index}"
            );
            assert_eq!(frame.format, reflet_core::video_frame::PixelFormat::Rgba8);
        }
    }

    #[test]
    fn decodes_the_fixture_with_media_foundation_when_available() {
        let (extradata, units) = split_fixture(FIXTURE);
        let config = VideoConfig {
            width: 64,
            height: 64,
            extradata,
        };
        match MediaFoundationDecoder::open(&config) {
            Ok(decoder) => {
                if require_decoder() {
                    assert!(
                        decoder.d3d_active,
                        "Media Foundation D3D11 path was required but not active"
                    );
                }
                let frames = decode_frames(decoder, &units);
                assert_matches_software(&frames);
                assert_frame_pts(&frames);
            }
            Err(error) => {
                if require_decoder() {
                    panic!("Media Foundation D3D11 decoder required but unavailable: {error:?}");
                }
                eprintln!("media foundation decoder unavailable: {error:?}");
            }
        }
    }

    #[test]
    fn decodes_the_fixture_without_d3d11_when_available() {
        let (extradata, units) = split_fixture(FIXTURE);
        let config = VideoConfig {
            width: 64,
            height: 64,
            extradata,
        };
        match MediaFoundationDecoder::create(&config, None) {
            Ok(decoder) => {
                let frames = decode_frames(decoder, &units);
                assert_matches_software(&frames);
                assert_frame_pts(&frames);
            }
            Err(error) => {
                if require_decoder() {
                    panic!("Media Foundation software decoder required but unavailable: {error:?}");
                }
                eprintln!("media foundation software decoder unavailable: {error:?}");
            }
        }
    }

    #[test]
    fn extracts_hevc_profile_and_irap_nals() {
        let (extradata, units) = split_fixture(FIXTURE);
        assert_eq!(hevc_profile_idc(&extradata), 1);
        assert!(has_irap(&units[0]));
        assert!(!has_irap(&units[1]));
    }
}
