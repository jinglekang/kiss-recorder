use crate::config::{align_even_dimension, compute_letterbox_rect};
use crate::media::clock::RecordingClock;
use crate::media::heartbeat::VideoHeartbeat;
use crate::media::encoder::{
    AudioPcmChunk, AudioSink, EncoderInitParams, TARGET_AUDIO_BITRATE, TARGET_AUDIO_CHANNELS,
    TARGET_AUDIO_SAMPLE_RATE, prepare_output_file,
};
use anyhow::{Context, anyhow};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, D3D11_CPU_ACCESS_FLAG,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_RGBA,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFDXGIDeviceManager, IMFSinkWriter, MF_LOW_LATENCY,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_D3D_MANAGER, MF_VERSION,
    MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video, MFSTARTUP_FULL, MFShutdown,
    MFStartup, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
};
use windows_core::{BOOL, HSTRING, Interface};

/// GPU 显存内零拷贝色彩转换（BGRA -> NV12）与动态缩放/裁剪管线
struct GpuVideoScaler {
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    device: ID3D11Device,
    nv12_desc: D3D11_TEXTURE2D_DESC,
    canvas_w: u32,
    canvas_h: u32,
    last_in_size: (u32, u32),
}

impl GpuVideoScaler {
    fn new(
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        canvas_w: u32,
        canvas_h: u32,
        fps: u32,
    ) -> anyhow::Result<Self> {
        let video_device: ID3D11VideoDevice = d3d_device
            .cast()
            .context("显卡驱动不支持 ID3D11VideoDevice 硬件视频加速")?;
        let video_context: ID3D11VideoContext =
            d3d_context.cast().context("无法获取 ID3D11VideoContext")?;

        let (enumerator, processor) =
            Self::create_processor(&video_device, canvas_w, canvas_h, canvas_w, canvas_h, fps)?;

        let nv12_desc = D3D11_TEXTURE2D_DESC {
            Width: canvas_w,
            Height: canvas_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_FLAG(0).0 as u32,
            MiscFlags: 0,
        };

        Ok(Self {
            video_device,
            video_context,
            enumerator,
            processor,
            device: d3d_device.clone(),
            nv12_desc,
            canvas_w,
            canvas_h,
            last_in_size: (canvas_w, canvas_h),
        })
    }

