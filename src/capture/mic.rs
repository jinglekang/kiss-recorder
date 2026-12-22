use crate::media::clock::RecordingClock;
use crate::media::mixer::{AudioInputProducer, create_audio_pipe};
use crate::state::AudioDeviceEntry;
use anyhow::{Context, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, DeviceId, SampleFormat, Stream};
use std::str::FromStr;
use std::sync::Arc;

/// 枚举当前系统所有可用的麦克风输入设备（供“高级设置”下拉列表展示，平时无需改动）
pub fn enumerate_mic_devices() -> Vec<AudioDeviceEntry> {
    let host = cpal::default_host();
    let default_id = host.default_input_device().and_then(|d| d.id().ok());

    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };

    let mut entries = Vec::new();
    for dev in devices {
        let Ok(id) = dev.id() else {
            continue;
        };
        let is_default = default_id.as_ref() == Some(&id);
        let name = dev.to_string();
        entries.push(AudioDeviceEntry {
            id: id.to_string(),
            name,
            is_default,
        });
    }
    entries
}

/// 枚举系统输出扬声器设备（供高级设置展示系统声音来源）
pub fn enumerate_system_output_devices() -> Vec<AudioDeviceEntry> {
    // ScreenCaptureKit captures the system mix without an output endpoint selector.
    if cfg!(target_os = "macos") {
        return Vec::new();
    }
    let host = cpal::default_host();
    let default_id = host.default_output_device().and_then(|d| d.id().ok());

    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };

    let mut entries = Vec::new();
    for dev in devices {
        let Ok(id) = dev.id() else {
            continue;
        };
        let is_default = default_id.as_ref() == Some(&id);
        let name = dev.to_string();
        entries.push(AudioDeviceEntry {
            id: id.to_string(),
            name,
            is_default,
        });
    }
    entries
}

fn select_input_device(preferred_id: Option<&str>) -> anyhow::Result<Device> {
    let host = cpal::default_host();
    if let Some(id_str) = preferred_id
        && let Ok(parsed_id) = DeviceId::from_str(id_str)
        && let Some(device) = host.device_by_id(&parsed_id)
    {
        return Ok(device);
    }
    // KISS 静默回退：未指定或之前选中的外设已断开时，自动使用系统当前默认麦克风
    host.default_input_device()
        .ok_or_else(|| anyhow!("未检测到可用的系统默认麦克风输入设备"))
}

/// 活跃的麦克风采集流句柄（Drop 时自动停止底层音频线程）
pub struct ActiveMicCapture {
    _stream: Stream,
}

/// 启动麦克风实时无锁采集，返回流守卫与 `(rtrb::Consumer<f32>, sample_rate)` 供 `RealtimeAudioMixer` 消费
pub fn start_mic_capture(
    preferred_device_id: Option<&str>,
    clock: Arc<RecordingClock>,
) -> anyhow::Result<(ActiveMicCapture, rtrb::Consumer<f32>, u32)> {
    let device = select_input_device(preferred_device_id)?;
    let supported_cfg = device
        .default_input_config()
        .context("无法读取麦克风默认采样格式")?;

    let sample_rate = supported_cfg.sample_rate();
    let channels = supported_cfg.channels();
    let sample_format = supported_cfg.sample_format();
    let stream_cfg = supported_cfg.into();

    let (producer, consumer) = create_audio_pipe(sample_rate);
    let stream = build_typed_input_stream(&device, &stream_cfg, sample_format, channels, producer, clock)?;
    stream.play().context("启动麦克风音频流失败")?;

    Ok((ActiveMicCapture { _stream: stream }, consumer, sample_rate))
}

fn build_typed_input_stream(
    device: &Device,
    config: &cpal::StreamConfig,
    sample_format: SampleFormat,
    channels: u16,
    mut producer: AudioInputProducer,
    clock: Arc<RecordingClock>,
) -> anyhow::Result<Stream> {
    let err_fn = |err| log::warn!("microphone stream error: {err}");

    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            config.clone(),
            move |data: &[f32], _| {
                producer.push_interleaved_f32(data, channels, &clock);
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => {
            let mut scratch = Vec::new();
            device.build_input_stream(
                config.clone(),
                move |data: &[i16], _| {
                    if !clock.is_running() {
                        return;
                    }
                    scratch.clear();
                    scratch.extend(data.iter().map(|&s| s as f32 / 32768.0));
                    producer.push_interleaved_f32(&scratch, channels, &clock);
                },
                err_fn,
                None,
            )?
        }
        SampleFormat::U16 => {
            let mut scratch = Vec::new();
            device.build_input_stream(
                config.clone(),
                move |data: &[u16], _| {
                    if !clock.is_running() {
                        return;
                    }
                    scratch.clear();
                    scratch.extend(data.iter().map(|&s| (s as f32 - 32768.0) / 32768.0));
                    producer.push_interleaved_f32(&scratch, channels, &clock);
                },
                err_fn,
                None,
            )?
        }
        other => {
            return Err(anyhow!("暂不支持的麦克风采样位深格式: {other:?}"));
        }
    };

    Ok(stream)
}
