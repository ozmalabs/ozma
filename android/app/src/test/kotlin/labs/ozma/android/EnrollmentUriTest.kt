package labs.ozma.android

import labs.ozma.android.ffi.OzmaNative
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class EnrollmentUriTest {

    private val validFp = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"

    @Test
    fun parsesValidIpv4EnrollmentUri() {
        val uri = "ozma-enroll://v1/tok_1234567890/$validFp/ctrl.ozma.local:8443"
        val parsed = OzmaNative.parseEnrollmentUriSafe(uri).getOrThrow()
        assertEquals("v1", parsed.version)
        assertEquals("tok_1234567890", parsed.token)
        assertEquals(validFp, parsed.controllerFingerprint)
        assertEquals("ctrl.ozma.local", parsed.host)
        assertEquals(8443, parsed.port)
        assertEquals("ctrl.ozma.local:8443", parsed.endpoint)
    }

    @Test
    fun normalizesSha256PrefixAndIpv6Endpoint() {
        val uri = "ozma-enroll://v1/tok_abcdefgh/SHA256:${validFp.uppercase()}/[2001:db8::1]:9443"
        val parsed = OzmaNative.parseEnrollmentUriSafe(uri).getOrThrow()
        assertEquals(validFp, parsed.controllerFingerprint)
        assertEquals("2001:db8::1", parsed.host)
        assertEquals(9443, parsed.port)
        assertEquals("[2001:db8::1]:9443", parsed.endpoint)
    }

    @Test
    fun rejectsInvalidSchemeOrShortTokenOrBadFingerprint() {
        assertTrue(OzmaNative.parseEnrollmentUriSafe("https://v1/tok_12345678/$validFp/a:8443").isFailure)
        assertTrue(OzmaNative.parseEnrollmentUriSafe("ozma-enroll://v2/tok_12345678/$validFp/a:8443").isFailure)
        assertTrue(OzmaNative.parseEnrollmentUriSafe("ozma-enroll://v1/short/$validFp/a:8443").isFailure)
        assertTrue(OzmaNative.parseEnrollmentUriSafe("ozma-enroll://v1/tok_12345678/deadbeef/a:8443").isFailure)
    }
}