    // SinkWriter 会异步持有纹理。每帧直接渲染到独立表面，避免覆盖尚未编码的画面。
    fn output_surface(&self) -> anyhow::Result<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)> {
        let mut nv12_tex: Option<ID3D11Texture2D> = None;
        unsafe {
            self.device
                .CreateTexture2D(&self.nv12_desc, None, Some(&mut nv12_tex))
                .context("创建 NV12 GPU 编码画布失败")?;
        }
        let nv12_canvas = nv12_tex.ok_or_else(|| anyhow!("NV12 画布为空"))?;

        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
        unsafe {
            self.video_device
                .CreateVideoProcessorOutputView(
                    &nv12_canvas,
                    &self.enumerator,
                    &out_view_desc,
                    Some(&mut out_view),
                )
                .context("创建 VideoProcessorOutputView 失败")?;
        }
        Ok((nv12_canvas, out_view.context("OutputView 为空")?))
    }

    fn create_processor(
        video_device: &ID3D11VideoDevice,
        in_w: u32,
        in_h: u32,
        out_w: u32,
        out_h: u32,
        fps: u32,
    ) -> anyhow::Result<(ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor)> {
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            },
            InputWidth: in_w.max(2),
            InputHeight: in_h.max(2),
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            },
            OutputWidth: out_w,
            OutputHeight: out_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        unsafe {
            let enumerator = video_device
                .CreateVideoProcessorEnumerator(&content_desc)
                .context("创建 VideoProcessorEnumerator 失败")?;
            let processor = video_device
                .CreateVideoProcessor(&enumerator, 0)
                .context("创建 VideoProcessor 失败")?;
            Ok((enumerator, processor))
        }
    }

    /// 将任意尺寸的 BGRA GPU 捕获纹理（全屏、自选裁剪框、或动态改变尺寸的窗口）转换至固定偶数 NV12 画布
    fn convert_to_nv12(
        &mut self,
        src_bgra: &ID3D11Texture2D,
        crop_box: Option<RECT>,
        fps: u32,
    ) -> anyhow::Result<ID3D11Texture2D> {
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            src_bgra.GetDesc(&mut src_desc);
        }

        if (src_desc.Width, src_desc.Height) != self.last_in_size {
            let (enumerator, processor) = Self::create_processor(
                &self.video_device,
                src_desc.Width,
                src_desc.Height,
                self.canvas_w,
                self.canvas_h,
                fps,
            )?;
            self.enumerator = enumerator;
            self.processor = processor;
            self.last_in_size = (src_desc.Width, src_desc.Height);
        }

        let (eff_src_w, eff_src_h, src_rect) = if let Some(mut r) = crop_box {
            r.right = r.right.min(src_desc.Width as i32);
            r.bottom = r.bottom.min(src_desc.Height as i32);
            let w = (r.right - r.left).max(2) as u32;
            let h = (r.bottom - r.top).max(2) as u32;
            (w, h, r)
        } else {
            (
                src_desc.Width,
                src_desc.Height,
                RECT {
                    left: 0,
                    top: 0,
                    right: src_desc.Width as i32,
                    bottom: src_desc.Height as i32,
                },
            )
        };

        let fit = compute_letterbox_rect(eff_src_w, eff_src_h, self.canvas_w, self.canvas_h);
        let dst_rect = RECT {
            left: fit.x as i32,
            top: fit.y as i32,
            right: (fit.x + fit.width) as i32,
            bottom: (fit.y + fit.height) as i32,
        };

        let (canvas, output_view) = self.output_surface()?;
        let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };

        unsafe {
            let mut in_view = None;
            self.video_device
                .CreateVideoProcessorInputView(
                    src_bgra,
                    &self.enumerator,
                    &in_view_desc,
                    Some(&mut in_view),
                )
                .context("创建 VideoProcessorInputView 失败")?;

            // 设置等比居中缩放时的黑边背景色
            let black = D3D11_VIDEO_COLOR {
                Anonymous: windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA {
                        R: 0.0,
                        G: 0.0,
                        B: 0.0,
                        A: 1.0,
                    },
                },
            };
            self.video_context.VideoProcessorSetOutputBackgroundColor(
                &self.processor,
                false,
                &black,
            );
            self.video_context.VideoProcessorSetStreamSourceRect(
                &self.processor,
                0,
                true,
                Some(&src_rect),
            );
            self.video_context.VideoProcessorSetStreamDestRect(
                &self.processor,
                0,
                true,
                Some(&dst_rect),
            );

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL(1),
                pInputSurface: std::mem::ManuallyDrop::new(in_view),
                ..Default::default()
            }];
            let result =
                self.video_context
                    .VideoProcessorBlt(&self.processor, &output_view, 0, &streams);
            // 手动释放 ManuallyDrop 中的 COM 引用，避免显存句柄泄漏
            let _ = std::mem::ManuallyDrop::take(&mut streams[0].pInputSurface);
            result.context("GPU VideoProcessorBlt 转换失败")?;
        }

        Ok(canvas)
    }
}

struct SinkState {
    sink_writer: IMFSinkWriter,
    video_stream_index: u32,
    audio_stream_index: Option<u32>,
    scaler: GpuVideoScaler,
    frame_duration_hns: i64,
    fps: u32,
    finalized: bool,
    last_video_pts_ns: Option<u64>,
    window_clock: Option<Arc<RecordingClock>>,
    last_frame: Option<ID3D11Texture2D>,
    write_error: Option<String>,
}

unsafe impl Send for SinkState {}

struct MediaFoundation;

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

/// Windows 原生 Media Foundation 硬件 H.264 + AAC MP4 编码器（零 FFmpeg 依赖）
pub struct WinMfHardwareEncoder {
    inner: Mutex<SinkState>,
    output_path: PathBuf,
    _dxgi_manager: IMFDXGIDeviceManager,
    _mf: MediaFoundation,
}

