use crate::capture::mic::{ActiveMicCapture, start_mic_capture};
use crate::config::recommended_video_bitrate;
use crate::media::clock::RecordingClock;
use crate::media::heartbeat::VideoHeartbeat;
use crate::media::encoder::{EncoderInitParams, TARGET_AUDIO_CHANNELS, TARGET_AUDIO_SAMPLE_RATE};
use crate::media::macos_avwriter::{MacAvAssetHardwareEncoder, cmtime_from_ns};
use crate::media::mixer::{AudioInputProducer, AudioMeter, RealtimeAudioMixer, create_audio_pipe};
use crate::state::{
    CaptureEnd, CaptureTarget, ExternalCommand, RecordSessionConfig, RecordingController,
};
use anyhow::{Context, anyhow};
use block2::RcBlock;
use crossbeam_channel::Sender;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
use objc2_foundation::{NSArray, NSError, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamErrorCode, SCStreamErrorDomain, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

#[repr(C)]
struct CoreAudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut core::ffi::c_void,
}

#[repr(C)]
struct CoreAudioBufferList2 {
    number_buffers: u32,
    buffers: [CoreAudioBuffer; 2],
}

pub struct MacSckRecordingSession {
    clock: Arc<RecordingClock>,
    encoder: Arc<MacAvAssetHardwareEncoder>,
    heartbeat: Option<VideoHeartbeat>,
    sc_stream: Retained<SCStream>,
    sc_output: Retained<SckSampleHandler>,
    _sc_delegate: Retained<SckStopDelegate>,
    mixer: Option<RealtimeAudioMixer>,
    _mic: Option<ActiveMicCapture>,
    has_system_audio: bool,
}

// SAFETY: `SCStream` 内部通过 GCD 串行队列线程安全管理回调，外部仅在受控生命周期内启动与停止。
unsafe impl Send for MacSckRecordingSession {}

