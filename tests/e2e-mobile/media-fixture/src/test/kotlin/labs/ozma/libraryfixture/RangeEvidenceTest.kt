package labs.ozma.libraryfixture

import java.io.IOException
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class RangeEvidenceTest {
    private val data = ByteArray(3000) { (it * 31).toByte() }
    private val journey = RangeJourney(12021, FrameSample(600, 6, 240, 3, 2), 6000,
        FrameSample(6300, 10, 5, 248, 2), 2000, FrameSample(2300, 14, 245, 5, 1),
        9000, FrameSample(9300, 19, 3, 1, 242))

    @Test fun absoluteReadsIncludeBackwardOffsetsAcrossChunksAndImmutableInput() {
        val original = data.copyOf()
        val source = RangeBytes(data)
        data.fill(0)
        val buffer = ByteArray(3100) { 57 }
        for ((position, size) in listOf(1400 to 1300, 0 to 3000, 999 to 1234, 23 to 4)) {
            buffer.fill(57)
            assertEquals(size, source.read(position.toLong(), buffer, 17, size))
            val expected = ByteArray(3100) { 57 }
            original.copyInto(expected, 17, position, position + size)
            assertArrayEquals(expected, buffer)
        }
    }

    @Test fun exactEndShortReadEofZeroLengthAndTrace() {
        val source = RangeBytes(data)
        val target = ByteArray(3300) { 42 }
        assertEquals(3000L, source.size())
        assertEquals(3000, source.read(0, target, 0, 3000))
        target.fill(42)
        assertEquals(2, source.read(2998, target, 4, 40))
        val expected = ByteArray(3300) { 42 }
        data.copyInto(expected, 4, 2998)
        assertEquals(-1, source.read(3000, target, 4, 40))
        assertEquals(-1, source.read(Long.MAX_VALUE, target, 0, 1))
        assertEquals(0, source.read(3000, target, target.size, 0))
        assertArrayEquals(expected, target)
        assertThrows(IllegalStateException::class.java) { source.verifiedReport() }
        source.close()
        assertEquals("size=3000;reads=5,4,3002,0,3000,1,2;trace=0,3000,3000:2998,40,2:3000,40,-1:" +
            "${Long.MAX_VALUE},1,-1:3000,0,0", source.verifiedReport())
    }

    @Test fun rejectsInvalidBoundsAndClosedAccessWithoutChangingDestination() {
        val source = RangeBytes(data)
        val dest = ByteArray(8)
        for ((offset, size) in listOf(-1 to 0, 0 to -1, 5 to 4, Int.MAX_VALUE to 2, 7 to Int.MAX_VALUE)) {
            assertThrows(IOException::class.java) { source.read(0, dest, offset, size) }
        }
        assertThrows(IOException::class.java) { source.read(-1, dest, 0, 1) }
        source.close()
        source.close()
        assertThrows(IOException::class.java) { source.read(0, dest, 0, 1) }
        assertThrows(IOException::class.java) { source.size() }
        assertArrayEquals(ByteArray(8), dest)
        assertThrows(IllegalArgumentException::class.java) { RangeBytes(ByteArray(MAX_ASSET + 1)) }
    }

    @Test fun requiresPlayerReadsAndFailsClosedOnInjectedErrorsAndExhaustion() {
        val dest = ByteArray(8)
        val broken = RangeBytes(data, true)
        assertThrows(IOException::class.java) { broken.read(-1, dest, 0, 8) }
        assertEquals(0, broken.injectedReads())
        assertThrows(IOException::class.java) { broken.read(0, dest, 0, 8) }
        assertEquals(1, broken.injectedReads())
        assertArrayEquals(ByteArray(8), dest)
        broken.close()
        assertThrows(IllegalStateException::class.java) { broken.verifiedReport() }
        val empty = RangeBytes(data)
        empty.close()
        assertThrows(IllegalStateException::class.java) { empty.verifiedReport() }
        val source = RangeBytes(data)
        repeat(MAX_CALLS) { source.read(0, dest, 0, 8) }
        assertEquals(8, source.summary().substringAfter("trace=").split(':').size)
        assertThrows(IOException::class.java) { source.read(0, dest, 0, 1) }
        source.close()
        assertThrows(IllegalStateException::class.java) { source.verifiedReport() }
    }

    @Test fun verifiesBothSeekDirectionsAndDecodedFrames() {
        assertEquals("duration=12021;red=600,6,240,3,2;forward=6000;green=6300,10,5,248,2;" +
            "backward=2000;returned=2300,14,245,5,1;last=9000;blue=9300,19,3,1,242", journey.report())
        for (bad in listOf(journey.copy(duration = 5000), journey.copy(forward = 5749),
            journey.copy(backward = 6000), journey.copy(last = 9251),
            journey.copy(green = journey.green.copy(g = 0)),
            journey.copy(returned = journey.returned.copy(updates = 10)),
            journey.copy(returned = journey.returned.copy(ms = 6300)),
            journey.copy(returned = journey.returned.copy(r = 0)),
            journey.copy(blue = journey.blue.copy(b = 0)),
            journey.copy(last = 9200, blue = journey.blue.copy(ms = 9349)))) {
            assertThrows(IllegalStateException::class.java) { bad.report() }
        }
    }
}
