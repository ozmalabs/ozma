package labs.ozma.libraryfixture

import java.io.IOException
import kotlin.random.Random
import org.junit.Assert.*
import org.junit.Test

class RangeAccountingTest {
    @Test fun identicalLegacyReportsCanHideDifferentCoverageAndFetches() {
        fun run(lastPage: Int): Pair<String, String?> {
            val source = RangeBytes(ByteArray(5 * 4096), account = true)
            val buffer = ByteArray(4096)
            for (page in listOf(0, 1, 2, 4, 0, 1, 2, 4, lastPage)) {
                source.read(page * 4096L, buffer, 0, buffer.size)
            }
            source.close()
            return source.verifiedReport() to source.accountingReport()
        }
        val hole = run(4)
        val full = run(3)
        assertEquals(hole.first, full.first)
        assertEquals("v1;positive=9;unique=16384;repeat=20480;lru=4096,4,9,4,16384", hole.second)
        assertEquals("v1;positive=9;unique=20480;repeat=16384;lru=4096,4,9,5,20480", full.second)
    }

    @Test fun gapsOverlapBackwardAndTailCountOnlyDeliveredBytes() {
        val source = RangeBytes(ByteArray(8200), account = true)
        val buffer = ByteArray(100)
        assertEquals(10, source.read(0, buffer, 4, 10))
        assertEquals(20, source.read(4090, buffer, 2, 20))
        assertEquals(8, source.read(8192, buffer, 0, 100))
        assertEquals(10, source.read(5, buffer, 0, 10))
        assertEquals(-1, source.read(Long.MAX_VALUE, buffer, 0, 8))
        assertEquals(0, source.read(0, buffer, buffer.size, 0))
        assertNull(source.accountingReport())
        source.close()
        source.close()
        assertEquals("v1;positive=4;unique=43;repeat=5;lru=4096,4,5,3,8200", source.accountingReport())
    }

    @Test fun hitRefreshesRecencyBeforeEvictionAndTailRefetch() {
        val source = RangeBytes(ByteArray(16385), account = true)
        val dest = ByteArray(1)
        // Refresh page 0. Page 1, not 0, is evicted on the first touch of page 4.
        for (page in listOf(0, 1, 2, 3, 0, 4, 0, 1, 2, 3, 4)) {
            source.read(page * 4096L, dest, 0, 1)
        }
        source.close()
        assertEquals("v1;positive=11;unique=5;repeat=6;lru=4096,4,11,9,28674", source.accountingReport())
    }

    @Test fun allCallsBeyondTraceAndExactPageEnds() {
        val source = RangeBytes(ByteArray(MAX_ASSET), account = true)
        val dest = ByteArray(4096)
        repeat(MAX_CALLS) { source.read((it % 16) * 4096L, dest, 0, dest.size) }
        assertThrows(IOException::class.java) { source.read(0, dest, 0, 1) }
        source.close()
        val report = source.accountingReport()
        assertEquals("v1;positive=4096;unique=65536;repeat=16711680;lru=4096,4,4096,4096,16777216", report)
        assertEquals(report, source.accountingReport())
        assertEquals(8, source.summary().substringAfter("trace=").split(':').size)
        assertThrows(IllegalStateException::class.java) { source.verifiedReport() }
    }

    @Test fun disabledAndFailurePathsRemainUnchanged() {
        val plain = RangeBytes(ByteArray(8))
        plain.close()
        assertNull(plain.accountingReport())
        val broken = RangeBytes(ByteArray(8), failReads = true, account = true)
        assertThrows(IOException::class.java) { broken.read(0, ByteArray(8), 0, 8) }
        assertEquals(1, broken.injectedReads())
        broken.close()
        assertEquals("v1;positive=0;unique=0;repeat=0;lru=4096,4,0,0,0", broken.accountingReport())
        assertThrows(IllegalStateException::class.java) { broken.verifiedReport() }
        val incomplete = RangeAccounting(10)
        incomplete.record(1, Int.MAX_VALUE)
        assertNull(incomplete.report())
    }

    @Test fun deterministicDifferentialReadsAndIndependentOracle() {
        val asset = ByteArray(25829) { (it * 19).toByte() }
        val plain = RangeBytes(asset)
        val measured = RangeBytes(asset, account = true)
        val random = Random(6957)
        val seen = BooleanArray(asset.size)
        val pages = linkedSetOf<Int>()
        var positive = 0
        var repeatBytes = 0
        var touches = 0
        var misses = 0
        var fetched = 0
        repeat(590) { i ->
            val start = if (i == 0) 0 else random.nextInt(asset.size + 500)
            val request = random.nextInt(9600)
            val a = ByteArray(request + 6) { 77 }
            val b = a.copyOf()
            val count = plain.read(start.toLong(), a, 3, request)
            assertEquals(count, measured.read(start.toLong(), b, 3, request))
            assertArrayEquals(a, b)
            if (count > 0) positive++
            var previous = -1
            for (offset in start until start + count) {
                if (seen[offset]) repeatBytes++
                seen[offset] = true
                val page = offset / 4096
                if (page == previous) continue
                previous = page
                touches++
                if (!pages.remove(page)) {
                    misses++
                    fetched += minOf(4096, asset.size - page * 4096)
                    if (pages.size == 4) pages.remove(pages.first())
                }
                pages.add(page)
            }
        }
        plain.close()
        measured.close()
        assertEquals(plain.verifiedReport(), measured.verifiedReport())
        assertEquals("v1;positive=$positive;unique=${seen.count { it }};repeat=$repeatBytes;" +
            "lru=4096,4,$touches,$misses,$fetched", measured.accountingReport())
    }
}
