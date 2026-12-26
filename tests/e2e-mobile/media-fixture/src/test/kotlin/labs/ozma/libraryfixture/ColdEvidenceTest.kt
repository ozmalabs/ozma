package labs.ozma.libraryfixture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class ColdEvidenceTest {
    private val digest = "ab".repeat(32)
    private val record = ColdRecord(ColdProcess(111, 10000), 16000, digest, 12021, 5080)
    private val reader = ColdProcess(222, 17000)
    private val red = FrameSample(610, 6, 241, 3, 2)
    private val green = FrameSample(5040, 48, 8, 250, 2)
    private val resumed = FrameSample(6250, 10, 2, 247, 4)
    private val blue = FrameSample(8340, 30, 2, 4, 248)

    @Test fun canonicalPrivateRecordAndPairedResults() {
        val decoded = ColdRecord.decode(record.encode())
        assertEquals(record, decoded)
        decoded.validateReader(reader, 18000, digest, 12021)
        val prefix = "writer=111,10000;written=16000;sha256=$digest;duration=12021;saved=5080;"
        assertEquals(prefix + "initial=0;red=610,6,241,3,2;green=5040,48,8,250,2",
            record.saveReport(0, red, green))
        assertEquals(prefix + "reader=222,17000;initial=0;seek=5100;playing=5120;green=6250,10,2,247,4;blue=8340,30,2,4,248",
            decoded.resumeReport(reader, 0, 5100, 5120, resumed, blue))
    }

    @Test fun rejectsMalformedWrongAssetAndUnboundedProgress() {
        val encoded = record.encode()
        for (bad in listOf("", "consumed", "$encoded;", encoded.replace("v1", "v2"),
            encoded.replace(COLD_ASSET, "ozma-audio.mp4"), encoded.replace(digest, "unknown"),
            encoded.replace("12021", "500"), encoded.replace("5080", "4999"),
            encoded.replace("5080", "6101"), encoded.replace("5080", "05080"))) {
            assertThrows(IllegalArgumentException::class.java) { ColdRecord.decode(bad) }
        }
    }

    @Test fun requiresDistinctLaterProcessRecentRecordAndIdenticalResource() {
        fun reject(p: ColdProcess = reader, now: Long = 18000, hash: String = digest, duration: Int = 12021) {
            assertThrows(IllegalStateException::class.java) { record.validateReader(p, now, hash, duration) }
        }
        reject(record.writer)
        reject(reader.copy(pid = record.writer.pid))
        reject(reader.copy(started = record.written))
        reject(reader.copy(started = 18001))
        reject(now = record.written + 180001)
        reject(hash = "cd".repeat(32))
        reject(duration = 12000)
    }

    @Test fun requiresRealProgressFromStartToCheckpoint() {
        for (bad in listOf(green.copy(g = 0), green.copy(updates = 6), green.copy(ms = 5090), green.copy(ms = 4900))) {
            assertThrows(IllegalStateException::class.java) { record.saveReport(0, red, bad) }
        }
        assertThrows(IllegalStateException::class.java) { record.saveReport(5000, red, green) }
        assertThrows(IllegalStateException::class.java) { record.saveReport(0, red.copy(r = 0), green) }
        assertThrows(IllegalStateException::class.java) { record.copy(position = 5291).saveReport(0, red, green) }
    }

    @Test fun rejectsRestartFromZeroMissedSeekAndStaleFrames() {
        fun reject(start: Int = 0, seek: Int = 5100, playing: Int = 5120,
                   first: FrameSample = resumed, last: FrameSample = blue) {
            assertThrows(IllegalStateException::class.java) {
                record.resumeReport(reader, start, seek, playing, first, last)
            }
        }
        record.resumeReport(reader, 250, 4830, 5080, resumed, blue)
        record.resumeReport(reader, 0, 5330, 5330, resumed, blue)
        reject(start = 5080)
        reject(seek = 4829)
        reject(playing = 5331)
        reject(playing = 0)
        reject(seek = 4830, playing = 5330)
        reject(first = resumed.copy(updates = 1))
        reject(first = resumed.copy(ms = 6199))
        reject(first = resumed.copy(g = 0))
        reject(last = blue.copy(updates = resumed.updates))
        reject(last = blue.copy(b = 0))
    }
}
