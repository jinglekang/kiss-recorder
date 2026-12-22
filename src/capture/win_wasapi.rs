use crate::media::clock::RecordingClock;
use crate::media::mixer::{AudioInputProducer, create_audio_pipe};
use anyhow::{Context, anyhow};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;

const WAVE_FORMAT_IEEE_FLOAT: u32 = 0x0003;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows_core::HSTRING;

// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: 00000003-0000-0010-8000-00aa00389b71
const SUBTYPE_IEEE_FLOAT: windows_core::GUID =
    windows_core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

pub struct WinWasapiLoopback {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WinWasapiLoopback {
    /// 启动免虚拟声卡的 Windows 系统声音内录（默认扬声器或指定输出设备 Loopback）
    pub fn start(
        preferred_endpoint_id: Option<&str>,
        clock: Arc<RecordingClock>,
    ) -> anyhow::Result<(Self, rtrb::Consumer<f32>, u32)> {
        let (init_tx, init_rx) = crossbeam_channel::bounded::<anyhow::Result<u32>>(1);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();
        let endpoint_opt = preferred_endpoint_id.map(str::to_owned);

        // 先按 48kHz 预留环形缓冲，初始化完成后以实际设备采样率返回给混音重采样器
        let (mut producer, consumer) = create_audio_pipe(48_000);

        let worker = thread::Builder::new()
            .name("kiss-wasapi-loopback".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let run_res = run_wasapi_loop(
                    endpoint_opt.as_deref(),
                    &clock,
                    &mut producer,
                    &stop_clone,
                    &init_tx,
                );
                if let Err(err) = run_res {
                    let _ = init_tx.try_send(Err(err));
                }
                CoUninitialize();
            })?;

        let sample_rate = init_rx
            .recv_timeout(Duration::from_secs(3))
            .context("等待 WASAPI 系统内录初始化超时")??;

        Ok((
            Self {
                stop_flag,
                worker: Some(worker),
            },
            consumer,
            sample_rate,
        ))
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WinWasapiLoopback {
    fn drop(&mut self) {
        self.stop();
    }
}

unsafe fn resolve_render_endpoint(
    enumerator: &IMMDeviceEnumerator,
    preferred_id: Option<&str>,
) -> anyhow::Result<IMMDevice> {
    unsafe {
        if let Some(raw_id) = preferred_id {
            let endpoint_id = raw_id.strip_prefix("wasapi:").unwrap_or(raw_id);
            let h_id = HSTRING::from(endpoint_id);
            if let Ok(dev) = enumerator.GetDevice(&h_id) {
                return Ok(dev);
            }
        }
        // KISS 回退：默认使用系统当前控制台默认播放终端
        enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("未找到系统默认扬声器输出设备")
    }
}

unsafe fn run_wasapi_loop(
    preferred_id: Option<&str>,
    clock: &RecordingClock,
    producer: &mut AudioInputProducer,
    stop_flag: &AtomicBool,
    init_tx: &crossbeam_channel::Sender<anyhow::Result<u32>>,
) -> anyhow::Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("创建 IMMDeviceEnumerator 失败")?;
        let device = resolve_render_endpoint(&enumerator, preferred_id)?;
        let audio_client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .context("激活 WASAPI IAudioClient 失败")?;

        let mix_fmt_ptr: *mut WAVEFORMATEX = audio_client
            .GetMixFormat()
            .context("读取系统混音格式失败")?;
        if mix_fmt_ptr.is_null() {
            return Err(anyhow!("系统返回空 WAVEFORMATEX"));
        }

        let mix_fmt = &*mix_fmt_ptr;
        let sample_rate = mix_fmt.nSamplesPerSec;
        let channels = mix_fmt.nChannels;
        let bits_per_sample = mix_fmt.wBitsPerSample;
        let is_float = is_wave_format_float(mix_fmt);

        // 40ms 缓冲（100ns 单位 = 400_000）
        let init_res = audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            400_000,
            0,
            mix_fmt_ptr,
            None,
        );
        CoTaskMemFree(Some(mix_fmt_ptr as *const _));
        init_res.context("初始化 WASAPI Loopback 流失败")?;

        let capture_client: IAudioCaptureClient = audio_client
            .GetService()
            .context("获取 IAudioCaptureClient 失败")?;
        audio_client.Start().context("启动 WASAPI Loopback 失败")?;

        let _ = init_tx.send(Ok(sample_rate));

        let mut scratch = Vec::with_capacity(2048);
        while !stop_flag.load(Ordering::Acquire) && !clock.is_stopped() {
            let mut packet_frames = capture_client.GetNextPacketSize().unwrap_or(0);
            if packet_frames == 0 {
                thread::sleep(Duration::from_millis(4));
                continue;
            }

            while packet_frames > 0 {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;

                if capture_client
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                let total_samples = (num_frames as usize) * (channels as usize);
                scratch.clear();

                if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                    scratch.resize(total_samples, 0.0);
                } else if is_float && bits_per_sample == 32 {
                    let slice =
                        std::slice::from_raw_parts(data_ptr as *const f32, total_samples);
                    scratch.extend_from_slice(slice);
                } else if bits_per_sample == 16 {
                    let slice =
                        std::slice::from_raw_parts(data_ptr as *const i16, total_samples);
                    scratch.extend(slice.iter().map(|&v| v as f32 / 32768.0));
                } else {
                    scratch.resize(total_samples, 0.0);
                }

                let _ = capture_client.ReleaseBuffer(num_frames);
                producer.push_interleaved_f32(&scratch, channels, clock);

                packet_frames = capture_client.GetNextPacketSize().unwrap_or(0);
            }
        }

        let _ = audio_client.Stop();
        Ok(())
    }
}

unsafe fn is_wave_format_float(fmt: &WAVEFORMATEX) -> bool {
    if fmt.wFormatTag as u32 == WAVE_FORMAT_IEEE_FLOAT {
        return true;
    }
    if fmt.wFormatTag as u32 == WAVE_FORMAT_EXTENSIBLE {
        let ext = unsafe { &*(fmt as *const WAVEFORMATEX as *const WAVEFORMATEXTENSIBLE) };
        let sub = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(ext.SubFormat)) };
        return sub == SUBTYPE_IEEE_FLOAT;
    }
    false
}
