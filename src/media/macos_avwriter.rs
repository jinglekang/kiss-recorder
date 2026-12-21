use crate::config::align_even_dimension;
use crate::media::encoder::{
    AudioPcmChunk, AudioSink, EncoderInitParams, TARGET_AUDIO_BITRATE, TARGET_AUDIO_CHANNELS,
    TARGET_AUDIO_SAMPLE_RATE, prepare_output_file,
};
use anyhow::{Context, anyhow};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVFileTypeMPEG4,
    AVMediaTypeAudio, AVMediaTypeVideo, AVVideoAverageBitRateKey, AVVideoCodecKey,
    AVVideoCodecTypeH264, AVVideoCompressionPropertiesKey, AVVideoHeightKey, AVVideoWidthKey,
};
use objc2_avf_audio::{
    AVEncoderBitRateKey, AVFormatIDKey, AVNumberOfChannelsKey, AVSampleRateKey,
};
use objc2_core_foundation::{CFRetained, CFType};
use objc2_core_media::{
    CMAudioFormatDescriptionCreate, CMAudioSampleBufferCreateReadyWithPacketDescriptions,
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMTime, CMTimeFlags,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    CVPixelBufferPool, kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelBufferWidthKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use objc2_video_toolbox::{
    VTPixelTransferSession, VTSession, kVTPixelTransferPropertyKey_ScalingMode,
    kVTScalingMode_Letterbox,
};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::time::Duration;

// CoreAudio AudioStreamBasicDescription (40 bytes, Apple ABI)
#[repr(C)]
#[derive(Clone, Copy)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

const K_AUDIO_FORMAT_LINEAR_PCM: u32 = 0x6c70636d; // 'lpcm'
const K_AUDIO_FORMAT_MPEG4_AAC: u32 = 0x61616320; // 'aac '
const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;

struct WriterState {
    writer: Retained<AVAssetWriter>,
    video_input: Retained<AVAssetWriterInput>,
    pixel_adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    audio_input: Option<Retained<AVAssetWriterInput>>,
    audio_format_desc: Option<CFRetained<CMFormatDescription>>,
    vt_transfer: CFRetained<VTPixelTransferSession>,
    canvas_w: u32,
    canvas_h: u32,
    finalized: bool,
}

unsafe impl Send for WriterState {}

/// macOS 原生 `AVAssetWriter` + `VideoToolbox` 硬件 H.264 + AAC 编码器（零 FFmpeg 依赖）
pub struct MacAvAssetHardwareEncoder {
    inner: Mutex<WriterState>,
    output_path: PathBuf,
}

unsafe impl Send for MacAvAssetHardwareEncoder {}
unsafe impl Sync for MacAvAssetHardwareEncoder {}

impl MacAvAssetHardwareEncoder {
    pub fn new(params: EncoderInitParams) -> anyhow::Result<Self> {
        prepare_output_file(&params.output_path)?;
        if params.output_path.exists() {
            let _ = std::fs::remove_file(&params.output_path);
        }

        let canvas_w = align_even_dimension(params.canvas_width, 64);
        let canvas_h = align_even_dimension(params.canvas_height, 64);

        unsafe {
            let path_str = NSString::from_str(
                params
                    .output_path
                    .to_str()
                    .ok_or_else(|| anyhow!("输出路径包含无效 UTF-8"))?,
            );
            let url = NSURL::fileURLWithPath(&path_str);
            let file_type = AVFileTypeMPEG4.ok_or_else(|| anyhow!("AVFileTypeMPEG4 不可用"))?;

            let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&url, file_type)
                .map_err(|e| anyhow!("创建 AVAssetWriter 失败: {}", e.localizedDescription()))?;

            // 每 5 秒写一次 MP4 分片索引，防止意外断电或崩溃导致整段录像无法打开
            writer.setMovieFragmentInterval(cmtime_from_ns(5_000_000_000));

            // 1. 视频硬件编码输入 (Apple VideoToolbox H.264)
            let comp_key = AVVideoAverageBitRateKey
                .ok_or_else(|| anyhow!("AVVideoAverageBitRateKey 不可用"))?;
            let bitrate_num = NSNumber::new_u32(params.video_bitrate);
            let comp_dict = NSDictionary::<NSString, AnyObject>::dictionaryWithObject_forKey(
                &bitrate_num,
                objc2::runtime::ProtocolObject::from_ref(comp_key),
            );

            let codec_key = AVVideoCodecKey.ok_or_else(|| anyhow!("AVVideoCodecKey 不可用"))?;
            let codec_val =
                AVVideoCodecTypeH264.ok_or_else(|| anyhow!("AVVideoCodecTypeH264 不可用"))?;
            let width_key = AVVideoWidthKey.ok_or_else(|| anyhow!("AVVideoWidthKey 不可用"))?;
            let height_key = AVVideoHeightKey.ok_or_else(|| anyhow!("AVVideoHeightKey 不可用"))?;
            let comp_prop_key = AVVideoCompressionPropertiesKey
                .ok_or_else(|| anyhow!("AVVideoCompressionPropertiesKey 不可用"))?;

            let w_num = NSNumber::new_u32(canvas_w);
            let h_num = NSNumber::new_u32(canvas_h);

            let vid_keys = [codec_key, width_key, height_key, comp_prop_key];
            let vid_objs: [&AnyObject; 4] = [codec_val, &w_num, &h_num, &comp_dict];
            let vid_settings = build_ns_dict(&vid_keys, &vid_objs);

            let media_video =
                AVMediaTypeVideo.ok_or_else(|| anyhow!("AVMediaTypeVideo 不可用"))?;
            let video_input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                media_video,
                Some(&vid_settings),
            );
            video_input.setExpectsMediaDataInRealTime(true);

            // 绑定 NV12 GPU PixelBufferPool 供窗口动态拉伸时由 VTPixelTransferSession 零拷贝缩放
            let pf_num = NSNumber::new_u32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            let pf_key_str = NSString::from_str(&kCVPixelBufferPixelFormatTypeKey.to_string());
            let pw_key_str = NSString::from_str(&kCVPixelBufferWidthKey.to_string());
            let ph_key_str = NSString::from_str(&kCVPixelBufferHeightKey.to_string());
            let pb_keys = [&*pf_key_str, &*pw_key_str, &*ph_key_str];
            let pb_objs: [&AnyObject; 3] = [&pf_num, &w_num, &h_num];
            let pb_attrs = build_ns_dict(&pb_keys, &pb_objs);

            let pixel_adaptor = AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(
                &video_input,
                Some(&pb_attrs),
            );

            if !writer.canAddInput(&video_input) {
                return Err(anyhow!("AVAssetWriter 拒绝添加硬件 H.264 视频输入"));
            }
            writer.addInput(&video_input);

            // 2. 音频硬件/系统 AAC 输入（48kHz 双声道 192kbps）
            let (audio_input, audio_format_desc) = if params.enable_audio {
                let fmt_key = AVFormatIDKey.ok_or_else(|| anyhow!("AVFormatIDKey 不可用"))?;
                let rate_key = AVSampleRateKey.ok_or_else(|| anyhow!("AVSampleRateKey 不可用"))?;
                let ch_key = AVNumberOfChannelsKey
                    .ok_or_else(|| anyhow!("AVNumberOfChannelsKey 不可用"))?;
                let br_key =
                    AVEncoderBitRateKey.ok_or_else(|| anyhow!("AVEncoderBitRateKey 不可用"))?;

                let fmt_num = NSNumber::new_u32(K_AUDIO_FORMAT_MPEG4_AAC);
                let rate_num = NSNumber::new_f64(TARGET_AUDIO_SAMPLE_RATE as f64);
                let ch_num = NSNumber::new_u32(TARGET_AUDIO_CHANNELS as u32);
                let br_num = NSNumber::new_u32(TARGET_AUDIO_BITRATE);

                let a_keys = [fmt_key, rate_key, ch_key, br_key];
                let a_objs: [&AnyObject; 4] = [&fmt_num, &rate_num, &ch_num, &br_num];
                let a_settings = build_ns_dict(&a_keys, &a_objs);

                let media_audio =
                    AVMediaTypeAudio.ok_or_else(|| anyhow!("AVMediaTypeAudio 不可用"))?;
                let a_in = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                    media_audio,
                    Some(&a_settings),
                );
                a_in.setExpectsMediaDataInRealTime(true);
                if writer.canAddInput(&a_in) {
                    writer.addInput(&a_in);
                }

                let asbd = AudioStreamBasicDescription {
                    sample_rate: TARGET_AUDIO_SAMPLE_RATE as f64,
                    format_id: K_AUDIO_FORMAT_LINEAR_PCM,
                    format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
                    bytes_per_packet: 8,
                    frames_per_packet: 1,
                    bytes_per_frame: 8,
                    channels_per_frame: TARGET_AUDIO_CHANNELS as u32,
                    bits_per_channel: 32,
                    reserved: 0,
                };
                let mut desc_out: *const CMFormatDescription = std::ptr::null();
                let status = CMAudioFormatDescriptionCreate(
                    None,
                    NonNull::from(&asbd).cast(),
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    None,
                    NonNull::from(&mut desc_out),
                );
                let fmt_desc = if status == 0 && !desc_out.is_null() {
                    Some(CFRetained::from_raw(NonNull::new_unchecked(
                        desc_out as *mut CMFormatDescription,
                    )))
                } else {
                    None
                };
                (Some(a_in), fmt_desc)
            } else {
                (None, None)
            };

            // 3. 初始化硬件像素缩放器 VTPixelTransferSession (设置 Letterbox 等比居中补黑边)
            let mut vt_raw: *mut VTPixelTransferSession = std::ptr::null_mut();
            let vt_status = VTPixelTransferSession::create(None, NonNull::from(&mut vt_raw));
            if vt_status != 0 || vt_raw.is_null() {
                return Err(anyhow!("创建 VTPixelTransferSession 失败: OSStatus {vt_status}"));
            }
            let vt_transfer = CFRetained::from_raw(NonNull::new_unchecked(vt_raw));
            let vt_as_session: &VTSession =
                &*(&*vt_transfer as *const VTPixelTransferSession as *const VTSession);
            let _ = objc2_video_toolbox::VTSessionSetProperty(
                vt_as_session,
                kVTPixelTransferPropertyKey_ScalingMode,
                Some(&*(kVTScalingMode_Letterbox as *const _ as *const CFType)),
            );

            if !writer.startWriting() {
                let err_msg = writer
                    .error()
                    .map(|e| e.localizedDescription().to_string())
                    .unwrap_or_else(|| "unknown error".into());
                return Err(anyhow!("AVAssetWriter startWriting 失败: {err_msg}"));
            }
            writer.startSessionAtSourceTime(cmtime_from_ns(0));

            Ok(Self {
                inner: Mutex::new(WriterState {
                    writer,
                    video_input,
                    pixel_adaptor,
                    audio_input,
                    audio_format_desc,
                    vt_transfer,
                    canvas_w,
                    canvas_h,
                    finalized: false,
                }),
                output_path: params.output_path,
            })
        }
    }

    /// 零 CPU 拷贝写入 `ScreenCaptureKit` 传来的 GPU `CVImageBuffer`（尺寸变化时自动硬件等比 Letterbox 缩放）
    pub fn write_cv_pixel_buffer(
        &self,
        image_buffer: &CVImageBuffer,
        pts_ns: u64,
    ) -> anyhow::Result<()> {
        let guard = self.inner.lock();
        if guard.finalized {
            return Ok(());
        }
        unsafe {
            if !guard.video_input.isReadyForMoreMediaData() {
                return Ok(());
            }

            let src_w = CVPixelBufferGetWidth(image_buffer) as u32;
            let src_h = CVPixelBufferGetHeight(image_buffer) as u32;
            let pts = cmtime_from_ns(pts_ns);

            if src_w == guard.canvas_w && src_h == guard.canvas_h {
                let _ = guard
                    .pixel_adaptor
                    .appendPixelBuffer_withPresentationTime(image_buffer, pts);
                return Ok(());
            }

            // 窗口在录制中途被用户拉伸改变尺寸：从编码池取出画布并通过 VTPixelTransferSession 硬件等比缩放
            let Some(pool): Option<Retained<CVPixelBufferPool>> =
                guard.pixel_adaptor.pixelBufferPool()
            else {
                return Ok(());
            };
            let mut dst_pb_ptr: *mut CVPixelBuffer = std::ptr::null_mut();
            let pool_status = CVPixelBufferPool::create_pixel_buffer(
                None,
                &pool,
                NonNull::from(&mut dst_pb_ptr),
            );
            if pool_status != 0 || dst_pb_ptr.is_null() {
                return Ok(());
            }
            let dst_pb = CFRetained::from_raw(NonNull::new_unchecked(dst_pb_ptr));
            if guard.vt_transfer.transfer_image(image_buffer, &dst_pb) == 0 {
                let _ = guard
                    .pixel_adaptor
                    .appendPixelBuffer_withPresentationTime(&dst_pb, pts);
            }
        }
        Ok(())
    }

    pub fn finalize(&self) -> anyhow::Result<PathBuf> {
        let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
        {
            let mut guard = self.inner.lock();
            if guard.finalized {
                return Ok(self.output_path.clone());
            }
            guard.finalized = true;

            unsafe {
                guard.video_input.markAsFinished();
                if let Some(ref a_in) = guard.audio_input {
                    a_in.markAsFinished();
                }
                guard.vt_transfer.invalidate();

                let handler = RcBlock::new(move || {
                    let _ = done_tx.try_send(());
                });
                guard.writer.finishWritingWithCompletionHandler(&handler);
            }
        }

        let _ = done_rx
            .recv_timeout(Duration::from_secs(5))
            .context("等待 AVAssetWriter 完成 MP4 封包超时");
        Ok(self.output_path.clone())
    }
}

