package labs.ozma.libraryfixture

import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.roundToInt
import kotlin.math.sin
import kotlin.math.sqrt

internal const val PCM_RATE = 48000
internal const val PCM_SKIP = 4800
internal const val PCM_COUNT = 24000

/** Retain half a second after a 100 ms priming interval. Never retain an entire track. */
internal class PcmWindow {
    private val samples = DoubleArray(PCM_COUNT)
    private var received = 0
    val full get() = received == PCM_SKIP + PCM_COUNT
    val count get() = maxOf(0, received - PCM_SKIP)

    fun append(buffer: ByteBuffer, offset: Int, size: Int, floating: Boolean) {
        val bytes = if (floating) 4 else 2
        require(size > 0 && size % bytes == 0 && offset >= 0 && offset <= buffer.limit() - size) {
            "Invalid PCM region offset=$offset size=$size limit=${buffer.limit()} stride=$bytes"
        }
        val input = buffer.duplicate().order(ByteOrder.nativeOrder())
        input.position(offset)
        input.limit(offset + size)
        while (!full && input.hasRemaining()) {
            val value = if (floating) input.float.toDouble() else input.short / 32768.0
            check(value.isFinite() && abs(value) <= 1.0) { "Invalid PCM sample at $received" }
            if (received >= PCM_SKIP) samples[received - PCM_SKIP] = value
            received++
        }
    }

    fun analyze(): ToneMeasurement {
        check(full) { "Incomplete PCM: $count/$PCM_COUNT" }
        var armed = false
        var crossings = 0
        var first = -1
        var last = -1
        var energy = 0.0
        var c440 = 0.0
        var s440 = 0.0
        var c880 = 0.0
        var s880 = 0.0
        for ((i, x) in samples.withIndex()) {
            // Count positive crossings with hysteresis, independently of the two spectral bins.
            if (x < -0.02) armed = true
            if (armed && x > 0.02) {
                if (first < 0) first = i
                last = i
                crossings++
                armed = false
            }
            energy += x * x
            val angle = 2 * PI * 440 * i / PCM_RATE
            c440 += x * cos(angle)
            s440 += x * sin(angle)
            c880 += x * cos(2 * angle)
            s880 += x * sin(2 * angle)
        }
        // Both bins contain a whole number of periods. Normalize against all energy, including DC.
        fun share(c: Double, s: Double) = if (energy == 0.0) 0 else
            (2000 * (c * c + s * s) / (PCM_COUNT * energy)).roundToInt()
        // Use complete cycles only; the analysis window may start at any phase.
        val hz = if (crossings < 2) 0 else ((crossings - 1.0) * PCM_RATE / (last - first)).roundToInt()
        return ToneMeasurement(hz, (1000 * sqrt(energy / PCM_COUNT)).roundToInt(),
            share(c440, s440), share(c880, s880))
    }
}

internal data class ToneMeasurement(val hz: Int, val rms: Int, val power440: Int, val power880: Int) {
    fun verify(language: String) {
        require(language == "eng" || language == "fra")
        val english = language == "eng"
        val expected = if (english) 440 else 880
        val target = if (english) power440 else power880
        val other = if (english) power880 else power440
        check(hz in expected - 4..expected + 4 && rms in 40..160 && target in 900..1000 && other in 0..10) {
            "$language expected ${expected}Hz: $this"
        }
    }
}

internal data class PcmResult(val index: Int, val encoding: String, val packets: Int,
                              val buffers: Int, val tone: ToneMeasurement) {
    fun report(language: String): String {
        check(index >= 0 && encoding in setOf("s16", "f32") && packets in 1..96 && buffers in 1..96)
        tone.verify(language)
        return "$index,$encoding,$packets,$buffers,${tone.hz},${tone.rms},${tone.power440},${tone.power880}"
    }
}

internal fun pcmReport(english: PcmResult, french: PcmResult): String {
    check(english.index != french.index) { "Duplicate audio track" }
    return "rate=$PCM_RATE;channels=1;skip=$PCM_SKIP;samples=$PCM_COUNT;" +
        "eng=${english.report("eng")};fra=${french.report("fra")};release=ok"
}
