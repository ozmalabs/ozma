package labs.ozma.libraryfixture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class LifecycleEvidenceTest {
    private val sample = LifecycleEvidence(
        FrameSample(600, 6, 249, 2, 4), 650, 650, 706,
        FrameSample(900, 9, 248, 2, 4), 940, 940, 900, 920,
        FrameSample(1120, 2, 247, 0, 3), FrameSample(6300, 50, 0, 255, 8),
        FrameSample(8400, 71, 1, 3, 244),
    )

    private fun reject(vararg invalid: LifecycleEvidence) {
        for (value in invalid) assertThrows(IllegalStateException::class.java) { value.report() }
    }

    @Test fun reportsSeparateUpdateCountsAndBundleRoundTrip() {
        assertEquals("before=600,6,249,2,4;pause=650,650,706;return=900,9,248,2,4;" +
            "restore=940,940,900,920;resumed=1120,2,247,0,3;green=6300,50,0,255,8;blue=8400,71,1,3,244",
            sample.report())
    }

    @Test fun preservesPauseLimitsInBothDirections() {
        sample.copy(held = 530, elapsed = 600).report()
        sample.copy(held = 770, returned = sample.returned.copy(ms = 920)).report()
        reject(sample.copy(held = 529), sample.copy(held = 771, returned = sample.returned.copy(ms = 930)),
            sample.copy(elapsed = 599), sample.copy(paused = 599), sample.copy(paused = 3951))
    }

    @Test fun rejectsStaleReturnOrOldSavedState() {
        reject(sample.copy(returned = sample.returned.copy(ms = 799)),
            sample.copy(returned = sample.returned.copy(updates = 6)),
            sample.copy(saved = 650, restored = 650, seek = 650),
            sample.copy(restored = 939), sample.copy(restored = 0), sample.copy(seek = 0))
    }

    @Test fun requiresSeekNearSavedPosition() {
        sample.copy(seek = 690).report()
        sample.copy(seek = 1190, playing = 1190, resumed = sample.resumed.copy(ms = 1340)).report()
        reject(sample.copy(seek = 689), sample.copy(seek = 1191, playing = 1190, resumed = sample.resumed.copy(ms = 1400)),
            sample.copy(playing = 0), sample.copy(playing = 689), sample.copy(playing = 960, resumed = sample.resumed.copy(ms = 1109)))
    }

    @Test fun requiresNewDecodedFramesAndAdvancingMediaTime() {
        reject(sample.copy(before = sample.before.copy(r = 0)),
            sample.copy(resumed = sample.resumed.copy(ms = 1049)),
            sample.copy(resumed = sample.resumed.copy(updates = 1)),
            sample.copy(resumed = sample.resumed.copy(r = 0)),
            sample.copy(green = sample.green.copy(g = 0)),
            sample.copy(green = sample.green.copy(updates = 2)),
            sample.copy(blue = sample.blue.copy(updates = 50)),
            sample.copy(blue = sample.blue.copy(ms = 8299)),
            sample.copy(blue = sample.blue.copy(b = 0)))
    }
}
