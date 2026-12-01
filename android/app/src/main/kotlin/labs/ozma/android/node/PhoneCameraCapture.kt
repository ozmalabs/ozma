package labs.ozma.android.node

import android.graphics.ImageFormat
import android.graphics.Rect
import android.graphics.YuvImage
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.util.Base64
import java.util.concurrent.atomic.AtomicLong

/**
 * Single queued encoded video/JPEG frame awaiting controller uplink.
 */
data class QueuedVideoFrame(
    val seq: Long,
    val bytes: ByteArray,
    val width: Int,
    val height: Int,
    val codec: String = PhoneVideoUplinkQueue.DEFAULT_CODEC,
) {
    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is QueuedVideoFrame) return false
        return seq == other.seq &&
            width == other.width &&
            height == other.height &&
            codec == other.codec &&
            bytes.contentEquals(other.bytes)
    }

    override fun hashCode(): Int {
        var result = seq.hashCode()
        result = 31 * result + bytes.contentHashCode()
        result = 31 * result + width
        result = 31 * result + height
        result = 31 * result + codec.hashCode()
        return result
    }
}

/**
 * Pure-Kotlin bounded ring buffer of encoded video/JPEG frames with drop-oldest
 * overflow accounting and JSON uplink payload construction for Phone-as-Ozma-Node camera.
 */
