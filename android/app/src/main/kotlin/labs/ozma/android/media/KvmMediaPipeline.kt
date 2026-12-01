package labs.ozma.android.media

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.view.Surface

enum class VideoCodec(val mimeType: String) {
    H264(MediaFormat.MIMETYPE_VIDEO_AVC),
    H265(MediaFormat.MIMETYPE_VIDEO_HEVC),
}

/**
 * Hardware-accelerated `MediaCodec` H.264/H.265 low-latency `Surface` video decoder
 * paired with a 48 kHz stereo 16-bit PCM `AudioTrack` sink.
 */
class KvmMediaPipeline {

    private var videoDecoder: MediaCodec? = null
    private var audioTrack: AudioTrack? = null
    private var activeCodec: VideoCodec = VideoCodec.H264
    private val bufferInfo = MediaCodec.BufferInfo()

    fun currentCodec(): VideoCodec = activeCodec

    fun startVideo(codec: VideoCodec, width: Int, height: Int, surface: Surface) {
        stopVideo()
        val format = MediaFormat.createVideoFormat(codec.mimeType, width, height).apply {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
        }
        val mc = MediaCodec.createDecoderByType(codec.mimeType)
        try {
            mc.configure(format, surface, null, 0)
            mc.start()
        } catch (t: Throwable) {
            mc.runCatching { release() }
            throw t
        }
        activeCodec = codec
        videoDecoder = mc
    }

    /**
     * Safely tears down any active `MediaCodec` instance and configures a fresh decoder
     * for the requested [codec], resolution, and [surface] without leaking codec resources.
     */
    fun reconfigureVideo(codec: VideoCodec, width: Int, height: Int, surface: Surface) {
        stopVideo()
        startVideo(codec, width, height, surface)
    }

    fun queueVideoAccessUnit(data: ByteArray, presentationTimeUs: Long, flags: Int = 0) {
        val mc = videoDecoder ?: return
        val hasParamSet = containsAnnexBParameterSet(data, activeCodec)
        val isKeyframe = isAnnexBKeyframe(data, activeCodec)
        var effectiveFlags = flags
        if (isKeyframe) {
            effectiveFlags = effectiveFlags or MediaCodec.BUFFER_FLAG_KEY_FRAME
        } else if (hasParamSet) {
            effectiveFlags = effectiveFlags or MediaCodec.BUFFER_FLAG_CODEC_CONFIG
        }

        val inputIndex = mc.dequeueInputBuffer(10_000)
        if (inputIndex >= 0) {
            val inputBuffer = mc.getInputBuffer(inputIndex) ?: return
            inputBuffer.clear()
            val toWrite = data.size.coerceAtMost(inputBuffer.remaining())
            inputBuffer.put(data, 0, toWrite)
            mc.queueInputBuffer(inputIndex, 0, toWrite, presentationTimeUs, effectiveFlags)
        }
        drainVideoOutput(mc)
    }

    private fun drainVideoOutput(mc: MediaCodec) {
        while (true) {
            val outIndex = mc.dequeueOutputBuffer(bufferInfo, 0)
            if (outIndex >= 0) {
                mc.releaseOutputBuffer(outIndex, true)
            } else {
                break
            }
        }
    }

    fun stopVideo() {
        videoDecoder?.runCatching {
            stop()
            release()
        }
        videoDecoder = null
    }

    fun startAudio(sampleRateHz: Int = 48_000) {
        stopAudio()
        val channelMask = AudioFormat.CHANNEL_OUT_STEREO
        val encoding = AudioFormat.ENCODING_PCM_16BIT
        val minBuf = AudioTrack.getMinBufferSize(sampleRateHz, channelMask, encoding)
            .coerceAtLeast(4096)

        val track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build(),
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(encoding)
                    .setSampleRate(sampleRateHz)
                    .setChannelMask(channelMask)
                    .build(),
            )
            .setBufferSizeInBytes(minBuf)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .build()

        track.play()
        audioTrack = track
    }

    fun writeAudioPcm(pcm16Stereo: ByteArray) {
        audioTrack?.write(pcm16Stereo, 0, pcm16Stereo.size, AudioTrack.WRITE_NON_BLOCKING)
    }

    fun stopAudio() {
        audioTrack?.runCatching {
            pause()
            flush()
            release()
        }
        audioTrack = null
    }

    fun release() {
        stopVideo()
        stopAudio()
    }

    companion object {
        /**
         * Returns `true` if [data] contains an Annex-B parameter set NAL unit:
         * H.264 SPS (`7`) / PPS (`8`), or H.265 VPS (`32`) / SPS (`33`) / PPS (`34`).
         */
        fun containsAnnexBParameterSet(
            data: ByteArray,
            codec: VideoCodec = VideoCodec.H264,
        ): Boolean {
            var found = false
            forEachAnnexBNalType(data, codec) { nalType ->
                val isParamSet = when (codec) {
                    VideoCodec.H264 -> nalType == 7 || nalType == 8
                    VideoCodec.H265 -> nalType == 32 || nalType == 33 || nalType == 34
                }
                if (isParamSet) {
                    found = true
                    return@forEachAnnexBNalType false
                }
                true
            }
            return found
        }

        /**
         * Returns `true` if [data] contains an Annex-B keyframe NAL unit:
         * H.264 IDR (`5`) or H.265 IRAP (`16..21`).
         */
        fun isAnnexBKeyframe(
            data: ByteArray,
            codec: VideoCodec = VideoCodec.H264,
        ): Boolean {
            var found = false
            forEachAnnexBNalType(data, codec) { nalType ->
                val isKeyframe = when (codec) {
                    VideoCodec.H264 -> nalType == 5
                    VideoCodec.H265 -> nalType in 16..21
                }
                if (isKeyframe) {
                    found = true
                    return@forEachAnnexBNalType false
                }
                true
            }
            return found
        }

        /**
         * Resolves a codec name or MIME string (`h264`, `avc`, `video/avc`, `h265`, `hevc`, `video/hevc`)
         * into a [VideoCodec], defaulting to [VideoCodec.H264].
         */
        fun selectCodecMime(name: String): VideoCodec {
            return when (name.trim().lowercase()) {
                "h265", "h.265", "hevc", "video/hevc" -> VideoCodec.H265
                else -> VideoCodec.H264
            }
        }

        private inline fun forEachAnnexBNalType(
            data: ByteArray,
            codec: VideoCodec,
            onNalType: (Int) -> Boolean,
        ) {
            var i = 0
            while (i <= data.size - 4) {
                if (data[i].toInt() == 0 && data[i + 1].toInt() == 0) {
                    val nalHeaderIdx = when {
                        data[i + 2].toInt() == 1 -> i + 3
                        i + 3 < data.size && data[i + 2].toInt() == 0 && data[i + 3].toInt() == 1 -> i + 4
                        else -> -1
                    }
                    if (nalHeaderIdx in 0 until data.size) {
                        val headerByte = data[nalHeaderIdx].toInt() and 0xFF
                        val nalType = when (codec) {
                            VideoCodec.H264 -> headerByte and 0x1F
                            VideoCodec.H265 -> (headerByte ushr 1) and 0x3F
                        }
                        if (!onNalType(nalType)) return
                        i = nalHeaderIdx + 1
                        continue
                    }
                }
                i++
            }
        }
    }
}
