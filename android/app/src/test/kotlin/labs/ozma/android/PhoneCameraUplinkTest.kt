package labs.ozma.android

import labs.ozma.android.node.PhoneCameraAnalyzer
import labs.ozma.android.node.PhoneVideoUplinkQueue
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Base64

class PhoneCameraUplinkTest {

    @Test
    fun queueEnforcesCapacityAndDropsOldest() {
        val queue = PhoneVideoUplinkQueue(capacity = 3)
        assertEquals(0, queue.queuedCount)
        assertEquals(0L, queue.droppedCount)
        assertEquals(0L, queue.enqueuedCount)

        assertEquals(0L, queue.enqueue(byteArrayOf(1, 2), width = 640, height = 480))
        assertEquals(1L, queue.enqueue(byteArrayOf(3, 4), width = 640, height = 480))
        assertEquals(2L, queue.enqueue(byteArrayOf(5, 6), width = 640, height = 480))
        assertEquals(3, queue.queuedCount)
        assertEquals(0L, queue.droppedCount)

        // 4th frame overflows capacity=3, dropping seq=0.
        assertEquals(3L, queue.enqueue(byteArrayOf(7, 8), width = 640, height = 480))
        assertEquals(3, queue.queuedCount)
        assertEquals(1L, queue.droppedCount)
        assertEquals(4L, queue.enqueuedCount)

        val first = queue.dequeue()!!
        assertEquals(1L, first.seq)
        assertArrayEquals(byteArrayOf(3, 4), first.bytes)
        assertEquals(640, first.width)
        assertEquals(480, first.height)
        assertEquals(PhoneVideoUplinkQueue.DEFAULT_CODEC, first.codec)

        val second = queue.dequeue()!!
        assertEquals(2L, second.seq)

        val third = queue.dequeue()!!
        assertEquals(3L, third.seq)
        assertNull(queue.dequeue())
    }

    @Test
    fun queueCopiesInputBytesAndTracksSentAndReset() {
        val queue = PhoneVideoUplinkQueue(capacity = 4)
        val input = byteArrayOf(10, 20, 30)
        queue.enqueue(input, width = 1280, height = 720)
        input[0] = 99

        val frame = queue.dequeue()!!
        assertArrayEquals(byteArrayOf(10, 20, 30), frame.bytes)

        assertEquals(1L, queue.markSent())
        assertEquals(2L, queue.markSent())
        assertEquals(2L, queue.sentCount)

        queue.enqueue(byteArrayOf(1), width = 320, height = 240)
        queue.clear()
        assertEquals(0, queue.queuedCount)
        assertEquals(2L, queue.enqueuedCount)
        assertEquals(2L, queue.sentCount)

        queue.reset()
        assertEquals(0, queue.queuedCount)
        assertEquals(0L, queue.enqueuedCount)
        assertEquals(0L, queue.droppedCount)
        assertEquals(0L, queue.sentCount)
        assertEquals(0L, queue.enqueue(byteArrayOf(2), width = 320, height = 240))
    }

    @Test(expected = IllegalArgumentException::class)
    fun queueRejectsNonPositiveCapacity() {
        PhoneVideoUplinkQueue(capacity = 0)
    }

    @Test(expected = IllegalArgumentException::class)
    fun queueRejectsNonPositiveDimensions() {
        val queue = PhoneVideoUplinkQueue()
        queue.enqueue(byteArrayOf(1, 2, 3), width = 0, height = 480)
    }

    @Test
    fun buildsExpectedVideoUplinkJsonPayload() {
        val frameBytes = byteArrayOf(0xFF.toByte(), 0xD8.toByte(), 0xFF.toByte(), 0xD9.toByte())
        val json = PhoneVideoUplinkQueue.buildUplinkPayloadJson(
            nodeId = "phone-pixel-9",
            frameBytes = frameBytes,
            width = 1280,
            height = 720,
            seq = 42L,
            codec = "jpeg",
        )

        val obj = JSONObject(json)
        assertEquals("phone-pixel-9", obj.getString("node_id"))
        assertEquals(1280, obj.getInt("width"))
        assertEquals(720, obj.getInt("height"))
        assertEquals("jpeg", obj.getString("codec"))
        assertEquals(42L, obj.getLong("seq"))
        val decoded = Base64.getDecoder().decode(obj.getString("frame_base64"))
        assertArrayEquals(frameBytes, decoded)
    }

    @Test(expected = IllegalArgumentException::class)
    fun payloadBuilderRejectsBlankNodeId() {
        PhoneVideoUplinkQueue.buildUplinkPayloadJson(
            nodeId = "   ",
            frameBytes = byteArrayOf(1),
            width = 640,
            height = 480,
            seq = 0L,
        )
    }

    @Test
    fun shouldCaptureFrameThrottlesByMinInterval() {
        // Initial frame before any capture (-1L sentinel) is always captured.
        assertTrue(PhoneCameraAnalyzer.shouldCaptureFrame(lastCaptureMs = -1L, nowMs = 0L, minIntervalMs = 200L))

        // Within minIntervalMs -> throttled.
        assertFalse(PhoneCameraAnalyzer.shouldCaptureFrame(lastCaptureMs = 1000L, nowMs = 1000L, minIntervalMs = 200L))
        assertFalse(PhoneCameraAnalyzer.shouldCaptureFrame(lastCaptureMs = 1000L, nowMs = 1199L, minIntervalMs = 200L))

        // At or beyond minIntervalMs -> allowed.
        assertTrue(PhoneCameraAnalyzer.shouldCaptureFrame(lastCaptureMs = 1000L, nowMs = 1200L, minIntervalMs = 200L))
        assertTrue(PhoneCameraAnalyzer.shouldCaptureFrame(lastCaptureMs = 1000L, nowMs = 1500L, minIntervalMs = 200L))

        // Non-positive minIntervalMs disables throttling.
        assertTrue(PhoneCameraAnalyzer.shouldCaptureFrame(lastCaptureMs = 1000L, nowMs = 1001L, minIntervalMs = 0L))
        assertTrue(PhoneCameraAnalyzer.shouldCaptureFrame(lastCaptureMs = 1000L, nowMs = 1001L, minIntervalMs = -10L))
    }
}
