pub mod mic;

#[cfg(target_os = "macos")]
pub mod macos_sck;

#[cfg(target_os = "windows")]
pub mod win_wasapi;

#[cfg(target_os = "windows")]
pub mod win_wgc;

use crate::state::{ExternalCommand, RecordSessionConfig, RecordingController};
use crossbeam_channel::Sender;

/// 启动当前操作系统对应的原生屏幕采集与零拷贝硬件编码会话
pub fn start_recording_session(
    cfg: RecordSessionConfig,
    notify_tx: Sender<ExternalCommand>,
) -> anyhow::Result<Box<dyn RecordingController>> {
    #[cfg(target_os = "windows")]
    {
        let session = win_wgc::WinWgcRecordingSession::start(cfg, notify_tx)?;
        return Ok(Box::new(session));
    }

    #[cfg(target_os = "macos")]
    {
        let session = macos_sck::MacSckRecordingSession::start(cfg, notify_tx)?;
        return Ok(Box::new(session));
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let session = fallback_dev::FallbackRecordingSession::start(cfg, notify_tx)?;
        Ok(Box::new(session))
    }
}

/// 非 Win/Mac 开发机（如 Linux CI / 联调环境）的轻量保底会话，用于完整验证 UI 状态机、混音器与文件落盘流程
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
mod fallback_dev {
    use crate::capture::mic::{ActiveMicCapture, start_mic_capture};
    use crate::media::clock::RecordingClock;
    use crate::media::encoder::{AudioPcmChunk, AudioSink, prepare_output_file};
    use crate::media::mixer::{AudioMeter, RealtimeAudioMixer};
    use crate::state::{ExternalCommand, RecordSessionConfig, RecordingController};
    use crossbeam_channel::Sender;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct CountingAudioSink {
        frames: AtomicU64,
    }

    impl AudioSink for CountingAudioSink {
        fn write_audio_chunk(&self, chunk: AudioPcmChunk) -> anyhow::Result<()> {
            self.frames
                .fetch_add(chunk.frames as u64, Ordering::Relaxed);
            Ok(())
        }
    }

    pub struct FallbackRecordingSession {
        clock: Arc<RecordingClock>,
        output_path: PathBuf,
        mixer: Option<RealtimeAudioMixer>,
        _mic: Option<ActiveMicCapture>,
    }

    impl FallbackRecordingSession {
        pub fn start(
            cfg: RecordSessionConfig,
            _notify_tx: Sender<ExternalCommand>,
        ) -> anyhow::Result<Self> {
            prepare_output_file(&cfg.output_path)?;
            let clock = Arc::new(RecordingClock::new());

            let mut mic_guard = None;
            let mic_pipe = if cfg.record_mic {
                match start_mic_capture(cfg.mic_device_id.as_deref(), clock.clone()) {
                    Ok((guard, cons, rate)) => {
                        mic_guard = Some(guard);
                        Some((cons, rate))
                    }
                    Err(err) => {
                        log::warn!("开发预览模式未检测到麦克风: {err:#}");
                        None
                    }
                }
            } else {
                None
            };

            let sink = Arc::new(CountingAudioSink {
                frames: AtomicU64::new(0),
            });
            let mixer = if mic_pipe.is_some() {
                Some(RealtimeAudioMixer::spawn(
                    clock.clone(),
                    None,
                    mic_pipe,
                    sink,
                )?)
            } else {
                None
            };

            Ok(Self {
                clock,
                output_path: cfg.output_path,
                mixer,
                _mic: mic_guard,
            })
        }
    }

    impl RecordingController for FallbackRecordingSession {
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
            if let Some(mut mixer) = self.mixer.take() {
                mixer.stop();
            }
            self._mic = None;
            // 写入最小合法 ISO-BMFF ftyp 文件头供开发期流程验证
            let ftyp: [u8; 24] = [
                0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p', b'm', b'p', b'4', b'2', 0x00, 0x00,
                0x00, 0x00, b'm', b'p', b'4', b'2', b'i', b's', b'o', b'm',
            ];
            std::fs::write(&self.output_path, ftyp)?;
            Ok(self.output_path)
        }

        fn clock(&self) -> Arc<RecordingClock> {
            self.clock.clone()
        }

        fn audio_meter(&self) -> Option<&AudioMeter> {
            self.mixer.as_ref().map(RealtimeAudioMixer::meter)
        }
    }
}