impl MacSckRecordingSession {
    pub fn start(
        cfg: RecordSessionConfig,
        notify_tx: Sender<ExternalCommand>,
    ) -> anyhow::Result<Self> {
        // 选区期间权限或目标窗口可能发生变化。先确认可采集，再创建输出文件。
        if let Some(error) = crate::state::authorization::capture_permission_error(
            cfg.record_mic,
            crate::platform::macos::Permission::Screen.is_granted(),
            !cfg.record_mic || crate::platform::macos::Permission::Microphone.is_granted(),
        ) {
            anyhow::bail!(error);
        }
        let content = query_shareable_content_blocking()?;
        let filter = build_sc_filter(&content, &cfg.target, &cfg.excluded_window_ids)?;
        if cfg.record_mic && !crate::platform::macos::Permission::Microphone.is_granted() {
            anyhow::bail!("麦克风权限已失效，请重新开启麦克风或关闭麦克风录制。");
        }
        let (canvas_w, canvas_h) = cfg.target.aligned_canvas_size();
        let enable_audio = cfg.record_system_audio || cfg.record_mic;

        let encoder = Arc::new(MacAvAssetHardwareEncoder::new(EncoderInitParams {
            output_path: cfg.output_path.clone(),
            canvas_width: canvas_w,
            canvas_height: canvas_h,
            fps: cfg.fps,
            video_bitrate: recommended_video_bitrate(canvas_w, canvas_h, cfg.fps),
            enable_audio,
        })?);

        let clock = Arc::new(RecordingClock::for_capture());
        let heartbeat = if matches!(cfg.target, CaptureTarget::Window { .. }) {
            Some(encoder.start_heartbeat(clock.clone())?)
        } else {
            None
        };

        let (sys_prod_opt, sys_cons_opt) = if cfg.record_system_audio {
            let (prod, cons) = create_audio_pipe(TARGET_AUDIO_SAMPLE_RATE);
            (
                Some(Arc::new(Mutex::new(prod))),
                Some((cons, TARGET_AUDIO_SAMPLE_RATE)),
            )
        } else {
            (None, None)
        };

        let mut mic_guard = None;
        let mic_cons_opt = if cfg.record_mic {
            match start_mic_capture(cfg.mic_device_id.as_deref(), clock.clone()) {
                Ok((guard, cons, rate)) => {
                    mic_guard = Some(guard);
                    Some((cons, rate))
                }
                Err(err) => {
                    log::warn!("macOS 麦克风开启失败，降级继续录制: {err:#}");
                    None
                }
            }
        } else {
            None
        };

        let mixer = if sys_cons_opt.is_some() || mic_cons_opt.is_some() {
            Some(RealtimeAudioMixer::spawn(
                clock.clone(),
                sys_cons_opt,
                mic_cons_opt,
                encoder.clone(),
            )?)
        } else {
            None
        };

        let delegate = SckStopDelegate::new(StopDelegateIvars {
            clock: Arc::downgrade(&clock),
            is_window: matches!(cfg.target, CaptureTarget::Window { .. }),
            notify_tx,
        });
        let output = SckSampleHandler::new(clock.clone(), encoder.clone(), sys_prod_opt);

        let sc_stream = unsafe {
            let stream_cfg = SCStreamConfiguration::new();
            stream_cfg.setWidth(canvas_w as usize);
            stream_cfg.setHeight(canvas_h as usize);
            stream_cfg.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            stream_cfg.setShowsCursor(true);
            stream_cfg.setMinimumFrameInterval(cmtime_from_ns(1_000_000_000 / cfg.fps.max(1) as u64));

            if let CaptureTarget::Region {
                display_id,
                x,
                y,
                width,
                height,
            } = cfg.target
            {
                // sourceRect uses display-local points. The output canvas stays in pixels.
                let (_, _, scale) = crate::platform::macos::query_display_physical_metrics(
                    display_id as u32, 1, 1,
                );
                let scale = f64::from(scale);
                stream_cfg.setSourceRect(CGRect {
                    origin: CGPoint {
                        x: x as f64 / scale,
                        y: y as f64 / scale,
                    },
                    size: CGSize {
                        width: width as f64 / scale,
                        height: height as f64 / scale,
                    },
                });
            }

            if cfg.record_system_audio {
                stream_cfg.setCapturesAudio(true);
                stream_cfg.setSampleRate(TARGET_AUDIO_SAMPLE_RATE as isize);
                stream_cfg.setChannelCount(TARGET_AUDIO_CHANNELS as isize);
                stream_cfg.setExcludesCurrentProcessAudio(true);
            }

            let delegate_proto = ProtocolObject::from_ref(&*delegate);
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &stream_cfg,
                Some(delegate_proto),
            );

            let out_proto = ProtocolObject::from_ref(&*output);
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    out_proto,
                    SCStreamOutputType::Screen,
                    None,
                )
                .map_err(|e| anyhow!("挂载屏幕捕获输出失败: {}", e.localizedDescription()))?;

            if cfg.record_system_audio {
                stream
                    .addStreamOutput_type_sampleHandlerQueue_error(
                        out_proto,
                        SCStreamOutputType::Audio,
                        None,
                    )
                    .map_err(|e| anyhow!("挂载系统内录音频输出失败: {}", e.localizedDescription()))?;
            }

            let (start_tx, start_rx) = crossbeam_channel::bounded::<anyhow::Result<()>>(1);
            let start_cb = RcBlock::new(move |err: *mut NSError| {
                let res = if let Some(err_ref) = err.as_ref() {
                    Err(anyhow!(
                        "ScreenCaptureKit 启动失败（请检查系统设置中的屏幕录制权限）: {}",
                        err_ref.localizedDescription()
                    ))
                } else {
                    Ok(())
                };
                let _ = start_tx.try_send(res);
            });
            stream.startCaptureWithCompletionHandler(Some(&start_cb));
            start_rx
                .recv_timeout(Duration::from_secs(5))
                .context("等待 ScreenCaptureKit 启动超时")??;

            stream
        };

        Ok(Self {
            clock,
            encoder,
            heartbeat,
            sc_stream,
            sc_output: output,
            _sc_delegate: delegate,
            mixer,
            _mic: mic_guard,
            has_system_audio: cfg.record_system_audio,
        })
    }
}

