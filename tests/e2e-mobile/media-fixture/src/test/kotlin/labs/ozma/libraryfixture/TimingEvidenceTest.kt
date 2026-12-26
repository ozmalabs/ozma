package labs.ozma.libraryfixture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class TimingEvidenceTest {
    private val sample = TimingEvidence(
        12000, FrameSample(600, 6, 245, 8, 6), 620, 621, 703, 6000,
        FrameSample(6300, 10, 4, 126, 6), FrameSample(8400, 31, 6, 4, 242),
    )

    @Test fun recordsPositionFrameCountAndColor() {
        assertEquals("duration=12000;red=600,6,245,8,6;pause=620,621,703;seek=6000;" +
            "green=6300,10,4,126,6;blue=8400,31,6,4,242", sample.verifiedReport())
    }

    @Test fun rejectsUnchangedFramesAndWrongOrMissingColor() {
        for (bad in listOf(
            sample.copy(red = sample.red.copy(r = 0)),
            sample.copy(green = sample.green.copy(r = 125)),
            sample.copy(blue = sample.blue.copy(b = 0)),
            sample.copy(green = sample.green.copy(updates = sample.red.updates)),
            sample.copy(blue = sample.blue.copy(updates = sample.green.updates)),
        )) assertThrows(IllegalStateException::class.java) { bad.verifiedReport() }
    }

    @Test fun rejectsTimingAndPauseFailures() {
        for (bad in listOf(
            sample.copy(durationMs = 6000), sample.copy(holdElapsedMs = 50),
            sample.copy(heldMs = 1200), sample.copy(seekMs = 5000),
            sample.copy(green = sample.green.copy(ms = 6000)),
            sample.copy(blue = sample.blue.copy(ms = 7700)),
        )) assertThrows(IllegalStateException::class.java) { bad.verifiedReport() }
    }
}
