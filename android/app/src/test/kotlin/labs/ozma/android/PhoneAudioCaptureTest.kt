package labs.ozma.android

import labs.ozma.android.node.PhoneAudioCapture
import labs.ozma.android.node.frameByteSize
import labs.ozma.android.node.isPcmSilence
import labs.ozma.android.node.splitIntoPcmFrames
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PhoneAudioCaptureTest {

    @Test
    fun frameByteSizeCalculates48kStereo20msAs3840Bytes() {
        assertEquals(3840, frameByteSize())
        assertEquals(
            PhoneAudioCapture.DEFAULT_FRAME_BYTES,
            frameByteSize(
                sampleRateHz = 48_000,
                channels = 2,
                frameDurationMs = 20,
            ),
        )
        assertEquals(640, frameByteSize(sampleRateHz = 16_000, channels = 1, frameDurationMs = 20))
        assertEquals(1920, frameByteSize(sampleRateHz = 48_000, channels = 2, frameDurationMs = 10))
    }

    @Test(expected = IllegalArgumentException::class)
    fun frameByteSizeRejectsNonPositiveSampleRate() {
        frameByteSize(sampleRateHz = 0, channels = 2, frameDurationMs = 20)
    }

    @Test
    fun isPcmSilenceDetectsZeroAndLowAmplitudeFrames() {
        val zeroFrame = ByteArray(3840)
        assertTrue(isPcmSilence(zeroFrame, threshold = 16))
        assertTrue(isPcmSilence(ByteArray(0), threshold = 0))

        // Little-endian +16 and -16 samples remain silent at threshold = 16.
        val quietFrame = byteArrayOf(
            0x10, 0x00, // +16
            0xF0.toByte(), 0xFF.toByte(), // -16
        )
        assertTrue(isPcmSilence(quietFrame, threshold = 16))
    }

    @Test
    fun isPcmSilenceDetectsAudibleSamples() {
        val loudPositive = byteArrayOf(
            0x00, 0x00,
            0x11, 0x00, // +17 > 16
        )
        assertFalse(isPcmSilence(loudPositive, threshold = 16))

        val loudNegative = byteArrayOf(
            0xEF.toByte(), 0xFF.toByte(), // -17
            0x00, 0x00,
        )
        assertFalse(isPcmSilence(loudNegative, threshold = 16))

        val minInt16 = byteArrayOf(0x00, 0x80.toByte()) // -32768
        assertFalse(isPcmSilence(minInt16, threshold = 16))
    }

    @Test
    fun splitIntoPcmFramesChunksCompleteFramesAndDropsRemainder() {
        val frameBytes = PhoneAudioCapture.DEFAULT_FRAME_BYTES
        val pcm = ByteArray(frameBytes * 2 + 123) { idx -> (idx % 251).toByte() }

        val frames = splitIntoPcmFrames(pcm, frameBytes = frameBytes)
        assertEquals(2, frames.size)
        assertEquals(frameBytes, frames[0].size)
        assertEquals(frameBytes, frames[1].size)
        assertArrayEquals(pcm.copyOfRange(0, frameBytes), frames[0])
        assertArrayEquals(pcm.copyOfRange(frameBytes, frameBytes * 2), frames[1])
    }

    @Test
    fun splitIntoPcmFramesReturnsEmptyWhenShorterThanFrame() {
        assertTrue(splitIntoPcmFrames(ByteArray(100), frameBytes = 3840).isEmpty())
        assertTrue(splitIntoPcmFrames(ByteArray(0), frameBytes = 3840).isEmpty())
    }

    @Test(expected = IllegalArgumentException::class)
    fun splitIntoPcmFramesRejectsNonPositiveFrameSize() {
        splitIntoPcmFrames(ByteArray(16), frameBytes = 0)
    }
}