impl RecordingController for MacSckRecordingSession {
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
        self.heartbeat = None;
        unsafe {
            let out_proto = ProtocolObject::from_ref(&*self.sc_output);
            let _ = self
                .sc_stream
                .removeStreamOutput_type_error(out_proto, SCStreamOutputType::Screen);
            if self.has_system_audio {
                let _ = self
                    .sc_stream
                    .removeStreamOutput_type_error(out_proto, SCStreamOutputType::Audio);
            }

            let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(1);
            let stop_cb = RcBlock::new(move |_err: *mut NSError| {
                let _ = stop_tx.try_send(());
            });
            self.sc_stream.stopCaptureWithCompletionHandler(Some(&stop_cb));
            let _ = stop_rx.recv_timeout(Duration::from_secs(2));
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

    fn audio_meter(&self) -> Option<&AudioMeter> {
        self.mixer.as_ref().map(RealtimeAudioMixer::meter)
    }
}

fn query_shareable_content_blocking() -> anyhow::Result<Retained<SCShareableContent>> {
    struct SendShareable(Retained<SCShareableContent>);
    unsafe impl Send for SendShareable {}

    let (tx, rx) = crossbeam_channel::bounded::<anyhow::Result<SendShareable>>(1);
    let handler = RcBlock::new(
        move |content_ptr: *mut SCShareableContent, err_ptr: *mut NSError| {
            let res = unsafe {
                if let Some(err) = err_ptr.as_ref() {
                    Err(anyhow!(
                        "获取屏幕共享权限失败: {}",
                        err.localizedDescription()
                    ))
                } else if let Some(retained) = Retained::retain(content_ptr) {
                    Ok(SendShareable(retained))
                } else {
                    Err(anyhow!("SCShareableContent 返回为空"))
                }
            };
            let _ = tx.try_send(res);
        },
    );

    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            true,
            &handler,
        );
    }

    let wrapped = rx
        .recv_timeout(Duration::from_secs(5))
        .context("查询 macOS SCShareableContent 超时")??;
    Ok(wrapped.0)
}

fn build_sc_filter(
    content: &SCShareableContent,
    target: &CaptureTarget,
    excluded_window_ids: &[u64],
) -> anyhow::Result<Retained<SCContentFilter>> {
    unsafe {
        match *target {
            CaptureTarget::Window { window_id, .. } => {
                let windows = content.windows();
                let sc_win = windows
                    .into_iter()
                    .find(|w| w.windowID() as u64 == window_id)
                    .ok_or_else(|| anyhow!("未找到目标录制窗口（可能已被关闭或最小化）"))?;
                Ok(SCContentFilter::initWithDesktopIndependentWindow(
                    SCContentFilter::alloc(),
                    &sc_win,
                ))
            }
            CaptureTarget::Display { display_id, .. }
            | CaptureTarget::Region { display_id, .. } => {
                let displays = content.displays();
                let sc_disp = displays
                    .iter()
                    .find(|d| u64::from(d.displayID()) == display_id)
                    .ok_or_else(|| anyhow!("所选显示器已断开"))?;

                let mut excluded_vec: Vec<Retained<SCWindow>> = Vec::new();
                for win in content.windows() {
                    let id = u64::from(win.windowID());
                    if id != 0 && excluded_window_ids.contains(&id) {
                        excluded_vec.push(win);
                    }
                }
                let refs: Vec<&SCWindow> = excluded_vec.iter().map(|w| &**w).collect();
                let excluded_arr = NSArray::from_slice(&refs);

                Ok(SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &sc_disp,
                    &excluded_arr,
                ))
            }
        }
    }
}

struct SampleHandlerIvars {
    clock: Arc<RecordingClock>,
    encoder: Arc<MacAvAssetHardwareEncoder>,
    sys_audio_producer: Option<Arc<Mutex<AudioInputProducer>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = SampleHandlerIvars]
    struct SckSampleHandler;

    unsafe impl NSObjectProtocol for SckSampleHandler {}

    unsafe impl SCStreamOutput for SckSampleHandler {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output_sample_buffer_of_type(
            &self,
            _stream: &SCStream,
            sample_buffer: &CMSampleBuffer,
            buffer_type: SCStreamOutputType,
        ) {
            let ivars = self.ivars();
            if buffer_type == SCStreamOutputType::Screen {
                let Some(image_buf) = (unsafe { sample_buffer.image_buffer() }) else {
                    return;
                };
                let cm_pts = unsafe { sample_buffer.presentation_time_stamp() };
                if cm_pts.timescale <= 0 {
                    return;
                }
                let raw_ns = ((cm_pts.value.max(0) as u128) * 1_000_000_000
                    / (cm_pts.timescale as u128)) as u64;
                let Some(pts_ns) = ivars.clock.map_video_hw_pts_ns(raw_ns) else {
                    return;
                };
                let _ = ivars.encoder.write_cv_pixel_buffer(&image_buf, pts_ns);
            } else if buffer_type == SCStreamOutputType::Audio
                && let Some(ref prod_arc) = ivars.sys_audio_producer
            {
                push_sck_audio_sample_buffer(sample_buffer, prod_arc, &ivars.clock);
            }
        }
    }
);

