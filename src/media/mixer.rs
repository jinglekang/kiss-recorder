use crate::media::clock::RecordingClock;
use crate::media::encoder::{
    AudioPcmChunk, AudioSink, MIXER_CHUNK_FRAMES, TARGET_AUDIO_CHANNELS, TARGET_AUDIO_SAMPLE_RATE,
};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, FixedAsync, PolynomialDegree, Resampler};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const PIPE_MS: u64 = 400;
const CHUNK_NS: u64 = MIXER_CHUNK_FRAMES as u64 * 1_000_000_000 / TARGET_AUDIO_SAMPLE_RATE as u64;

/// 无锁音频环形缓冲区生产者（供系统内录回调或 `cpal` 麦克风实时线程无阻塞写入）
pub struct AudioInputProducer {
    producer: rtrb::Producer<f32>,
    sample_rate: u32,
}

impl AudioInputProducer {
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 将任意声道数的原始 `f32` 音频采样归一化为双声道交错 `[L, R]` 并无锁推入队列。
    /// 若当前处于暂停状态则直接静默丢弃，保证暂停恢复后无陈旧残留音频。
    pub fn push_interleaved_f32(
        &mut self,
        samples: &[f32],
        channels: u16,
        clock: &RecordingClock,
    ) {
        if !clock.is_running() || channels == 0 || samples.is_empty() {
            return;
        }
        let ch = channels as usize;
        let in_frames = samples.len() / ch;
        // 保证每次成对写入 [L, R]，不破坏交错对齐
        let max_frames = self.producer.slots() / 2;
        let frames_to_write = in_frames.min(max_frames);

        for frame_idx in 0..frames_to_write {
            let base = frame_idx * ch;
            let (left, right) = if ch == 1 {
                let mono = samples[base];
                (mono, mono)
            } else {
                (samples[base], samples[base + 1])
            };
            let _ = self.producer.push(left);
            let _ = self.producer.push(right);
        }
    }
}

/// 单路输入流通道（含无锁消费者与按需启用的 `rubato` 重采样器）
struct MixerSourceChannel {
    consumer: rtrb::Consumer<f32>,
    resampler: Option<ResamplerState>,
}

struct ResamplerState {
    engine: Async<f32>,
    in_storage: Vec<f32>,
}

impl MixerSourceChannel {
    fn new(consumer: rtrb::Consumer<f32>, source_sample_rate: u32) -> anyhow::Result<Self> {
        let resampler = if source_sample_rate == TARGET_AUDIO_SAMPLE_RATE {
            None
        } else {
            let ratio = TARGET_AUDIO_SAMPLE_RATE as f64 / source_sample_rate.max(8_000) as f64;
            let engine = Async::<f32>::new_poly(
                ratio,
                1.1,
                PolynomialDegree::Cubic,
                MIXER_CHUNK_FRAMES,
                TARGET_AUDIO_CHANNELS as usize,
                FixedAsync::Output,
            )?;
            let max_in = engine.input_frames_max().max(1);
            let in_storage = vec![0.0f32; max_in * (TARGET_AUDIO_CHANNELS as usize)];
            Some(ResamplerState { engine, in_storage })
        };

        Ok(Self {
            consumer,
            resampler,
        })
    }

    /// 清空暂停临界区残留数据
    fn drain(&mut self) {
        if let Some(rs) = &mut self.resampler {
            rs.engine.reset();
        }
        let available = self.consumer.slots() & !1;
        if available > 0
            && let Ok(chunk) = self.consumer.read_chunk(available)
        {
            chunk.commit_all();
        }
    }

    /// 拉取固定 10ms（480 帧 = 960 个双声道采样）的 48kHz 数据，不足部分自动补静音零帧
    fn pull_48k_stereo_chunk(&mut self, dst_960: &mut [f32]) {
        debug_assert_eq!(dst_960.len(), MIXER_CHUNK_FRAMES * 2);
        match &mut self.resampler {
            None => {
                pull_exact_or_zero_pad(&mut self.consumer, dst_960);
            }
            Some(rs) => {
                let ch = TARGET_AUDIO_CHANNELS as usize;
                let needed_in_frames = rs.engine.input_frames_next();
                let needed_in_samples = needed_in_frames * ch;
                if rs.in_storage.len() < needed_in_samples {
                    rs.in_storage.resize(needed_in_samples, 0.0);
                }
                let in_slice_raw = &mut rs.in_storage[..needed_in_samples];
                pull_exact_or_zero_pad(&mut self.consumer, in_slice_raw);

                let Ok(in_adapter) =
                    InterleavedSlice::new(in_slice_raw, ch, needed_in_frames)
                else {
                    dst_960.fill(0.0);
                    return;
                };
                let Ok(mut out_adapter) =
                    InterleavedSlice::new_mut(dst_960, ch, MIXER_CHUNK_FRAMES)
                else {
                    dst_960.fill(0.0);
                    return;
                };

                if rs
                    .engine
                    .process_into_buffer(&in_adapter, &mut out_adapter, None)
                    .is_err()
                {
                    dst_960.fill(0.0);
                }
            }
        }
    }
}

