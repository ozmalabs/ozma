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

    @Test fun preservesHostedSuccessAndInclusivePauseLimits() {
        val hosted = TimingEvidence(
            12021, FrameSample(552, 4, 234, 0, 3), 579, 579, 701, 6000,
            FrameSample(6235, 8, 21, 255, 10), FrameSample(8301, 29, 4, 0, 246),
        )
        assertEquals("duration=12021;red=552,4,234,0,3;pause=579,579,701;seek=6000;" +
            "green=6235,8,21,255,10;blue=8301,29,4,0,246", hosted.verifiedReport())
        sample.copy(pausedMs = 600, heldMs = 720, holdElapsedMs = 600).verifiedReport()
        sample.copy(pausedMs = 3950, heldMs = 3830, holdElapsedMs = 600).verifiedReport()
    }

    @Test fun reportsEachPauseFailureWithItsMeasurements() {
        for ((bad, reason) in listOf(
            sample.copy(pausedMs = 599, heldMs = 599) to "pause before red",
            sample.copy(pausedMs = 3951, heldMs = 3951) to "pause after window",
            sample.copy(holdElapsedMs = 599) to "pause hold too short",
            sample.copy(heldMs = 741) to "pause drift",
            sample.copy(heldMs = 499) to "pause drift",
        )) {
            val error = assertThrows(IllegalStateException::class.java) { bad.verifiedReport() }
            assertEquals("$reason: redMs=600 pausedMs=${bad.pausedMs} heldMs=${bad.heldMs} " +
                "elapsedMs=${bad.holdElapsedMs} deltaMs=${bad.heldMs - bad.pausedMs}", error.message)
        }
    }
}