impl AudioSink for MacAvAssetHardwareEncoder {
    fn write_audio_chunk(&self, chunk: AudioPcmChunk) -> anyhow::Result<()> {
        let guard = self.inner.lock();
        if guard.finalized {
            return Ok(());
        }
        let (Some(audio_in), Some(fmt_desc)) = (&guard.audio_input, &guard.audio_format_desc)
        else {
            return Ok(());
        };

        unsafe {
            if !audio_in.isReadyForMoreMediaData() {
                return Ok(());
            }

            let byte_len = chunk.interleaved_stereo.len() * std::mem::size_of::<f32>();
            let mut block_out: *mut CMBlockBuffer = std::ptr::null_mut();
            let status = CMBlockBuffer::create_with_memory_block(
                None,
                std::ptr::null_mut(),
                byte_len,
                None,
                std::ptr::null(),
                0,
                byte_len,
                1, // kCMBlockBufferAssureMemoryNowFlag
                NonNull::from(&mut block_out),
            );
            if status != 0 || block_out.is_null() {
                return Ok(());
            }
            let block_buf = CFRetained::from_raw(NonNull::new_unchecked(block_out));
            let replace_status = CMBlockBuffer::replace_data_bytes(
                NonNull::new_unchecked(chunk.interleaved_stereo.as_ptr() as *mut _),
                &block_buf,
                0,
                byte_len,
            );
            if replace_status != 0 {
                return Ok(());
            }

            let mut sb_out: *mut CMSampleBuffer = std::ptr::null_mut();
            let pts = cmtime_from_ns(chunk.pts_ns);
            let sb_status = CMAudioSampleBufferCreateReadyWithPacketDescriptions(
                None,
                &block_buf,
                fmt_desc,
                chunk.frames as isize,
                pts,
                std::ptr::null(),
                NonNull::from(&mut sb_out),
            );
            if sb_status == 0 && !sb_out.is_null() {
                let sample_buffer = CFRetained::from_raw(NonNull::new_unchecked(sb_out));
                let _ = audio_in.appendSampleBuffer(&sample_buffer);
            }
        }
        Ok(())
    }
}

#[inline]
pub fn cmtime_from_ns(ns: u64) -> CMTime {
    CMTime {
        value: ns as i64,
        timescale: 1_000_000_000,
        flags: CMTimeFlags(1), // kCMTimeFlags_Valid
        epoch: 0,
    }
}

unsafe fn build_ns_dict(
    keys: &[&NSString],
    objects: &[&AnyObject],
) -> Retained<NSDictionary<NSString, AnyObject>> {
    debug_assert_eq!(keys.len(), objects.len());
    let mut dict_keys: Vec<&objc2::runtime::ProtocolObject<dyn objc2_foundation::NSCopying>> =
        Vec::with_capacity(keys.len());
    for k in keys {
        dict_keys.push(objc2::runtime::ProtocolObject::<dyn objc2_foundation::NSCopying>::from_ref(*k));
    }
    unsafe {
        NSDictionary::dictionaryWithObjects_forKeys_count(
            objects.as_ptr() as *mut NonNull<AnyObject>,
            dict_keys.as_ptr() as *mut NonNull<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSCopying>>,
            keys.len(),
        )
    }
}