class PhoneVideoUplinkQueue(
    val capacity: Int = DEFAULT_CAPACITY,
    val codec: String = DEFAULT_CODEC,
) {
    companion object {
        const val DEFAULT_CAPACITY = 16
        const val DEFAULT_CODEC = "jpeg"

        /**
         * Builds the JSON uplink payload `{node_id, width, height, codec, frame_base64, seq}`.
         */
        fun buildUplinkPayloadJson(
            nodeId: String,
            frameBytes: ByteArray,
            width: Int,
            height: Int,
            seq: Long,
            codec: String = DEFAULT_CODEC,
        ): String {
            require(nodeId.isNotBlank()) { "nodeId must not be blank" }
            require(width > 0) { "width must be positive" }
            require(height > 0) { "height must be positive" }
            require(codec.isNotBlank()) { "codec must not be blank" }
            val encoded = Base64.getEncoder().encodeToString(frameBytes)
            return JSONObject()
                .put("node_id", nodeId)
                .put("width", width)
                .put("height", height)
                .put("codec", codec)
                .put("frame_base64", encoded)
                .put("seq", seq)
                .toString()
        }
    }

    init {
        require(capacity > 0) { "capacity must be positive" }
        require(codec.isNotBlank()) { "codec must not be blank" }
    }

    private val ring = ArrayDeque<QueuedVideoFrame>(capacity)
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
     * Enqueues a copy of [frameBytes] and returns its assigned monotonic sequence number.
     * Drops the oldest queued frame when the ring is at [capacity].
     */
    @Synchronized
    fun enqueue(
        frameBytes: ByteArray,
        width: Int,
        height: Int,
        codec: String = this.codec,
    ): Long {
        require(width > 0) { "width must be positive" }
        require(height > 0) { "height must be positive" }
        require(codec.isNotBlank()) { "codec must not be blank" }
        val seq = nextSeq++
        enqueuedFrames++
        if (ring.size >= capacity) {
            ring.removeFirst()
            droppedFrames++
        }
        ring.addLast(
            QueuedVideoFrame(
                seq = seq,
                bytes = frameBytes.copyOf(),
                width = width,
                height = height,
                codec = codec,
            ),
        )
        return seq
    }

    /**
     * Removes and returns the oldest queued frame, or `null` if empty.
     */
    @Synchronized
    fun dequeue(): QueuedVideoFrame? = if (ring.isEmpty()) null else ring.removeFirst()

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
    fun buildUplinkPayloadJson(nodeId: String, frame: QueuedVideoFrame): String =
        Companion.buildUplinkPayloadJson(
            nodeId = nodeId,
            frameBytes = frame.bytes,
            width = frame.width,
            height = frame.height,
            seq = frame.seq,
            codec = frame.codec,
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

/**
 * CameraX [ImageAnalysis.Analyzer] throttled by [minIntervalMs] that converts
 * `YUV_420_888` [ImageProxy] frames into bounded JPEG bytes via [YuvImage]
 * and enqueues them onto [uplinkQueue].
 */
class PhoneCameraAnalyzer(
    private val uplinkQueue: PhoneVideoUplinkQueue,
    private val minIntervalMs: Long = DEFAULT_MIN_INTERVAL_MS,
    private val jpegQuality: Int = DEFAULT_JPEG_QUALITY,
    private val maxFrameBytes: Int = DEFAULT_MAX_FRAME_BYTES,
    private val clockMs: () -> Long = { System.currentTimeMillis() },
    private val onFrameQueued: ((seq: Long, width: Int, height: Int, byteCount: Int) -> Unit)? = null,
) : ImageAnalysis.Analyzer {

    private val lastCaptureMs = AtomicLong(NO_CAPTURE_YET)

    override fun analyze(imageProxy: ImageProxy) {
        try {
            val nowMs = clockMs()
            val prevMs = lastCaptureMs.get()
            if (!shouldCaptureFrame(prevMs, nowMs, minIntervalMs)) {
                return
            }
            if (!lastCaptureMs.compareAndSet(prevMs, nowMs)) {
                return
            }

            if (imageProxy.format != ImageFormat.YUV_420_888 || imageProxy.planes.size < 3) {
                return
            }
            val width = imageProxy.width
            val height = imageProxy.height
            if (width <= 0 || height <= 0) {
                return
            }

            val nv21 = yuv420888ToNv21(imageProxy) ?: return
            val jpegBytes = compressBoundedJpeg(
                nv21 = nv21,
                width = width,
                height = height,
                initialQuality = jpegQuality.coerceIn(10, 100),
                maxBytes = maxFrameBytes,
            ) ?: return

            val seq = uplinkQueue.enqueue(jpegBytes, width, height)
            onFrameQueued?.invoke(seq, width, height, jpegBytes.size)
        } finally {
            imageProxy.close()
        }
    }

    private fun compressBoundedJpeg(
        nv21: ByteArray,
        width: Int,
        height: Int,
        initialQuality: Int,
        maxBytes: Int,
    ): ByteArray? {
        val yuvImage = YuvImage(nv21, ImageFormat.NV21, width, height, null)
        val rect = Rect(0, 0, width, height)
        val out = ByteArrayOutputStream()
        if (!yuvImage.compressToJpeg(rect, initialQuality, out)) {
            return null
        }
        var bytes = out.toByteArray()
        if (maxBytes > 0 && bytes.size > maxBytes) {
            val fallbackQuality = minOf(initialQuality - 25, 40).coerceAtLeast(25)
            if (fallbackQuality < initialQuality) {
                out.reset()
                if (!yuvImage.compressToJpeg(rect, fallbackQuality, out)) {
                    return null
                }
                bytes = out.toByteArray()
            }
            if (bytes.size > maxBytes) {
                return null
            }
        }
        return bytes
    }

    private fun yuv420888ToNv21(imageProxy: ImageProxy): ByteArray? {
        val width = imageProxy.width
        val height = imageProxy.height
        val ySize = width * height
        val chromaWidth = (width + 1) / 2
        val chromaHeight = (height + 1) / 2
        val nv21 = ByteArray(ySize + chromaWidth * chromaHeight * 2)

        val yPlane = imageProxy.planes[0]
        val uPlane = imageProxy.planes[1]
        val vPlane = imageProxy.planes[2]

        val yBuffer = yPlane.buffer.duplicate().apply { rewind() }
        val yRowStride = yPlane.rowStride
        val yPixelStride = yPlane.pixelStride
        val yRowBuffer = ByteArray(yRowStride)
        for (row in 0 until height) {
            val toRead = minOf(yRowStride, yBuffer.remaining())
            if (toRead <= 0) break
            yBuffer.get(yRowBuffer, 0, toRead)
            if (yPixelStride == 1) {
                System.arraycopy(yRowBuffer, 0, nv21, row * width, minOf(width, toRead))
            } else {
                for (col in 0 until width) {
                    val idx = col * yPixelStride
                    if (idx < toRead) {
                        nv21[row * width + col] = yRowBuffer[idx]
                    }
                }
            }
        }

        val uBuffer = uPlane.buffer.duplicate().apply { rewind() }
        val vBuffer = vPlane.buffer.duplicate().apply { rewind() }
        val uRowStride = uPlane.rowStride
        val vRowStride = vPlane.rowStride
        val uPixelStride = uPlane.pixelStride
        val vPixelStride = vPlane.pixelStride
        val uRowBuffer = ByteArray(uRowStride)
        val vRowBuffer = ByteArray(vRowStride)

        var uvOut = ySize
        for (row in 0 until chromaHeight) {
            val uToRead = minOf(uRowStride, uBuffer.remaining())
            val vToRead = minOf(vRowStride, vBuffer.remaining())
            if (uToRead <= 0 || vToRead <= 0) break
            uBuffer.get(uRowBuffer, 0, uToRead)
            vBuffer.get(vRowBuffer, 0, vToRead)
            for (col in 0 until chromaWidth) {
                val vIdx = col * vPixelStride
                val uIdx = col * uPixelStride
                nv21[uvOut++] = if (vIdx < vToRead) vRowBuffer[vIdx] else 0
                nv21[uvOut++] = if (uIdx < uToRead) uRowBuffer[uIdx] else 0
            }
        }

        return nv21
    }

    companion object {
        const val DEFAULT_MIN_INTERVAL_MS = 200L
        const val DEFAULT_JPEG_QUALITY = 70
        const val DEFAULT_MAX_FRAME_BYTES = 256 * 1024
        private const val NO_CAPTURE_YET = -1L

        /**
         * Pure-JVM throttling predicate: returns `true` when no frame has been
         * captured yet ([lastCaptureMs] < 0), when [minIntervalMs] <= 0, or when
         * at least [minIntervalMs] milliseconds have elapsed since [lastCaptureMs].
         */
        fun shouldCaptureFrame(
            lastCaptureMs: Long,
            nowMs: Long,
            minIntervalMs: Long = DEFAULT_MIN_INTERVAL_MS,
        ): Boolean {
            if (minIntervalMs <= 0L) return true
            if (lastCaptureMs < 0L) return true
            return (nowMs - lastCaptureMs) >= minIntervalMs
        }
    }
}
