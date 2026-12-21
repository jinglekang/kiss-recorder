use crate::capture::mic::{ActiveMicCapture, start_mic_capture};
use crate::capture::win_wasapi::WinWasapiLoopback;
use crate::config::recommended_video_bitrate;
use crate::media::clock::RecordingClock;
use crate::media::encoder::EncoderInitParams;
use crate::media::mixer::RealtimeAudioMixer;
use crate::media::win_mf::WinMfHardwareEncoder;
use crate::state::{CaptureTarget, ExternalCommand, RecordSessionConfig, RecordingController};
use anyhow::{Context, anyhow};
use crossbeam_channel::Sender;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows_core::{HSTRING, Interface};

pub struct WinWgcRecordingSession {
    clock: Arc<RecordingClock>,
    encoder: Arc<WinMfHardwareEncoder>,
    frame_pool: Direct3D11CaptureFramePool,
    capture_session: GraphicsCaptureSession,
    _capture_item: GraphicsCaptureItem,
    mixer: Option<RealtimeAudioMixer>,
    wasapi: Option<WinWasapiLoopback>,
    _mic: Option<ActiveMicCapture>,
    target_closed: Arc<AtomicBool>,
}

unsafe impl Send for WinWgcRecordingSession {}

impl WinWgcRecordingSession {
    pub fn start(
        cfg: RecordSessionConfig,
        notify_tx: Sender<ExternalCommand>,
    ) -> anyhow::Result<Self> {
        let (d3d_device, d3d_context, winrt_device) = create_d3d11_devices()?;
        let (item, crop_box) = create_capture_item_and_crop(&cfg.target)?;

        let (canvas_w, canvas_h) = cfg.target.aligned_canvas_size();
        let enable_audio = cfg.record_system_audio || cfg.record_mic;

        let encoder = Arc::new(WinMfHardwareEncoder::new(
            &d3d_device,
            &d3d_context,
            EncoderInitParams {
                output_path: cfg.output_path.clone(),
                canvas_width: canvas_w,
                canvas_height: canvas_h,
                fps: cfg.fps,
                video_bitrate: recommended_video_bitrate(canvas_w, canvas_h, cfg.fps),
                enable_audio,
            },
        )?);

        let clock = Arc::new(RecordingClock::new());

        // 启动可选系统内录 + 麦克风 + 48kHz 实时混音器
        let mut wasapi_guard = None;
        let sys_pipe = if cfg.record_system_audio {
            match WinWasapiLoopback::start(cfg.system_audio_device_id.as_deref(), clock.clone()) {
                Ok((guard, cons, rate)) => {
                    wasapi_guard = Some(guard);
                    Some((cons, rate))
                }
                Err(err) => {
                    log::warn!("WASAPI 系统内录启动失败，降级为无系统声音录制: {err:#}");
                    None
                }
            }
        } else {
            None
        };

        let mut mic_guard = None;
        let mic_pipe = if cfg.record_mic {
            match start_mic_capture(cfg.mic_device_id.as_deref(), clock.clone()) {
                Ok((guard, cons, rate)) => {
                    mic_guard = Some(guard);
                    Some((cons, rate))
                }
                Err(err) => {
                    log::warn!("麦克风启动失败，降级为无麦克风录制: {err:#}");
                    None
                }
            }
        } else {
            None
        };

        let mixer = if sys_pipe.is_some() || mic_pipe.is_some() {
            Some(RealtimeAudioMixer::spawn(
                clock.clone(),
                sys_pipe,
                mic_pipe,
                encoder.clone(),
            )?)
        } else {
            None
        };

        // 监听目标窗口被用户关闭事件，自动安全封包不丢稿
        let target_closed = Arc::new(AtomicBool::new(false));
        let closed_flag = target_closed.clone();
        let closed_tx = notify_tx.clone();
        item.Closed(&TypedEventHandler::new(move |_, _| {
            closed_flag.store(true, Ordering::Release);
            let _ = closed_tx.try_send(ExternalCommand::TargetWindowClosed);
            Ok(())
        }))?;

        let initial_item_size = item.Size()?;
        let tracked_pool_size = Arc::new(Mutex::new(initial_item_size));

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            initial_item_size,
        )
        .context("创建 Direct3D11CaptureFramePool 失败")?;

        let capture_session = frame_pool
            .CreateCaptureSession(&item)
            .context("创建 GraphicsCaptureSession 失败")?;
        // 尽量关闭 Windows 黄色录屏外框（Win11 支持免额外权限关闭）
        let _ = capture_session.SetIsBorderRequired(false);
        let _ = capture_session.SetIsCursorCaptureEnabled(true);

        struct SendWinRtDevice(IDirect3DDevice);
        unsafe impl Send for SendWinRtDevice {}

        let winrt_dev_for_cb = SendWinRtDevice(winrt_device.clone());
        let clock_for_cb = clock.clone();
        let enc_for_cb = encoder.clone();
        let pool_size_for_cb = tracked_pool_size.clone();

