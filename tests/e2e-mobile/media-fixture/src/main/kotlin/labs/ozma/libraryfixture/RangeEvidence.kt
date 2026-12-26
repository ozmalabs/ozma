package labs.ozma.libraryfixture

import java.io.IOException

internal const val MAX_ASSET = 65536
internal const val CHUNK = 1024
internal const val MAX_CALLS = 4096

/** Thread-safe absolute reads. Fill the player's request across short backing reads unless at EOF. */
internal class RangeBytes(input: ByteArray, private val failReads: Boolean = false, account: Boolean = false) {
    init { require(input.size in 1..MAX_ASSET) }
    private val bytes = input.copyOf()
    private val accounting = if (account) RangeAccounting(bytes.size) else null
    private val trace = mutableListOf<String>()
    private var calls = 0
    private var chunks = 0
    private var delivered = 0L
    private var eof = 0
    private var shorts = 0
    private var low = Int.MAX_VALUE
    private var high = 0
    private var failures = 0
    private var injected = 0
    private var closed = false

    @Synchronized fun size(): Long {
        if (closed) throw IOException("Closed source")
        return bytes.size.toLong()
    }

    @Synchronized fun read(position: Long, target: ByteArray, offset: Int, size: Int): Int {
        if (closed) throw IOException("Closed source")
        if (++calls > MAX_CALLS || position < 0 || size < 0 || offset < 0 || offset > target.size - size) {
            failures++
            throw IOException("Invalid read #$calls position=$position offset=$offset size=$size capacity=${target.size}")
        }
        val result = when {
            size == 0 -> 0
            position >= bytes.size -> { eof++; -1 }
            failReads -> {
                failures++
                injected++
                throw IOException("Injected fixture read failure at $position")
            }
            else -> {
                val start = position.toInt()
                val count = minOf(size, bytes.size - start)
                var copied = 0
                while (copied < count) {
                    val n = minOf(CHUNK, count - copied)
                    bytes.copyInto(target, offset + copied, start + copied, start + copied + n)
                    copied += n
                    chunks++
                }
                if (count < size) shorts++
                low = minOf(low, start)
                high = maxOf(high, start + count)
                delivered += count
                count
            }
        }
        if (trace.size < 8) trace += "$position,$size,$result"
        if (result > 0) accounting?.record(position.toInt(), result)
        return result
    }

    @Synchronized fun close() { closed = true }
    @Synchronized fun accountingReport(): String? = if (closed) accounting?.report() else null
    @Synchronized fun injectedReads() = injected
    @Synchronized fun summary() = "reads=$calls,$chunks,$delivered,$low,$high,$shorts,$eof;trace=${trace.joinToString(":")}"

    @Synchronized fun verifiedReport(): String {
        check(closed && failures == 0 && calls in 1..MAX_CALLS && low == 0 && high in 1..bytes.size &&
            delivered >= high && chunks > 0) { "Invalid reads closed=$closed failures=$failures ${summary()}" }
        return "size=${bytes.size};${summary()}"
    }
}

internal data class RangeJourney(val duration: Int, val red: FrameSample, val forward: Int,
                                val green: FrameSample, val backward: Int, val returned: FrameSample,
                                val last: Int, val blue: FrameSample) {
    fun report(): String {
        check(duration in 11800..12200 && red.ms in 500..3500 && red.red() && red.updates >= 2) {
            "Initial playback duration=$duration red=$red"
        }
        check(forward in 5750..6250 && green.ms in 6200..7700 && green.ms >= forward + 150 &&
            green.green() && green.updates > red.updates) { "Forward seek=$forward frame=$green" }
        check(backward in 1750..2250 && returned.ms in 2200..3500 && returned.ms >= backward + 150 &&
            returned.red() && returned.updates > green.updates) { "Backward seek=$backward frame=$returned" }
        check(last in 8750..9250 && blue.ms in 9200..11500 && blue.ms >= last + 150 &&
            blue.blue() && blue.updates > returned.updates) { "Last seek=$last frame=$blue" }
        return "duration=$duration;red=${red.report()};forward=$forward;green=${green.report()};" +
            "backward=$backward;returned=${returned.report()};last=$last;blue=${blue.report()}"
    }
}
