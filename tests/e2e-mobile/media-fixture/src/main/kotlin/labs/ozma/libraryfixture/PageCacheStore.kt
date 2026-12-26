package labs.ozma.libraryfixture

import java.io.IOException
import java.util.LinkedHashMap

/** Test-only local source. Expected bytes never enter the player's destination. */
internal class PageCacheStore(
    input: ByteArray,
    expected: ByteArray,
    private val failFetch: Boolean = false,
) {
    init { require(input.size in 1..MAX_ASSET && input.size == expected.size) }

    private val backing = input.copyOf()
    private val reference = expected.copyOf()
    private val accounting = RangeAccounting(input.size)
    private val trace = mutableListOf<String>()
    private var low = Int.MAX_VALUE
    private var high = 0
    private var chunks = 0
    private var shorts = 0
    private var eof = 0
    private val pages = LinkedHashMap<Int, ByteArray>(8, 0.75f, true)
    private var closed = false
    private var calls = 0
    private var failures = 0
    private var injected = 0
    private var compared = 0
    private var checkedBytes = 0L
    private var touches = 0
    private var hits = 0
    private var fetches = 0
    private var fetched = 0L
    private var evictions = 0
    private var peak = 0

    private fun page(index: Int): ByteArray {
        touches++
        pages[index]?.let { hits++; return it }
        if (failFetch) {
            injected++
            throw IOException("Injected cache fetch failure")
        }
        val start = index * PAGE
        val length = minOf(PAGE, backing.size - start)
        if (pages.size == CAPACITY) {
            val oldest = pages.entries.iterator()
            val recycled = oldest.next().value
            oldest.remove()
            recycled.fill(0)
            evictions++
        }
        val data = backing.copyOfRange(start, start + length)
        pages[index] = data
        fetches++
        fetched += length
        peak = maxOf(peak, pages.size)
        return data
    }

    @Synchronized fun size(): Long {
        if (closed) throw IOException("Closed cache")
        return backing.size.toLong()
    }

    @Synchronized fun read(position: Long, target: ByteArray, offset: Int, size: Int): Int {
        if (closed) throw IOException("Closed cache")
        try {
            if (++calls > MAX_CALLS || position < 0 || offset < 0 || size < 0 || offset > target.size - size) {
                throw IOException("Invalid cache request #$calls")
            }
            val result = when {
                size == 0 -> 0
                position >= backing.size -> -1
                else -> {
                    var copied = 0
                    var cursor = position.toInt()
                    var current: ByteArray? = null
                    while (copied < size && cursor < backing.size) {
                        var remaining = minOf(CHUNK, size - copied, backing.size - cursor)
                        while (remaining > 0) {
                            val inside = cursor % PAGE
                            val data = current ?: page(cursor / PAGE)
                            val count = minOf(remaining, data.size - inside)
                            data.copyInto(target, offset + copied, inside, inside + count)
                            current = if (inside + count == data.size) null else data
                            cursor += count
                            copied += count
                            remaining -= count
                        }
                        chunks++
                    }
                    copied
                }
            }
            val expected = when {
                size == 0 -> 0
                position >= reference.size -> -1
                else -> minOf(size, reference.size - position.toInt())
            }
            if (expected != result) throw IOException("Length mismatch at request #$calls")
            for (i in 0 until result) {
                if (target[offset + i] != reference[position.toInt() + i]) {
                    throw IOException("Byte mismatch at request #$calls index=$i")
                }
            }
            if (trace.size < 8) trace += "$position,$size,$result"
            if (result == -1) eof++
            if (result > 0) {
                compared++
                checkedBytes += result
                if (result < size) shorts++
                low = minOf(low, position.toInt())
                high = maxOf(high, position.toInt() + result)
                accounting.record(position.toInt(), result)
            }
            return result
        } catch (e: IOException) {
            failures++
            throw e
        }
    }

    @Synchronized fun close() {
        if (closed) return
        closed = true
        pages.values.forEach { it.fill(0) }
        pages.clear()
        backing.fill(0)
        reference.fill(0)
    }

    @Synchronized fun injectedReads() = injected
    @Synchronized fun residentPages() = pages.size
    @Synchronized fun summary() = "calls=$calls failures=$failures compared=$compared touches=$touches fetches=$fetches"

    // Sparse probes may touch one byte per page. Only the playback path has the legacy span gate.
    @Synchronized fun probeReport(): String = auditedReports().actual

    @Synchronized fun reports(): CacheReports {
        check(low == 0 && checkedBytes >= high && calls in 1..MAX_CALLS) { summary() }
        return auditedReports()
    }

    private fun auditedReports(): CacheReports {
        check(closed && pages.isEmpty() && failures == 0 && compared > 0) { summary() }
        val reads = "size=${backing.size};reads=$calls,$chunks,$checkedBytes,$low,$high,$shorts,$eof;" +
            "trace=${trace.joinToString(":")}"
        val replay = checkNotNull(accounting.report())
        val metrics = "$PAGE,$CAPACITY,$touches,$fetches,$fetched"
        val unique = replay.substringAfter(";unique=").substringBefore(';').toLong()
        val repeated = replay.substringAfter(";repeat=").substringBefore(';').toLong()
        check(unique + repeated == checkedBytes && replay.startsWith("v1;positive=$compared;") && replay.endsWith(";lru=$metrics") &&
            hits + fetches == touches && peak == minOf(fetches, CAPACITY) && evictions == fetches - peak) {
            "Same-run accounting mismatch: $metrics vs $replay"
        }
        return CacheReports(reads, replay,
            "v1;checked=$compared,$checkedBytes;actual=$metrics;hits=$hits;evictions=$evictions;peak=$peak;resident=0")
    }

    private companion object {
        const val PAGE = 4096
        const val CAPACITY = 4
    }
}

internal data class CacheReports(val reads: String, val replay: String, val actual: String)
