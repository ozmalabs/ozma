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
    private val bufferInfo = MediaCodec.BufferInfo()

    fun startVideo(codec: VideoCodec, width: Int, height: Int, surface: Surface) {
        stopVideo()
        val format = MediaFormat.createVideoFormat(codec.mimeType, width, height).apply {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
        }
        val mc = MediaCodec.createDecoderByType(codec.mimeType)
        mc.configure(format, surface, null, 0)
        mc.start()
        videoDecoder = mc
    }

    fun queueVideoAccessUnit(data: ByteArray, presentationTimeUs: Long, flags: Int = 0) {
        val mc = videoDecoder ?: return
        val inputIndex = mc.dequeueInputBuffer(10_000)
        if (inputIndex >= 0) {
            val inputBuffer = mc.getInputBuffer(inputIndex) ?: return
            inputBuffer.clear()
            val toWrite = data.size.coerceAtMost(inputBuffer.remaining())
            inputBuffer.put(data, 0, toWrite)
            mc.queueInputBuffer(inputIndex, 0, toWrite, presentationTimeUs, flags)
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
}