        frame_pool.FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, _>::new(
            move |pool_opt, _| {
                let _ = &winrt_dev_for_cb;
                let Some(pool) = pool_opt.as_ref() else {
                    return Ok(());
                };
                let Ok(frame) = pool.TryGetNextFrame() else {
                    return Ok(());
                };

                // 检测被录制的窗口是否在录制中途发生了拉伸变形（Resize），动态重建捕获缓冲池
                if let Ok(content_size) = frame.ContentSize() {
                    let mut current_size = pool_size_for_cb.lock();
                    if content_size.Width > 0
                        && content_size.Height > 0
                        && (content_size.Width != current_size.Width
                            || content_size.Height != current_size.Height)
                    {
                        *current_size = content_size;
                        let _ = pool.Recreate(
                            &winrt_dev_for_cb.0,
                            DirectXPixelFormat::B8G8R8A8UIntNormalized,
                            2,
                            content_size,
                        );
                    }
                }

                let Ok(rel_time) = frame.SystemRelativeTime() else {
                    return Ok(());
                };
                // TimeSpan.Duration 单位为 100ns
                let raw_hw_ns = (rel_time.Duration.max(0) as u64) * 100;
                let Some(pts_ns) = clock_for_cb.map_video_hw_pts_ns(raw_hw_ns) else {
                    return Ok(()); // 暂停期间直接丢弃，零编码开销
                };

                let Ok(surface) = frame.Surface() else {
                    return Ok(());
                };
                let Ok(dxgi_access): windows_core::Result<IDirect3DDxgiInterfaceAccess> =
                    surface.cast()
                else {
                    return Ok(());
                };
                let tex: ID3D11Texture2D = unsafe { dxgi_access.GetInterface()? };

                if let Err(err) = enc_for_cb.write_gpu_video_frame(&tex, crop_box, pts_ns) {
                    log::warn!("GPU 帧硬件编码失败: {err:#}");
                }
                Ok(())
            },
        ))?;

        capture_session
            .StartCapture()
            .context("启动 Windows.Graphics.Capture 失败")?;

        Ok(Self {
            clock,
            encoder,
            frame_pool,
            capture_session,
            _capture_item: item,
            mixer,
            wasapi: wasapi_guard,
            _mic: mic_guard,
            target_closed,
        })
    }
}

impl RecordingController for WinWgcRecordingSession {
    fn pause(&mut self) -> anyhow::Result<()> {
        self.clock.pause();
        Ok(())
    }

    fn resume(&mut self) -> anyhow::Result<()> {
        self.clock.resume();
        Ok(())
    }

    fn stop(mut self: Box<Self>) -> anyhow::Result<PathBuf> {
        self.clock.stop();
        let _ = self.capture_session.Close();
        let _ = self.frame_pool.Close();
        if let Some(mut wasapi) = self.wasapi.take() {
            wasapi.stop();
        }
        if let Some(mut mixer) = self.mixer.take() {
            mixer.stop();
        }
        self._mic = None;
        self.encoder.finalize()
    }

    fn clock(&self) -> Arc<RecordingClock> {
        self.clock.clone()
    }

    fn take_target_closed_event(&mut self) -> bool {
        self.target_closed.swap(false, Ordering::AcqRel)
    }
}

fn create_d3d11_devices() -> anyhow::Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;

        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            flags,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .context("创建硬件 D3D11 设备失败")?;

        let d3d_device = device.ok_or_else(|| anyhow!("D3D11Device 为空"))?;
        let d3d_context = context.ok_or_else(|| anyhow!("D3D11DeviceContext 为空"))?;
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)?;
        let winrt_device: IDirect3DDevice = inspectable.cast()?;

        Ok((d3d_device, d3d_context, winrt_device))
    }
}

fn create_capture_item_and_crop(
    target: &CaptureTarget,
) -> anyhow::Result<(GraphicsCaptureItem, Option<RECT>)> {
    unsafe {
        let class_name = HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureItem");
        let interop: IGraphicsCaptureItemInterop = RoGetActivationFactory(&class_name)
            .context("获取 IGraphicsCaptureItemInterop 工厂失败")?;

        match *target {
            CaptureTarget::Window { window_id, .. } => {
                let hwnd = HWND(window_id as usize as *mut core::ffi::c_void);
                let item: GraphicsCaptureItem = interop
                    .CreateForWindow(hwnd)
                    .context("为目标窗口创建 GraphicsCaptureItem 失败（窗口可能已关闭）")?;
                Ok((item, None))
            }
            CaptureTarget::Display { display_id, .. } => {
                let hmon = resolve_hmonitor(display_id);
                let item: GraphicsCaptureItem = interop
                    .CreateForMonitor(hmon)
                    .context("为显示器创建 GraphicsCaptureItem 失败")?;
                Ok((item, None))
            }
            CaptureTarget::Region {
                display_id,
                x,
                y,
                width,
                height,
            } => {
                let hmon = resolve_hmonitor(display_id);
                let item: GraphicsCaptureItem = interop
                    .CreateForMonitor(hmon)
                    .context("为矩形选区所在显示器创建 GraphicsCaptureItem 失败")?;
                let SizeInt32 {
                    Width: mon_w,
                    Height: mon_h,
                } = item.Size()?;
                let left = x.clamp(0, (mon_w - 2).max(0));
                let top = y.clamp(0, (mon_h - 2).max(0));
                let right = (left + width as i32).min(mon_w);
                let bottom = (top + height as i32).min(mon_h);
                Ok((
                    item,
                    Some(RECT {
                        left,
                        top,
                        right,
                        bottom,
                    }),
                ))
            }
        }
    }
}

fn resolve_hmonitor(display_index_or_id: u32) -> HMONITOR {
    struct MonList(Vec<HMONITOR>);
    unsafe extern "system" fn mon_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        lparam: LPARAM,
    ) -> windows_core::BOOL {
        unsafe {
            let list = &mut *(lparam.0 as *mut MonList);
            list.0.push(hmon);
            windows_core::BOOL(1)
        }
    }

    let mut list = MonList(Vec::new());
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(mon_proc),
            LPARAM(&mut list as *mut MonList as isize),
        );
        list.0
            .get(display_index_or_id as usize)
            .copied()
            .unwrap_or_else(|| {
                MonitorFromPoint(
                    windows::Win32::Foundation::POINT { x: 0, y: 0 },
                    MONITOR_DEFAULTTOPRIMARY,
                )
            })
    }
}