unsafe impl Send for WinMfHardwareEncoder {}
unsafe impl Sync for WinMfHardwareEncoder {}

impl WinMfHardwareEncoder {
    pub fn new(
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        params: EncoderInitParams,
    ) -> anyhow::Result<Self> {
        prepare_output_file(&params.output_path)?;
        let canvas_w = align_even_dimension(params.canvas_width, 64);
        let canvas_h = align_even_dimension(params.canvas_height, 64);
        let fps = params.fps.max(1);

        unsafe {
            let threading: windows::Win32::Graphics::Direct3D11::ID3D11Multithread =
                d3d_device.cast()?;
            let _ = threading.SetMultithreadProtected(true);
            MFStartup(MF_VERSION, MFSTARTUP_FULL)
                .context("初始化 Windows Media Foundation 失败")?;
            let mf = MediaFoundation;

            let mut reset_token = 0u32;
            let mut dxgi_mgr_opt: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_mgr_opt)
                .context("MFCreateDXGIDeviceManager 失败")?;
            let dxgi_manager = dxgi_mgr_opt.ok_or_else(|| anyhow!("DXGIDeviceManager 为空"))?;
            dxgi_manager
                .ResetDevice(d3d_device, reset_token)
                .context("绑定 D3D11 设备到 Media Foundation 失败")?;

            let mut attrs_opt: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs_opt, 3)?;
            let attrs = attrs_opt.ok_or_else(|| anyhow!("IMFAttributes 为空"))?;
            // 开启显卡硬件编码 MFT（自动调度 NVENC / Intel QSV / AMD AMF）
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
            attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &dxgi_manager)?;

            let url = HSTRING::from(params.output_path.as_os_str());
            let sink_writer = MFCreateSinkWriterFromURL(&url, None, &attrs).with_context(|| {
                format!("创建 MP4 SinkWriter 失败: {}", params.output_path.display())
            })?;

            // 1. 视频输出流：H.264 硬编
            let vid_out = MFCreateMediaType()?;
            vid_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            vid_out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            vid_out.SetUINT32(&MF_MT_AVG_BITRATE, params.video_bitrate)?;
            vid_out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            vid_out.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(canvas_w, canvas_h))?;
            vid_out.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            vid_out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
            let video_stream_index = sink_writer.AddStream(&vid_out)?;

            // 视频输入流：NV12 DXGI 显存表面
            let vid_in = MFCreateMediaType()?;
            vid_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            vid_in.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            vid_in.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            vid_in.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(canvas_w, canvas_h))?;
            vid_in.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            vid_in.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
            sink_writer.SetInputMediaType(video_stream_index, &vid_in, None)?;

            // 2. 音频流（可选）：48kHz 双声道 16-bit PCM -> 原生 AAC 192kbps
            let audio_stream_index = if params.enable_audio {
                let aud_out = MFCreateMediaType()?;
                aud_out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                aud_out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                aud_out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, TARGET_AUDIO_SAMPLE_RATE)?;
                aud_out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, TARGET_AUDIO_CHANNELS as u32)?;
                aud_out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                aud_out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, TARGET_AUDIO_BITRATE / 8)?;
                let a_idx = sink_writer.AddStream(&aud_out)?;

                let aud_in = MFCreateMediaType()?;
                aud_in.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                aud_in.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                aud_in.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, TARGET_AUDIO_SAMPLE_RATE)?;
                aud_in.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, TARGET_AUDIO_CHANNELS as u32)?;
                aud_in.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                let block_align = (TARGET_AUDIO_CHANNELS as u32) * 2;
                aud_in.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
                aud_in.SetUINT32(
                    &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                    TARGET_AUDIO_SAMPLE_RATE * block_align,
                )?;
                sink_writer.SetInputMediaType(a_idx, &aud_in, None)?;
                Some(a_idx)
            } else {
                None
            };

            sink_writer
                .BeginWriting()
                .context("Media Foundation BeginWriting 启动失败")?;

            let scaler = GpuVideoScaler::new(d3d_device, d3d_context, canvas_w, canvas_h, fps)?;
            let frame_duration_hns = (10_000_000 / fps as i64).max(1);

            Ok(Self {
                inner: Mutex::new(SinkState {
                    sink_writer,
                    video_stream_index,
                    audio_stream_index,
                    scaler,
                    frame_duration_hns,
                    fps,
                    finalized: false,
                    last_video_pts_ns: None,
                    window_clock: None,
                    last_frame: None,
                    write_error: None,
                }),
                output_path: params.output_path,
                _dxgi_manager: dxgi_manager,
                _mf: mf,
            })
        }
    }

    /// 零 CPU 内存拷贝编码一帧 GPU 捕获纹理
    pub fn write_gpu_video_frame(
        &self,
        bgra_texture: &ID3D11Texture2D,
        crop_box: Option<RECT>,
        pts_ns: u64,
    ) -> anyhow::Result<()> {
        let mut guard = self.inner.lock();
        if guard.finalized {
            return Ok(());
        }
        let result = guard.write_video(bgra_texture, crop_box, pts_ns);
        if let Err(err) = &result {
            guard.write_error.get_or_insert_with(|| format!("{err:#}"));
        }
        result
    }

    pub(crate) fn start_heartbeat(
        self: &Arc<Self>,
        clock: Arc<RecordingClock>,
    ) -> anyhow::Result<VideoHeartbeat> {
        self.inner.lock().window_clock = Some(clock.clone());
        let encoder = self.clone();
        VideoHeartbeat::start(clock, move |now| {
            let mut state = encoder.inner.lock();
            let delay = VideoHeartbeat::next_delay(state.last_video_pts_ns, now);
            if !delay.is_zero() {
                return Ok(delay);
            }
            if !state.finalized {
                state.repeat_frame(now)?;
            }
            Ok(crate::media::heartbeat::INTERVAL)
        })
    }

    pub fn finalize(&self) -> anyhow::Result<PathBuf> {
        let mut guard = self.inner.lock();
        if !guard.finalized {
            if let (Some(clock), Some(last)) = (&guard.window_clock, guard.last_video_pts_ns) {
                // SinkWriter ends the track at the last sample's PTS plus its duration.
                // Cover the gap between the last heartbeat and stop, excluding pauses.
                let end = clock.elapsed().as_nanos() as u64;
                let duration = guard.frame_duration_hns as u64 * 100;
                if let Some(pts) = final_frame_pts(last, end, duration) {
                    // repeat_frame records any error. Always finish the container.
                    let _ = guard.repeat_frame(pts);
                }
            }
            guard.finalized = true;
            if let Err(err) = unsafe { guard.sink_writer.Finalize() } {
                guard
                    .write_error
                    .get_or_insert_with(|| format!("封包写入 MP4 索引失败: {err}"));
            }
        }
        if let Some(err) = &guard.write_error {
            anyhow::bail!("{err}");
        }
        anyhow::ensure!(guard.last_video_pts_ns.is_some(), "没有成功写入任何视频帧");
        Ok(self.output_path.clone())
    }
}

