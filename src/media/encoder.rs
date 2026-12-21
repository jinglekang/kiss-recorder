use std::path::{Path, PathBuf};

/// 混音与原生 AAC 硬编统一采样率：48kHz
pub const TARGET_AUDIO_SAMPLE_RATE: u32 = 48_000;
/// 统一双声道立体声输出（交错 `f32`: `[L0, R0, L1, R1, ...]`）
pub const TARGET_AUDIO_CHANNELS: u16 = 2;
/// 每次混音步进时长：10ms = 480 帧（960 个 `f32` 采样点）
pub const MIXER_CHUNK_FRAMES: usize = 480;
/// AAC 目标码率：192 kbps
pub const TARGET_AUDIO_BITRATE: u32 = 192_000;

/// 经 48kHz 重采样与软限幅混音后的标准音频块
#[derive(Clone, Debug)]
pub struct AudioPcmChunk {
    /// 交错双声道 `f32` 采样（范围 `[-1.0, 1.0]`），长度为 `frames * 2`
    pub interleaved_stereo: Vec<f32>,
    /// 该音频块起始点对应的单调录制时钟 PTS（纳秒）
    pub pts_ns: u64,
    /// 包含的音频帧数（每帧含左右 2 个采样）
    pub frames: usize,
}

/// 硬件编码器公共配置参数
#[derive(Clone, Debug)]
pub struct EncoderInitParams {
    pub output_path: PathBuf,
    /// 固定偶数对齐后的输出视频画布宽度
    pub canvas_width: u32,
    /// 固定偶数对齐后的输出视频画布高度
    pub canvas_height: u32,
    pub fps: u32,
    pub video_bitrate: u32,
    pub enable_audio: bool,
}

/// 平台原生音频送帧与收尾接口（视频帧因各平台 GPU 纹理类型不同，由平台专属零拷贝方法直接送入）
pub trait AudioSink: Send + Sync {
    fn write_audio_chunk(&self, chunk: AudioPcmChunk) -> anyhow::Result<()>;
}

/// 校验并创建输出文件路径的父目录
pub fn prepare_output_file(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}
