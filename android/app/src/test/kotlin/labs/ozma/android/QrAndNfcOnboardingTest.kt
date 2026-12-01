package labs.ozma.android

import labs.ozma.android.network.PendingApproval
import labs.ozma.android.onboarding.NodeOnboardingFormat
import labs.ozma.android.onboarding.OnboardingPayload
import labs.ozma.android.onboarding.QrAndNfcOnboarding
import labs.ozma.android.workers.ApprovalPollWorker
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QrAndNfcOnboardingTest {

    private val validFp = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"

    @Test
    fun classifiesPhoneEnrollmentUri() {
        val uri = "ozma-enroll://v1/tok_phone_123456/$validFp/ctrl.ozma.local:8443"
        val payload = QrAndNfcOnboarding.classifyAndParse(uri).getOrThrow()

        assertTrue(payload is OnboardingPayload.PhoneEnrollment)
        val phone = payload as OnboardingPayload.PhoneEnrollment
        assertEquals(uri, phone.rawUri)
        assertEquals("tok_phone_123456", phone.parsed.token)
        assertEquals("ctrl.ozma.local:8443", phone.parsed.endpoint)
    }

    @Test
    fun classifiesNodeEnrollUriWithQueryParams() {
        val uri = "ozma-node-enroll://v1/tok_node_987654/display-stick-v1/ctrl.ozma.local:8443?name=stick-lab-01"
        val payload = QrAndNfcOnboarding.classifyAndParse(uri).getOrThrow()

        assertTrue(payload is OnboardingPayload.NodeOrDisplayStick)
        val node = payload as OnboardingPayload.NodeOrDisplayStick
        assertEquals(NodeOnboardingFormat.NODE_ENROLL_URI, node.sourceFormat)
        assertEquals("tok_node_987654", node.token)
        assertEquals("display-stick-v1", node.hardwareTarget)
        assertEquals("ctrl.ozma.local:8443", node.endpoint)
        assertEquals("stick-lab-01", node.nodeName)
    }

    @Test
    fun classifiesMinimalNodeEnrollUri() {
        val uri = "ozma-node-enroll://v1/tok_sbc_12345678"
        val payload = QrAndNfcOnboarding.classifyAndParse(uri).getOrThrow()

        assertTrue(payload is OnboardingPayload.NodeOrDisplayStick)
        val node = payload as OnboardingPayload.NodeOrDisplayStick
        assertEquals("tok_sbc_12345678", node.token)
        assertNull(node.hardwareTarget)
        assertNull(node.endpoint)
    }

    @Test
    fun classifiesJsonOnboardingToken() {
        val json = """
            {
              "token": "tok_stick_abcdef12",
              "hardware_target": "display-stick",
              "display_stick_id": "stick-02",
              "endpoint": "10.200.0.1:8443"
            }
        """.trimIndent()

        val payload = QrAndNfcOnboarding.classifyAndParse(json).getOrThrow()
        assertTrue(payload is OnboardingPayload.NodeOrDisplayStick)
        val node = payload as OnboardingPayload.NodeOrDisplayStick
        assertEquals(NodeOnboardingFormat.JSON_TOKEN, node.sourceFormat)
        assertEquals("tok_stick_abcdef12", node.token)
        assertEquals("display-stick", node.hardwareTarget)
        assertEquals("stick-02", node.nodeName)
        assertEquals("10.200.0.1:8443", node.endpoint)
    }

    @Test
    fun rejectsEmptyUnsupportedOrShortTokenPayloads() {
        assertTrue(QrAndNfcOnboarding.classifyAndParse("").isFailure)
        assertTrue(QrAndNfcOnboarding.classifyAndParse("https://example.com/enroll").isFailure)
        assertTrue(QrAndNfcOnboarding.classifyAndParse("ozma-node-enroll://v2/tok_12345678").isFailure)
        assertTrue(QrAndNfcOnboarding.classifyAndParse("ozma-node-enroll://v1/short").isFailure)
        assertTrue(QrAndNfcOnboarding.classifyAndParse("""{"token":"abc"}""").isFailure)
    }

    @Test
    fun decodesNdefWellKnownUriAndTextAndMimeRecords() {
        val uriStr = "ozma-enroll://v1/tok_nfc_12345678/$validFp/ctrl.ozma.local:8443"
        val uriPayload = byteArrayOf(0x00) + uriStr.toByteArray(Charsets.UTF_8)
        assertEquals(
            uriStr,
            QrAndNfcOnboarding.decodeNdefRecordPayload(1, byteArrayOf(0x55), uriPayload),
        )

        val jsonStr = """{"token":"tok_nfc_json_1234"}"""
        val langBytes = "en".toByteArray(Charsets.US_ASCII)
        val textPayload = byteArrayOf(langBytes.size.toByte()) + langBytes + jsonStr.toByteArray(Charsets.UTF_8)
        assertEquals(
            jsonStr,
            QrAndNfcOnboarding.decodeNdefRecordPayload(1, byteArrayOf(0x54), textPayload),
        )

        assertEquals(
            jsonStr,
            QrAndNfcOnboarding.decodeNdefRecordPayload(
                2,
                "application/json".toByteArray(Charsets.US_ASCII),
                jsonStr.toByteArray(Charsets.UTF_8),
            ),
        )

        val nodeUri = "ozma-node-enroll://v1/tok_abs_12345678"
        assertEquals(
            nodeUri,
            QrAndNfcOnboarding.decodeNdefRecordPayload(
                3,
                nodeUri.toByteArray(Charsets.UTF_8),
                ByteArray(0),
            ),
        )
    }

    @Test
    fun filtersOnlyUnseenPendingApprovals() {
        val all = listOf(
            PendingApproval("apr-1", "ozma-agent", "Restart nginx", "ws-1"),
            PendingApproval("apr-2", "ozma-agent", "Mount USB ISO", "ws-2"),
        )
        val fresh = ApprovalPollWorker.filterNewApprovals(all, seenIds = setOf("apr-1"))
        assertEquals(1, fresh.size)
        assertEquals("apr-2", fresh[0].id)
    }
}