// Anchor slots to the timeline so rounding and late frames never shift subsequent deadlines.
// Allow a quarter frame of early arrival for jitter in WGC presentation times.
fn frame_slot(pts_ns: u64, fps: u32) -> u128 {
    (u128::from(pts_ns) * u128::from(fps) + 250_000_000) / 1_000_000_000
}

fn final_frame_pts(last: u64, end: u64, duration: u64) -> Option<u64> {
    let pts = end.saturating_sub(duration);
    (pts.saturating_sub(last) >= duration).then_some(pts)
}

impl SinkState {
    fn repeat_frame(&mut self, pts_ns: u64) -> anyhow::Result<()> {
        if let Some(frame) = self.last_frame.clone()
            && let Err(err) = self.write_nv12(&frame, pts_ns)
        {
            self.write_error.get_or_insert_with(|| format!("{err:#}"));
            return Err(err);
        }
        Ok(())
    }

    fn write_video(
        &mut self,
        bgra_texture: &ID3D11Texture2D,
        crop_box: Option<RECT>,
        pts_ns: u64,
    ) -> anyhow::Result<()> {
        if let Some(last) = self.last_video_pts_ns
            && frame_slot(pts_ns, self.fps) <= frame_slot(last, self.fps)
        {
            return Ok(());
        }
        let nv12_tex = self
            .scaler
            .convert_to_nv12(bgra_texture, crop_box, self.fps)?;
        self.write_nv12(&nv12_tex, pts_ns)?;
        if self.window_clock.is_some() {
            // Keep the independent NV12 output, never the WGC frame pool texture.
            self.last_frame = Some(nv12_tex);
        }
        Ok(())
    }

