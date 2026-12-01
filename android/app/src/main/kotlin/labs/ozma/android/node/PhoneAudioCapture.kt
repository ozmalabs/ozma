package labs.ozma.android.node

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import kotlin.math.abs

/**
 * Computes the byte size of a single 16-bit PCM audio frame.
 */
fun frameByteSize(
    sampleRateHz: Int = PhoneAudioCapture.DEFAULT_SAMPLE_RATE_HZ,
    channels: Int = PhoneAudioCapture.DEFAULT_CHANNELS,
    frameDurationMs: Int = PhoneAudioCapture.DEFAULT_FRAME_DURATION_MS,
): Int {
    require(sampleRateHz > 0) { "sampleRateHz must be positive" }
    require(channels > 0) { "channels must be positive" }
    require(frameDurationMs > 0) { "frameDurationMs must be positive" }
    val bytes = (sampleRateHz.toLong() * channels * 2L * frameDurationMs) / 1000L
    return bytes.toInt()
}

/**
 * Returns `true` when every 16-bit little-endian signed PCM sample in [frame]
 * has absolute amplitude `<= threshold`.
 */
fun isPcmSilence(frame: ByteArray, threshold: Int = 16): Boolean {
    require(threshold >= 0) { "threshold must be non-negative" }
    if (frame.size < 2) return true
    var i = 0
    while (i + 1 < frame.size) {
        val lo = frame[i].toInt() and 0xFF
        val hi = frame[i + 1].toInt()
        val sample = (hi shl 8) or lo
        if (abs(sample) > threshold) {
            return false
        }
        i += 2
    }
    return true
}

/**
 * Splits a raw PCM byte buffer into fixed-size [frameBytes] frames.
 * Any trailing incomplete bytes shorter than [frameBytes] are omitted.
 */
fun splitIntoPcmFrames(
    pcm: ByteArray,
    frameBytes: Int = PhoneAudioCapture.DEFAULT_FRAME_BYTES,
): List<ByteArray> {
    require(frameBytes > 0) { "frameBytes must be positive" }
    if (pcm.size < frameBytes) return emptyList()
    val frameCount = pcm.size / frameBytes
    return List(frameCount) { idx ->
        val start = idx * frameBytes
        pcm.copyOfRange(start, start + frameBytes)
    }
}

/**
 * Live `AudioRecord` PCM16 capture source for Phone-as-Ozma-Node audio streaming
 * (48 kHz stereo PCM16, 20 ms frames = 3840 bytes).
 */
class PhoneAudioCapture(
    private val sampleRateHz: Int = DEFAULT_SAMPLE_RATE_HZ,
    private val frameDurationMs: Int = DEFAULT_FRAME_DURATION_MS,
) {
    companion object {
        const val DEFAULT_SAMPLE_RATE_HZ = 48_000
        const val DEFAULT_CHANNELS = 2
        const val DEFAULT_FRAME_DURATION_MS = 20
        const val DEFAULT_FRAME_BYTES = 3_840
    }

    @Volatile
    private var isCapturing = false
    private var audioRecord: AudioRecord? = null
    private var captureThread: Thread? = null

    val isRunning: Boolean
        get() = isCapturing

    /**
     * Starts capturing 48 kHz stereo PCM16 frames and invokes [onFrame] on a
     * background capture thread for each complete frame.
     *
     * Caller must hold `android.permission.RECORD_AUDIO`.
     */
    @SuppressLint("MissingPermission")
    fun start(onFrame: (ByteArray) -> Unit) {
        if (isCapturing) return

        val channelConfig = AudioFormat.CHANNEL_IN_STEREO
        val audioFormat = AudioFormat.ENCODING_PCM_16BIT
        val frameBytes = frameByteSize(sampleRateHz, DEFAULT_CHANNELS, frameDurationMs)
        val minBufferSize = AudioRecord.getMinBufferSize(sampleRateHz, channelConfig, audioFormat)
        require(minBufferSize > 0) {
            "AudioRecord unsupported for $sampleRateHz Hz stereo PCM16"
        }

        val bufferSize = maxOf(minBufferSize, frameBytes * 4)
        val record = AudioRecord(
            MediaRecorder.AudioSource.MIC,
            sampleRateHz,
            channelConfig,
            audioFormat,
            bufferSize,
        )
        if (record.state != AudioRecord.STATE_INITIALIZED) {
            record.runCatching { release() }
            throw IllegalStateException("AudioRecord failed to initialize")
        }

        audioRecord = record
        isCapturing = true
        record.startRecording()

        captureThread = Thread(
            {
                try {
                    while (isCapturing) {
                        val frame = ByteArray(frameBytes)
                        var offset = 0
                        while (isCapturing && offset < frameBytes) {
                            val read = record.read(frame, offset, frameBytes - offset)
                            if (read > 0) {
                                offset += read
                            } else {
                                break
                            }
                        }
                        if (isCapturing && offset == frameBytes) {
                            onFrame(frame)
                        }
                    }
                } finally {
                    isCapturing = false
                }
            },
            "ozma-phone-audio-capture",
        ).apply {
            isDaemon = true
            start()
        }
    }

    /**
     * Stops audio capture and releases the underlying `AudioRecord` cleanly.
     */
    fun stop() {
        isCapturing = false
        val record = audioRecord
        audioRecord = null
        record?.runCatching { stop() }
        captureThread?.runCatching { join(500) }
        captureThread = null
        record?.runCatching { release() }
    }
}
