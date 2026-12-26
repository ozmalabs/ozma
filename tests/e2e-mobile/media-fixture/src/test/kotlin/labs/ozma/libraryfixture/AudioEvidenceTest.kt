package labs.ozma.libraryfixture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class AudioEvidenceTest {
    // Deliberately non-contiguous indices and French first: no audio-ordinal assumptions.
    private val tracks = AudioTracks.from(listOf(1 to "fra", 3 to "eng"))
    private val evidence = AudioEvidence(
        tracks, 12000, AudioProgress(3, 30, 360), AudioProgress(1, 410, 720),
        AudioProgress(1, 6010, 6320), AudioProgress(3, 6370, 6700),
    )

    @Test fun reportsObservedIndicesAndAdvancingClock() {
        assertEquals("duration=12000;eng=3;fra=1;default=3,30,360;switch=1,410,720;" +
            "seek=1,6010,6320;back=3,6370,6700", evidence.verifiedReport())
    }

    @Test fun rejectsMissingOrAmbiguousTracks() {
        for (audio in listOf(
            listOf(0 to "eng"), listOf(0 to "eng", 0 to "fra"), listOf(1 to "eng", 2 to "eng"),
            listOf(1 to "und", 2 to "fra"), listOf(-1 to "eng", 2 to "fra"),
            listOf(1 to "eng", 2 to "fra", 3 to "spa"),
        )) assertThrows(IllegalStateException::class.java) { AudioTracks.from(audio) }
    }

    @Test fun rejectsWrongDefaultIgnoredSwitchSeekResetAndFailedRestoration() {
        for (bad in listOf(
            evidence.copy(initial = evidence.initial.copy(selected = 1)),
            evidence.copy(switched = evidence.switched.copy(selected = 3)),
            evidence.copy(afterSeek = evidence.afterSeek.copy(selected = 3)),
            evidence.copy(restored = evidence.restored.copy(selected = 1)),
        )) assertThrows(IllegalStateException::class.java) { bad.verifiedReport() }
    }

    @Test fun rejectsStallsAndIncorrectSeek() {
        for (bad in listOf(
            evidence.copy(durationMs = 5000), evidence.copy(initial = AudioProgress(3, 30, 30)),
            evidence.copy(switched = AudioProgress(1, 400, 450)),
            evidence.copy(afterSeek = AudioProgress(1, 4500, 4900)),
            evidence.copy(afterSeek = AudioProgress(1, 6010, 5990)),
            evidence.copy(restored = AudioProgress(3, 6400, 6400)),
            evidence.copy(restored = AudioProgress(3, 6400, 13000)),
        )) assertThrows(IllegalStateException::class.java) { bad.verifiedReport() }
    }
}
