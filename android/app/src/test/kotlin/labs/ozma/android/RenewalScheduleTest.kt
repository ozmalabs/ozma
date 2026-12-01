package labs.ozma.android

import labs.ozma.android.workers.CertLifecycleState
import labs.ozma.android.workers.RenewalSchedule
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RenewalScheduleTest {

    private val dayMs = 86_400_000L
    private val issuedAt = 1_700_000_000_000L
    private val expiresAt = issuedAt + (30L * dayMs)

    @Test
    fun beforeDay15IsOkAndDoesNotRenew() {
        val decision = RenewalSchedule.evaluate(
            issuedAtEpochMs = issuedAt,
            expiresAtEpochMs = expiresAt,
            nowEpochMs = issuedAt + (10L * dayMs),
        )
        assertEquals(CertLifecycleState.OK, decision.state)
        assertFalse(decision.shouldAttemptRenewal)
        assertEquals(20L, decision.remainingDays)
    }

    @Test
    fun day15TriggersBackgroundRenewal() {
        val decision = RenewalSchedule.evaluate(
            issuedAtEpochMs = issuedAt,
            expiresAtEpochMs = expiresAt,
            nowEpochMs = issuedAt + (15L * dayMs),
        )
        assertEquals(CertLifecycleState.RENEW_RECOMMENDED, decision.state)
        assertTrue(decision.shouldAttemptRenewal)
        assertEquals(15L, decision.remainingDays)
    }

    @Test
    fun sevenDaysRemainingTriggersInAppWarning() {
        val decision = RenewalSchedule.evaluate(
            issuedAtEpochMs = issuedAt,
            expiresAtEpochMs = expiresAt,
            nowEpochMs = expiresAt - (7L * dayMs),
        )
        assertEquals(CertLifecycleState.EXPIRY_WARNING_7D, decision.state)
        assertTrue(decision.shouldAttemptRenewal)
        assertEquals(7L, decision.remainingDays)
    }

    @Test
    fun threeDaysRemainingTriggersPersistentWarning() {
        val decision = RenewalSchedule.evaluate(
            issuedAtEpochMs = issuedAt,
            expiresAtEpochMs = expiresAt,
            nowEpochMs = expiresAt - (3L * dayMs),
        )
        assertEquals(CertLifecycleState.EXPIRY_PERSISTENT_3D, decision.state)
        assertTrue(decision.shouldAttemptRenewal)
        assertEquals(3L, decision.remainingDays)
    }

    @Test
    fun expiredCertReportsDegradedState() {
        val decision = RenewalSchedule.evaluate(
            issuedAtEpochMs = issuedAt,
            expiresAtEpochMs = expiresAt,
            nowEpochMs = expiresAt + 1_000L,
        )
        assertEquals(CertLifecycleState.EXPIRED_DEGRADED, decision.state)
        assertTrue(decision.shouldAttemptRenewal)
        assertEquals(0L, decision.remainingDays)
    }
}
