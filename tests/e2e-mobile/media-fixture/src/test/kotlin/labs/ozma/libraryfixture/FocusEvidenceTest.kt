package labs.ozma.libraryfixture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class FocusEvidenceTest {
    private val sample = FocusSample(750, FocusOwner.OUTSIDE_OR_NONE, false, false, true, true,
        true, true, true, true, true, false, true, false)

    @Test fun distinguishesFixtureOwnerFromNoLocalOwner() {
        assertEquals(FocusOwner.SUBTITLE, focusOwner(true, listOf(false), true))
        assertEquals(FocusOwner.FIXTURE_OTHER, focusOwner(false, listOf(false, true), true))
        assertEquals(FocusOwner.OUTSIDE_OR_NONE, focusOwner(false, emptyList(), true))
        assertEquals(FocusOwner.OUTSIDE_OR_NONE, focusOwner(false, listOf(false), true))
    }

    @Test fun incompleteAmbiguousOrUnavailableIsUnknown() {
        assertEquals(FocusOwner.UNKNOWN, focusOwner(null, emptyList(), true))
        assertEquals(FocusOwner.UNKNOWN, focusOwner(false, listOf(null), true))
        assertEquals(FocusOwner.UNKNOWN, focusOwner(true, listOf(true), true))
        assertEquals(FocusOwner.UNKNOWN, focusOwner(false, listOf(true, true), true))
        assertEquals(FocusOwner.UNKNOWN, focusOwner(false, emptyList(), false))
    }

    @Test fun neverInfersOwnerFromLockStateImeOrTopResumed() {
        assertEquals("750,outside_or_none,001111111010", sample.report())
        assertEquals("750,outside_or_none,111111111001", sample.copy(keyguard = true, locked = true,
            top = false, ime = true).report())
        assertEquals("750,unknown,????111110??", sample.copy(owner = FocusOwner.UNKNOWN, keyguard = null,
            locked = null, interactive = null, displayOn = null, top = null, ime = null).report())
    }

    @Test fun boundedScheduleSkipsMissedSlotsAndNeverExtendsWait() {
        val schedule = FocusSchedule()
        assertEquals(listOf(750L, 3000L, 6000L), (0L..9000L).filter(schedule::due))
        val late = FocusSchedule()
        assertTrue(late.due(6300))
        assertFalse(late.due(6301))
        assertFalse(FocusSchedule().due(7500))
    }

    @Test fun fixedVocabularyClampsTimeAndCapsOutput() {
        assertEquals("unavailable", focusReport(emptyList()))
        val output = focusReport(List(50) { sample.copy(elapsed = Long.MAX_VALUE) })
        assertEquals(3, output.split(';').size)
        assertTrue(output.length <= 110)
        assertTrue(output.split(';').all { it == "8000,outside_or_none,001111111010" })
        assertEquals("0,subtitle,001111111010", sample.copy(elapsed = -1, owner = FocusOwner.SUBTITLE).report())
    }
}