    fn write_nv12(&mut self, nv12_tex: &ID3D11Texture2D, pts_ns: u64) -> anyhow::Result<()> {
        unsafe {
            let media_buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)
                .context("MFCreateDXGISurfaceBuffer 失败")?;
            // DXGI 缓冲区初始有效长度为 0，转换结果覆盖整张 NV12 纹理。
            media_buf.SetCurrentLength(media_buf.GetMaxLength()?)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&media_buf)?;
            // Media Foundation 时间单位为 100 纳秒 (HNS)
            sample.SetSampleTime((pts_ns / 100) as i64)?;
            sample.SetSampleDuration(self.frame_duration_hns)?;
            self.sink_writer
                .WriteSample(self.video_stream_index, &sample)
                .context("写入硬件编码视频帧失败")?;
            self.last_video_pts_ns = Some(pts_ns);
        }
        Ok(())
    }
}

impl AudioSink for WinMfHardwareEncoder {
    fn write_audio_chunk(&self, chunk: AudioPcmChunk) -> anyhow::Result<()> {
        let mut guard = self.inner.lock();
        if guard.finalized {
            return Ok(());
        }
        let Some(audio_idx) = guard.audio_stream_index else {
            return Ok(());
        };

        let byte_len = chunk.interleaved_stereo.len() * 2;
        unsafe {
            let buf = MFCreateMemoryBuffer(byte_len as u32)?;
            let mut raw_ptr: *mut u8 = std::ptr::null_mut();
            buf.Lock(&mut raw_ptr, None, None)?;
            let i16_dst =
                std::slice::from_raw_parts_mut(raw_ptr as *mut i16, chunk.interleaved_stereo.len());
            for (dst, &src) in i16_dst.iter_mut().zip(chunk.interleaved_stereo.iter()) {
                *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
            }
            buf.Unlock()?;
            buf.SetCurrentLength(byte_len as u32)?;

            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime((chunk.pts_ns / 100) as i64)?;
            let duration_hns = (chunk.frames as i64 * 10_000_000) / TARGET_AUDIO_SAMPLE_RATE as i64;
            sample.SetSampleDuration(duration_hns)?;

            if let Err(err) = guard.sink_writer.WriteSample(audio_idx, &sample) {
                guard
                    .write_error
                    .get_or_insert_with(|| format!("音频写入失败: {err}"));
                return Err(err.into());
            }
        }
        Ok(())
    }
}

#[inline]
const fn pack_u32_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_frame_ends_at_stop_without_overlapping_a_recent_sample() {
        assert_eq!(final_frame_pts(1000, 1300, 33), Some(1267));
        assert_eq!(final_frame_pts(1000, 1050, 33), None);
        assert_eq!(final_frame_pts(0, 8, 33), None);
    }

    #[test]
    fn frame_slots_follow_the_selected_rate_without_rounding_drift() {
        for fps in [30, 60] {
            let mut slots: Vec<_> = (0..600)
                .map(|i| frame_slot(i * 10_000_000 / 60 * 100, fps))
                .collect();
            slots.dedup();
            assert_eq!(slots, (0..u128::from(fps) * 10).collect::<Vec<_>>());
        }
        assert_eq!(frame_slot(32_000_000, 30), 1);
        assert_eq!(frame_slot(34_000_000, 30), 1);
        assert_eq!(frame_slot(3_600_000_000_000, 60), 216_000);
    }
}