fn pull_exact_or_zero_pad(consumer: &mut rtrb::Consumer<f32>, dst: &mut [f32]) {
    // 仅拉取完整的立体声帧（2 的倍数）
    let avail_samples = (consumer.slots() & !1).min(dst.len());
    if avail_samples > 0
        && let Ok(chunk) = consumer.read_chunk(avail_samples)
    {
        let (first, second) = chunk.as_slices();
        dst[..first.len()].copy_from_slice(first);
        dst[first.len()..avail_samples].copy_from_slice(second);
        chunk.commit_all();
    }
    if avail_samples < dst.len() {
        dst[avail_samples..].fill(0.0);
    }
}

/// 平滑软限幅：在 `[-0.85, 0.85]` 保持严格线性无损，超过阈值时使用 `tanh` 膝点防双流叠加爆音
#[inline]
pub fn soft_limit_sample(x: f32) -> f32 {
    const KNEE: f32 = 0.85;
    const HEADROOM: f32 = 1.0 - KNEE;
    if x.abs() <= KNEE {
        x
    } else {
        let sign = x.signum();
        let excess = (x.abs() - KNEE) / HEADROOM;
        sign * (KNEE + HEADROOM * excess.tanh())
    }
}

/// 创建一对无锁音频输入队列（容量约 400ms，兼顾抗抖动与低内存）
pub fn create_audio_pipe(sample_rate: u32) -> (AudioInputProducer, rtrb::Consumer<f32>) {
    let capacity_frames = (sample_rate.max(16_000) as u64 * PIPE_MS / 1_000) as usize;
    let (producer, consumer) = rtrb::RingBuffer::new(capacity_frames * 2);
    (
        AudioInputProducer {
            producer,
            sample_rate,
        },
        consumer,
    )
}

// Wait for one complete chunk, then emit every buffered chunk that is due.
// If an entire pipe has been lost to a stall, restart at the live edge.
fn next_chunk_start(next_pts_ns: u64, elapsed_ns: u64) -> u64 {
    if elapsed_ns.saturating_sub(next_pts_ns) > PIPE_MS * 1_000_000 {
        elapsed_ns / CHUNK_NS * CHUNK_NS
    } else {
        next_pts_ns
    }
}

/// 分别保留系统声和麦克风在两次界面刷新之间的峰值，不阻塞混音线程。
#[derive(Default)]
pub struct AudioMeter {
    system: AtomicU32,
    mic: AtomicU32,
}

impl AudioMeter {
    fn observe(channel: &AtomicU32, samples: &[f32]) {
        let peak = samples.iter().fold(0.0_f32, |max, s| max.max(s.abs()));
        // 非负浮点数的位模式与数值同序，允许用原子最大值保留短促的声音。
        channel.fetch_max(peak.min(1.).to_bits(), Ordering::Relaxed);
    }

    /// 按系统声、麦克风的顺序取走峰值，静音或未启动的通道为零。
    pub fn take_peaks(&self) -> [f32; 2] {
        [&self.system, &self.mic].map(|peak| f32::from_bits(peak.swap(0, Ordering::Relaxed)))
    }
}

/// 双流（系统内录 + 麦克风）48kHz 实时混音后台调度器
pub struct RealtimeAudioMixer {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    meter: Arc<AudioMeter>,
}

