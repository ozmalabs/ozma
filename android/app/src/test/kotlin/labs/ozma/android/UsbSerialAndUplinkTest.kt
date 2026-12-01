package labs.ozma.android

import labs.ozma.android.node.PhoneAudioCapture
import labs.ozma.android.node.PhoneAudioUplinkQueue
import labs.ozma.android.usb.UsbSerialLineBuffer
import labs.ozma.android.usb.cdcSetLineCodingPayload
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test
import java.util.Base64

class UsbSerialAndUplinkTest {

    @Test
    fun usbSerialLineBufferSplitsCrlfLfAndSanitizesControlChars() {
        val buffer = UsbSerialLineBuffer(maxLines = 4, maxPendingChars = 64)

        val first = buffer.append("boot\u0000ing\u0007...\r\nready\t1\npart")
        assertEquals(listOf("booting...", "ready\t1"), first)
        assertEquals("part", buffer.pendingLine())

        val second = buffer.append("ial\u001B\r")
        assertEquals(emptyList<String>(), second)
        assertEquals("partial", buffer.pendingLine())

        val third = buffer.append("\ndone\n")
        assertEquals(listOf("partial", "done"), third)
        assertEquals(listOf("booting...", "ready\t1", "partial", "done"), buffer.lines())
        assertEquals("", buffer.pendingLine())
    }

    @Test
    fun usbSerialLineBufferEnforcesMaxLinesAndMaxPendingCap() {
        val buffer = UsbSerialLineBuffer(maxLines = 2, maxPendingChars = 8)

        buffer.append("line1\nline2\nline3\n")
        assertEquals(listOf("line2", "line3"), buffer.lines())

        val overflowed = buffer.append("abcdefghij")
        assertEquals(listOf("abcdefgh"), overflowed)
        assertEquals("ij", buffer.pendingLine())
        assertEquals(listOf("line3", "abcdefgh"), buffer.lines())
        assertEquals("line3\nabcdefgh\nij", buffer.allText())
    }

    @Test
    fun cdcSetLineCodingPayloadEncodesLittleEndianBaudAndFormat() {
        val payload115200 = cdcSetLineCodingPayload(115_200)
        assertArrayEquals(
            byteArrayOf(
                0x00,
                0xC2.toByte(),
                0x01,
                0x00,
                0x00, // 1 stop bit
                0x00, // no parity
                0x08, // 8 data bits
            ),
            payload115200,
        )

        val payload9600 = cdcSetLineCodingPayload(
            baudRate = 9_600,
            stopBits = 2,
            parityType = 2,
            dataBits = 7,
        )
        assertArrayEquals(
            byteArrayOf(
                0x80.toByte(),
                0x25,
                0x00,
                0x00,
                0x02,
                0x02,
                0x07,
            ),
            payload9600,
        )
    }

    @Test(expected = IllegalArgumentException::class)
    fun cdcSetLineCodingPayloadRejectsInvalidBaudRate() {
        cdcSetLineCodingPayload(0)
    }

    @Test
    fun phoneAudioUplinkQueueDropsOldestOnOverflowAndBuildsJsonPayload() {
        val queue = PhoneAudioUplinkQueue(
            capacity = 2,
            sampleRateHz = PhoneAudioCapture.DEFAULT_SAMPLE_RATE_HZ,
            channels = PhoneAudioCapture.DEFAULT_CHANNELS,
        )

        val f0 = byteArrayOf(0x01, 0x02, 0x03, 0x04)
        val f1 = byteArrayOf(0x05, 0x06, 0x07, 0x08)
        val f2 = byteArrayOf(0x09, 0x0A, 0x0B, 0x0C)

        assertEquals(0L, queue.enqueue(f0))
        assertEquals(1L, queue.enqueue(f1))
        assertEquals(2L, queue.enqueue(f2))

        assertEquals(3L, queue.enqueuedCount)
        assertEquals(1L, queue.droppedCount)
        assertEquals(2, queue.queuedCount)

        val dequeued1 = queue.dequeue()
        assertNotNull(dequeued1)
        assertEquals(1L, dequeued1!!.seq)
        assertArrayEquals(f1, dequeued1.pcm)

        val json = JSONObject(queue.buildUplinkPayloadJson("phone-pixel-9", dequeued1))
        assertEquals("phone-pixel-9", json.getString("node_id"))
        assertEquals(48_000, json.getInt("sample_rate_hz"))
        assertEquals(2, json.getInt("channels"))
        assertEquals(1L, json.getLong("seq"))
        assertArrayEquals(f1, Base64.getDecoder().decode(json.getString("pcm_base64")))

        val dequeued2 = queue.dequeue()
        assertNotNull(dequeued2)
        assertEquals(2L, dequeued2!!.seq)
        assertNull(queue.dequeue())
        assertEquals(1L, queue.markSent())
    }
}
