package labs.ozma.libraryfixture

import java.io.IOException
import kotlin.random.Random
import org.junit.Assert.*
import org.junit.Test

class PageCacheStoreTest {
    private val asset = Random(35).nextBytes(25829)

    @Test fun hostedSparseProbeForcesEvictionIndependentlyOfPlayerCaching() {
        val source = PageCacheStore(asset, asset.copyOf())
        val target = ByteArray(4)
        for (page in listOf(0, 1, 2, 3, 0, 4, 0, 1)) {
            assertEquals(1, source.read(page * 4096L, target, 1, 1))
        }
        source.close()
        assertEquals("v1;checked=8,8;actual=4096,4,8,6,24576;hits=2;evictions=2;peak=4;resident=0",
            source.probeReport())
        assertThrows(IllegalStateException::class.java) { source.reports() }
    }

    @Test fun comparesEveryByteWithBaselineAndIndependentReplay() {
        val baseline = RangeBytes(asset, account = true)
        val cached = PageCacheStore(asset, asset.copyOf())
        val random = Random(590)
        repeat(590) { i ->
            val position = when (i) { 0 -> 0; 1 -> 4095; else -> random.nextInt(asset.size + 600) }
            val size = if (i == 0) 65536 else random.nextInt(10000)
            val a = ByteArray(size + 8) { 77 }
            val b = a.copyOf()
            assertEquals(baseline.read(position.toLong(), a, 3, size), cached.read(position.toLong(), b, 3, size))
            assertArrayEquals(a, b)
            assertTrue(cached.residentPages() <= 4)
        }
        baseline.close()
        cached.close()
        val reports = cached.reports()
        assertEquals(baseline.verifiedReport(), reports.reads)
        assertEquals(baseline.accountingReport(), reports.replay)
        assertEquals(0, cached.residentPages())
    }

    @Test fun refreshesLruAndRefetchesClippedTail() {
        val bytes = asset.copyOf(16385)
        val cached = PageCacheStore(bytes, bytes.copyOf())
        val dest = ByteArray(8)
        for (page in listOf(0, 1, 2, 3, 0, 4, 0, 1, 2, 3, 4)) {
            assertEquals(1, cached.read(page * 4096L, dest, 4, 1))
            assertEquals(bytes[page * 4096], dest[4])
        }
        cached.close()
        assertEquals("v1;checked=11,11;actual=4096,4,11,9,28674;hits=2;evictions=5;peak=4;resident=0",
            cached.probeReport())
        assertThrows(IllegalStateException::class.java) { cached.reports() }
    }

    @Test fun crossPageAndShortTailPreserveDestinationAndCloseTwice() {
        val source = PageCacheStore(asset, asset.copyOf())
        val dest = ByteArray(32) { 37 }
        assertEquals(asset.size.toLong(), source.size())
        assertEquals(0, source.read(0, dest, 32, 0))
        assertEquals(-1, source.read(Long.MAX_VALUE, dest, 0, 1))
        assertEquals(-1, source.read(asset.size.toLong(), dest, 0, 2))
        assertEquals(0, source.residentPages())
        assertEquals(4, source.read(4094, dest, 3, 4))
        assertEquals(2, source.read(asset.size - 2L, dest, 8, 20))
        val expected = ByteArray(32) { 37 }
        asset.copyInto(expected, 3, 4094, 4098)
        asset.copyInto(expected, 8, asset.size - 2)
        assertArrayEquals(expected, dest)
        source.close()
        source.close()
        assertEquals(0, source.residentPages())
        assertThrows(IOException::class.java) { source.read(0, dest, 0, 1) }
        assertThrows(IOException::class.java) { source.size() }
    }

    @Test fun rejectsInvalidRequestsAndInjectedFetchWithoutFallback() {
        val source = PageCacheStore(asset, asset.copyOf(), failFetch = true)
        val dest = ByteArray(4) { 42 }
        for ((offset, length) in listOf(-1 to 1, 0 to -1, 1 to 4, Int.MAX_VALUE to 8, 4 to Int.MAX_VALUE)) {
            assertThrows(IOException::class.java) { source.read(0, dest, offset, length) }
        }
        assertThrows(IOException::class.java) { source.read(-1, dest, 0, 1) }
        assertEquals(0, source.injectedReads())
        assertThrows(IOException::class.java) { source.read(0, dest, 0, 1) }
        assertEquals(1, source.injectedReads())
        assertEquals(0, source.residentPages())
        assertArrayEquals(ByteArray(4) { 42 }, dest)
        source.close()
        assertThrows(IllegalStateException::class.java) { source.reports() }
        assertThrows(IllegalArgumentException::class.java) { PageCacheStore(asset, ByteArray(3)) }
        assertThrows(IllegalArgumentException::class.java) { PageCacheStore(ByteArray(65537), ByteArray(65537)) }
    }

    @Test fun mismatchedReferenceOnHitIsDetectedAndNeverServedAsFallback() {
        val wrong = asset.copyOf()
        wrong[4] = (wrong[4] + 1).toByte()
        val source = PageCacheStore(asset, wrong)
        val dest = ByteArray(8)
        assertEquals(4, source.read(0, dest, 0, 4))
        assertThrows(IOException::class.java) { source.read(4, dest, 0, 1) }
        assertEquals(asset[4], dest[0])
        source.close()
        assertEquals(0, source.residentPages())
        assertThrows(IllegalStateException::class.java) { source.reports() }
    }

    @Test fun rejectsExcessCallbacksAndIncompleteCleanup() {
        val source = PageCacheStore(asset, asset.copyOf())
        val dest = ByteArray(1)
        repeat(MAX_CALLS) { source.read(0, dest, 0, 1) }
        assertThrows(IllegalStateException::class.java) { source.reports() }
        assertThrows(IOException::class.java) { source.read(0, dest, 0, 1) }
        source.close()
        assertThrows(IllegalStateException::class.java) { source.reports() }
    }
}
