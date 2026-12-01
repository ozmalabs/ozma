package labs.ozma.android.node

import org.json.JSONObject
import java.util.Base64

/**
 * Single queued 20 ms PCM16 audio frame awaiting controller uplink.
 */
data class QueuedAudioFrame(
    val seq: Long,
    val pcm: ByteArray,
    val sampleRateHz: Int,
    val channels: Int,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is QueuedAudioFrame) return false
        return seq == other.seq &&
            sampleRateHz == other.sampleRateHz &&
            channels == other.channels &&
            pcm.contentEquals(other.pcm)
    }

    override fun hashCode(): Int {
        var result = seq.hashCode()
        result = 31 * result + pcm.contentHashCode()
        result = 31 * result + sampleRateHz
        result = 31 * result + channels
        return result
    }
}

/**
 * Pure-Kotlin bounded ring buffer of 20 ms PCM frames with drop-oldest overflow
 * accounting and JSON uplink payload construction for Phone-as-Ozma-Node audio.
 */
class PhoneAudioUplinkQueue(
    val capacity: Int = DEFAULT_CAPACITY,
    val sampleRateHz: Int = PhoneAudioCapture.DEFAULT_SAMPLE_RATE_HZ,
    val channels: Int = PhoneAudioCapture.DEFAULT_CHANNELS,
) {
    companion object {
        const val DEFAULT_CAPACITY = 32

        /**
         * Builds the JSON uplink payload `{node_id, sample_rate_hz, channels, pcm_base64, seq}`.
         */
        fun buildUplinkPayloadJson(
            nodeId: String,
            pcm: ByteArray,
            seq: Long,
            sampleRateHz: Int = PhoneAudioCapture.DEFAULT_SAMPLE_RATE_HZ,
            channels: Int = PhoneAudioCapture.DEFAULT_CHANNELS,
        ): String {
            require(nodeId.isNotBlank()) { "nodeId must not be blank" }
            require(sampleRateHz > 0) { "sampleRateHz must be positive" }
            require(channels > 0) { "channels must be positive" }
            val encoded = Base64.getEncoder().encodeToString(pcm)
            return JSONObject()
                .put("node_id", nodeId)
                .put("sample_rate_hz", sampleRateHz)
                .put("channels", channels)
                .put("pcm_base64", encoded)
                .put("seq", seq)
                .toString()
        }
    }

    init {
        require(capacity > 0) { "capacity must be positive" }
        require(sampleRateHz > 0) { "sampleRateHz must be positive" }
        require(channels > 0) { "channels must be positive" }
    }

    private val ring = ArrayDeque<QueuedAudioFrame>(capacity)
    private var nextSeq: Long = 0L
    private var droppedFrames: Long = 0L
    private var enqueuedFrames: Long = 0L
    private var sentFrames: Long = 0L

    val queuedCount: Int
        @Synchronized get() = ring.size

    val droppedCount: Long
        @Synchronized get() = droppedFrames

    val enqueuedCount: Long
        @Synchronized get() = enqueuedFrames

    val sentCount: Long
        @Synchronized get() = sentFrames

    /**
     * Enqueues a copy of [pcmFrame] and returns its assigned monotonic sequence number.
     * Drops the oldest queued frame when the ring is at [capacity].
     */
    @Synchronized
    fun enqueue(pcmFrame: ByteArray): Long {
        val seq = nextSeq++
        enqueuedFrames++
        if (ring.size >= capacity) {
            ring.removeFirst()
            droppedFrames++
        }
        ring.addLast(
            QueuedAudioFrame(
                seq = seq,
                pcm = pcmFrame.copyOf(),
                sampleRateHz = sampleRateHz,
                channels = channels,
            ),
        )
        return seq
    }

    /**
     * Removes and returns the oldest queued frame, or `null` if empty.
     */
    @Synchronized
    fun dequeue(): QueuedAudioFrame? = if (ring.isEmpty()) null else ring.removeFirst()

    /**
     * Records a successfully uplinked frame.
     */
    @Synchronized
    fun markSent(): Long {
        sentFrames++
        return sentFrames
    }

    /**
     * Serializes [frame] into the controller JSON uplink payload for [nodeId].
     */
    fun buildUplinkPayloadJson(nodeId: String, frame: QueuedAudioFrame): String =
        Companion.buildUplinkPayloadJson(
            nodeId = nodeId,
            pcm = frame.pcm,
            seq = frame.seq,
            sampleRateHz = frame.sampleRateHz,
            channels = frame.channels,
        )

    /**
     * Clears any queued frames without resetting monotonic sequence or counters.
     */
    @Synchronized
    fun clear() {
        ring.clear()
    }

    /**
     * Clears queued frames and resets all sequence and frame counters.
     */
    @Synchronized
    fun reset() {
        ring.clear()
        nextSeq = 0L
        droppedFrames = 0L
        enqueuedFrames = 0L
        sentFrames = 0L
    }
}