impl SckSampleHandler {
    fn new(
        clock: Arc<RecordingClock>,
        encoder: Arc<MacAvAssetHardwareEncoder>,
        sys_audio_producer: Option<Arc<Mutex<AudioInputProducer>>>,
    ) -> Retained<Self> {
        let this = Self::alloc().set_ivars(SampleHandlerIvars {
            clock,
            encoder,
            sys_audio_producer,
        });
        unsafe { msg_send![super(this), init] }
    }
}

fn push_sck_audio_sample_buffer(
    sample_buffer: &CMSampleBuffer,
    prod_arc: &Arc<Mutex<AudioInputProducer>>,
    clock: &RecordingClock,
) {
    if !clock.is_running() {
        return;
    }
    unsafe {
        let mut block_buf_ptr: *mut objc2_core_media::CMBlockBuffer = std::ptr::null_mut();
        let mut abl = CoreAudioBufferList2 {
            number_buffers: 0,
            buffers: [
                CoreAudioBuffer {
                    number_channels: 0,
                    data_byte_size: 0,
                    data: std::ptr::null_mut(),
                },
                CoreAudioBuffer {
                    number_channels: 0,
                    data_byte_size: 0,
                    data: std::ptr::null_mut(),
                },
            ],
        };

        let status = sample_buffer.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            &mut abl as *mut _ as *mut _,
            std::mem::size_of::<CoreAudioBufferList2>(),
            None,
            None,
            0,
            &mut block_buf_ptr,
        );
        if status != 0 {
            return;
        }

        let mut prod = prod_arc.lock();
        if abl.number_buffers == 1 && !abl.buffers[0].data.is_null() {
            let count = abl.buffers[0].data_byte_size as usize / 4;
            let ch = abl.buffers[0].number_channels.max(1) as u16;
            let samples = std::slice::from_raw_parts(abl.buffers[0].data as *const f32, count);
            prod.push_interleaved_f32(samples, ch, clock);
        } else if abl.number_buffers >= 2
            && !abl.buffers[0].data.is_null()
            && !abl.buffers[1].data.is_null()
        {
            // ScreenCaptureKit 默认返回双平面 (Non-interleaved Planar Float32: Left + Right)
            let frames = (abl.buffers[0].data_byte_size.min(abl.buffers[1].data_byte_size)
                as usize)
                / 4;
            let left = std::slice::from_raw_parts(abl.buffers[0].data as *const f32, frames);
            let right = std::slice::from_raw_parts(abl.buffers[1].data as *const f32, frames);
            let mut interleaved = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                interleaved.push(left[i]);
                interleaved.push(right[i]);
            }
            prod.push_interleaved_f32(&interleaved, 2, clock);
        }

        if !block_buf_ptr.is_null() {
            let _ = objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new_unchecked(
                block_buf_ptr,
            ));
        }
    }
}

struct StopDelegateIvars {
    clock: Weak<RecordingClock>,
    is_window: bool,
    notify_tx: Sender<ExternalCommand>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = StopDelegateIvars]
    struct SckStopDelegate;

    unsafe impl NSObjectProtocol for SckStopDelegate {}

    unsafe impl SCStreamDelegate for SckStopDelegate {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop_with_error(&self, _stream: &SCStream, error: &NSError) {
            let ivars = self.ivars();
            let reason = if ivars.is_window
                && &*error.domain() == unsafe { SCStreamErrorDomain }
                && SCStreamErrorCode(error.code()) == SCStreamErrorCode::NoCaptureSource
            {
                CaptureEnd::WindowClosed
            } else {
                CaptureEnd::Failed(format!("{} ({})", error.localizedDescription(), error.code()))
            };
            let _ = ivars.notify_tx.try_send(ExternalCommand::CaptureEnded {
                clock: ivars.clock.clone(),
                reason,
            });
        }
    }
);

impl SckStopDelegate {
    fn new(ivars: StopDelegateIvars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        unsafe { msg_send![super(this), init] }
    }
}