impl RealtimeAudioMixer {
    pub fn spawn(
        clock: Arc<RecordingClock>,
        system_input: Option<(rtrb::Consumer<f32>, u32)>,
        mic_input: Option<(rtrb::Consumer<f32>, u32)>,
        sink: Arc<dyn AudioSink>,
    ) -> anyhow::Result<Self> {
        let mut sys_channel = match system_input {
            Some((c, rate)) => Some(MixerSourceChannel::new(c, rate)?),
            None => None,
        };
        let mut mic_channel = match mic_input {
            Some((c, rate)) => Some(MixerSourceChannel::new(c, rate)?),
            None => None,
        };

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = stop_flag.clone();
        let meter = Arc::new(AudioMeter::default());
        let worker_meter = meter.clone();

        let worker = thread::Builder::new()
            .name("kiss-audio-mixer".into())
            .spawn(move || {
                let tick = Duration::from_nanos(CHUNK_NS);
                let mut sys_buf = vec![0.0f32; MIXER_CHUNK_FRAMES * 2];
                let mut mic_buf = vec![0.0f32; MIXER_CHUNK_FRAMES * 2];
                let mut next_pts_ns = 0;
                let mut running = false;

                while !stop_clone.load(Ordering::Acquire) && !clock.is_stopped() {
                    let Some(elapsed_ns) = clock.current_pts_ns() else {
                        if running {
                            for channel in [&mut sys_channel, &mut mic_channel].into_iter().flatten() {
                                channel.drain();
                            }
                            running = false;
                        }
                        thread::sleep(tick);
                        continue;
                    };
                    running = true;

                    let pts_ns = next_chunk_start(next_pts_ns, elapsed_ns);
                    if pts_ns != next_pts_ns {
                        for channel in [&mut sys_channel, &mut mic_channel].into_iter().flatten() {
                            channel.drain();
                        }
                        next_pts_ns = pts_ns;
                    }
                    let deadline = pts_ns + CHUNK_NS;
                    if elapsed_ns < deadline {
                        thread::sleep(Duration::from_nanos(deadline - elapsed_ns));
                        continue;
                    }
                    next_pts_ns = deadline;

                    if let Some(ref mut s) = sys_channel {
                        s.pull_48k_stereo_chunk(&mut sys_buf);
                        AudioMeter::observe(&worker_meter.system, &sys_buf);
                    } else {
                        sys_buf.fill(0.0);
                    }

                    if let Some(ref mut m) = mic_channel {
                        m.pull_48k_stereo_chunk(&mut mic_buf);
                        AudioMeter::observe(&worker_meter.mic, &mic_buf);
                    } else {
                        mic_buf.fill(0.0);
                    }

                    let mut mixed = Vec::with_capacity(MIXER_CHUNK_FRAMES * 2);
                    for i in 0..(MIXER_CHUNK_FRAMES * 2) {
                        mixed.push(soft_limit_sample(sys_buf[i] + mic_buf[i]));
                    }

                    if let Err(err) = sink.write_audio_chunk(AudioPcmChunk {
                        interleaved_stereo: mixed,
                        pts_ns,
                        frames: MIXER_CHUNK_FRAMES,
                    }) {
                        log::warn!("audio sink write failed: {err:#}");
                    }
                }
            })?;

        Ok(Self {
            stop_flag,
            worker: Some(worker),
            meter,
        })
    }

    pub fn meter(&self) -> &AudioMeter {
        &self.meter
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RealtimeAudioMixer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_meter_holds_each_input_peak_until_read() {
        let meter = AudioMeter::default();
        AudioMeter::observe(&meter.system, &[0.1, -0.75]);
        AudioMeter::observe(&meter.system, &[0.2, 0.1]);
        AudioMeter::observe(&meter.mic, &[-0.25, 0.]);
        assert_eq!(meter.take_peaks(), [0.75, 0.25]);
        assert_eq!(meter.take_peaks(), [0., 0.]);
        AudioMeter::observe(&meter.mic, &[1.5, -0.5]);
        assert_eq!(meter.take_peaks(), [0., 1.]);
    }

    #[test]
    fn delayed_mixer_catches_up_without_shifting_later_timestamps() {
        let elapsed = 200_000_000;
        let mut next = 60_000_000;
        let mut emitted = 0;
        while next + CHUNK_NS <= elapsed {
            let pts = next_chunk_start(next, elapsed);
            assert_eq!(pts, next);
            next = pts + CHUNK_NS;
            emitted += 1;
        }
        assert_eq!(emitted, 14);
        assert_eq!(next, elapsed);
        assert_eq!(next_chunk_start(next, 3_600_003_000_000), 3_600_000_000_000);
    }

    #[test]
    fn test_soft_limiter_bounds() {
        assert!((soft_limit_sample(0.5) - 0.5).abs() < 1e-6);
        assert!(soft_limit_sample(1.8) <= 1.0);
        assert!(soft_limit_sample(1.8) > 0.85);
        assert!(soft_limit_sample(-2.0) >= -1.0);
    }

    #[test]
    fn test_mono_16k_resampling_to_48k_stereo() {
        let clock = RecordingClock::new();
        let (mut prod, cons) = create_audio_pipe(16_000);
        // 推入 40ms 的 16kHz 单声道正弦/常量信号（640 个单声道采样）
        let mono_input = vec![0.4f32; 640];
        prod.push_interleaved_f32(&mono_input, 1, &clock);

        let mut ch = MixerSourceChannel::new(cons, 16_000).expect("resampler init");
        let mut out = vec![0.0f32; MIXER_CHUNK_FRAMES * 2];
        ch.pull_48k_stereo_chunk(&mut out);
        ch.pull_48k_stereo_chunk(&mut out);
        assert_eq!(out.len(), 960);
        // 经过重采样后非全零，且左右声道对称
        assert!(out.iter().any(|&v| v > 0.2));
        assert!((out[100] - out[101]).abs() < 1e-4);
    }
}
