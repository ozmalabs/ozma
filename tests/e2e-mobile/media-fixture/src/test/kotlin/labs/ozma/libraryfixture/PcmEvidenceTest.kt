package labs.ozma.libraryfixture

import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.PI
import kotlin.math.sin
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class PcmEvidenceTest {
    private fun measure(floating: Boolean = false, signal: (Double) -> Double): ToneMeasurement {
        val window = PcmWindow()
        val stride = if (floating) 4 else 2
        for (base in 0 until PCM_SKIP + PCM_COUNT step 1024) {
            val data = ByteBuffer.allocate(1024 * stride + 16).order(ByteOrder.nativeOrder())
            data.position(8)
            repeat(1024) { i ->
                val n = base + i
                val x = if (n < PCM_SKIP || n >= PCM_SKIP + PCM_COUNT) 0.9 else signal(2 * PI * n / PCM_RATE)
                if (floating) data.putFloat(x.toFloat()) else data.putShort((x * 32767).toInt().toShort())
            }
            window.append(data, 8, 1024 * stride, floating)
        }
        assertEquals(PCM_COUNT, window.count)
        return window.analyze()
    }

    @Test fun detectsBothFrequenciesWithOffsetPaddingPrimingAndTail() {
        for (floating in listOf(false, true)) {
            val english = measure(floating) { 0.125 * sin(440 * it + 0.7) }
            val french = measure(floating) { 0.125 * sin(880 * it + 1.4) }
            english.verify("eng")
            french.verify("fra")
            assertEquals(440, english.hz)
            assertEquals(880, french.hz)
            assertEquals(1000, english.power440)
            assertEquals(1000, french.power880)
            assertThrows(IllegalStateException::class.java) { english.verify("fra") }
            assertThrows(IllegalStateException::class.java) { french.verify("eng") }
        }
    }

    @Test fun rejectsSilenceDcWeakLoudMixedAndOffFrequency() {
        for (bad in listOf(measure { 0.0 }, measure { 0.08 }, measure { 0.001 * sin(440 * it) },
            measure { 0.8 * sin(440 * it) }, measure { 0.1 * sin(440 * it) + 0.1 * sin(880 * it) },
            measure { 0.125 * sin(442 * it) }, measure { 0.1 * sin(440 * it) + 0.02 * sin(880 * it) })) {
            assertThrows(IllegalStateException::class.java) { bad.verify("eng") }
        }
    }

    @Test fun rejectsTruncatedMisalignedAndInvalidFloatBuffers() {
        val window = PcmWindow()
        val data = ByteBuffer.allocate(16).order(ByteOrder.nativeOrder())
        window.append(data, 0, 16, false)
        assertThrows(IllegalStateException::class.java) { window.analyze() }
        assertThrows(IllegalArgumentException::class.java) { window.append(data, 0, 3, false) }
        assertThrows(IllegalArgumentException::class.java) { window.append(data, 4, 16, true) }
        assertThrows(IllegalArgumentException::class.java) { window.append(data, -1, 4, true) }
        for (bad in listOf(Float.NaN, Float.POSITIVE_INFINITY, 2f)) {
            data.putFloat(0, bad)
            assertThrows(IllegalStateException::class.java) { window.append(data, 0, 4, true) }
        }
    }

    @Test fun verifiesLanguageMappingDistinctIndicesAndCounts() {
        val eng = PcmResult(3, "s16", 31, 29, ToneMeasurement(440, 88, 999, 0))
        val fra = PcmResult(1, "f32", 32, 29, ToneMeasurement(878, 89, 0, 998))
        assertEquals("rate=48000;channels=1;skip=4800;samples=24000;" +
            "eng=3,s16,31,29,440,88,999,0;fra=1,f32,32,29,878,89,0,998;release=ok", pcmReport(eng, fra))
        for (bad in listOf(eng.copy(index = 1), eng.copy(index = -1), eng.copy(packets = 97),
            eng.copy(buffers = 0), eng.copy(encoding = "u8"), eng.copy(tone = fra.tone))) {
            assertThrows(IllegalStateException::class.java) { pcmReport(bad, fra) }
        }
    }

    @Test fun checksFrequencyAndPowerLimitsIndependently() {
        val edge = ToneMeasurement(436, 40, 900, 10)
        edge.verify("eng")
        edge.copy(hz = 444, rms = 160).verify("eng")
        for (bad in listOf(edge.copy(hz = 435), edge.copy(rms = 39), edge.copy(rms = 161),
            edge.copy(power440 = 899), edge.copy(power880 = 11))) {
            assertThrows(IllegalStateException::class.java) { bad.verify("eng") }
        }
    }
}
