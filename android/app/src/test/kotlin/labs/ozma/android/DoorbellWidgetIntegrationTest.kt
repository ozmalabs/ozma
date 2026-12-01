package labs.ozma.android

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer
import labs.ozma.android.ffi.OzmaNative
import labs.ozma.android.network.ControllerFleetClient
import labs.ozma.android.ui.DisplayNodeKind
import labs.ozma.android.ui.DisplayTreeNode
import labs.ozma.android.ui.DoorbellWidgetState
import labs.ozma.android.ui.buildDisplayTree
import labs.ozma.android.ui.buildDoorbellWidgetDisplayIrJson
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.math.BigInteger
import java.net.InetSocketAddress
import java.nio.charset.StandardCharsets
import java.security.KeyPairGenerator
import java.security.Principal
import java.security.PublicKey
import java.security.cert.X509Certificate
import java.util.Date
import javax.security.auth.x500.X500Principal

class DoorbellWidgetIntegrationTest {

    @Test
    fun doorbellWidgetFullTwoWayFlowWithDisplayIrAndMediaDownlinks() {
        val nodeId = "phone-doorbell-1"
        var state = DoorbellWidgetState.IDLE
        var talking = false
        var doorUnlocked = false
        val videoUplinkFrames = mutableListOf<String>()
        val audioUplinkFrames = mutableListOf<String>()
        var latestVideoDownlink: String? = null
        var latestAudioDownlink: String? = null

        val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)
        server.createContext("/") { exchange ->
            val path = exchange.requestURI.path
            val method = exchange.requestMethod.uppercase()
            val body = exchange.requestBody.readBytes().toString(StandardCharsets.UTF_8)

            when {
                method == "GET" && path == "/api/v1/nodes/$nodeId/display-ir" -> {
                    val irJson = buildDoorbellWidgetDisplayIrJson(
                        state = state,
                        nodeId = nodeId,
                        videoUplinkFrames = videoUplinkFrames.size.toLong(),
                        audioUplinkFrames = audioUplinkFrames.size.toLong(),
                        videoDownlinkFrames = if (latestVideoDownlink != null) 1L else 0L,
                        audioDownlinkFrames = if (latestAudioDownlink != null) 1L else 0L,
                        doorUnlocked = doorUnlocked,
                        talking = talking,
                    )
                    respondJson(exchange, 200, irJson)
                }

                method == "POST" && path == "/api/v1/display/ir/action" -> {
                    val req = JSONObject(body)
                    when (req.getString("action_id")) {
                        "doorbell-ring" -> {
                            state = DoorbellWidgetState.RINGING
                            talking = false
                        }
                        "doorbell-answer" -> {
                            state = DoorbellWidgetState.TWO_WAY_ACTIVE
                        }
                        "doorbell-talk" -> {
                            if (state == DoorbellWidgetState.TWO_WAY_ACTIVE) {
                                talking = !talking
                            }
                        }
                        "doorbell-unlock" -> {
                            doorUnlocked = !doorUnlocked
                        }
                        "doorbell-hangup" -> {
                            state = DoorbellWidgetState.IDLE
                            talking = false
                            doorUnlocked = false
                        }
                    }
                    respondJson(exchange, 200, """{"ok":true}""")
                }

                method == "POST" && path == "/api/v1/nodes/$nodeId/phone-video" -> {
                    videoUplinkFrames.add(body)
                    respondJson(exchange, 200, """{"ok":true}""")
                }

                method == "POST" && path == "/api/v1/nodes/$nodeId/phone-audio" -> {
                    audioUplinkFrames.add(body)
                    respondJson(exchange, 200, """{"ok":true}""")
                }

                method == "POST" && path == "/api/v1/nodes/$nodeId/phone-video-downlink" -> {
                    latestVideoDownlink = body
                    respondJson(exchange, 200, """{"ok":true}""")
                }

                method == "GET" && path == "/api/v1/nodes/$nodeId/phone-video-downlink/latest" -> {
                    val frame = latestVideoDownlink
                    if (frame == null) {
                        respondJson(exchange, 404, """{"error":"no video downlink"}""")
                    } else {
                        respondJson(exchange, 200, frame)
                    }
                }

                method == "POST" && path == "/api/v1/nodes/$nodeId/phone-audio-downlink" -> {
                    latestAudioDownlink = body
                    respondJson(exchange, 200, """{"ok":true}""")
                }

                method == "GET" && path == "/api/v1/nodes/$nodeId/phone-audio-downlink/latest" -> {
                    val frame = latestAudioDownlink
                    if (frame == null) {
                        respondJson(exchange, 404, """{"error":"no audio downlink"}""")
                    } else {
                        respondJson(exchange, 200, frame)
                    }
                }

                else -> respondJson(exchange, 404, """{"error":"not found: $method $path"}""")
            }
        }
        server.start()

        try {
            val port = server.address.port
            val keyPair = KeyPairGenerator.getInstance("RSA").apply { initialize(2048) }.generateKeyPair()
            val stubCert = createStubX509Certificate(keyPair.public)
            val client = ControllerFleetClient(
                baseUrl = "http://127.0.0.1:$port",
                clientKeyProvider = { keyPair.private to stubCert },
            )

            // 1. Fetch & project initial Idle Doorbell Widget UI
            val initialIr = client.fetchDisplayIr(nodeId).getOrThrow()
            val initialProjection = OzmaNative.projectDisplayIrSafe(initialIr).getOrThrow()
            val initialTree = buildDisplayTree(initialProjection.nodes)
            val initialBadge = findNodeById(initialTree, "doorbell-state-badge")
            assertNotNull(initialBadge)
            assertEquals(DisplayNodeKind.STATUS, initialBadge!!.kind)
            assertEquals("Idle", initialBadge.data.label)

            // 2. Dispatch doorbell-ring, doorbell-answer, doorbell-talk
            assertTrue(client.dispatchDisplayAction(nodeId, "doorbell-ring").isSuccess)
            val ringingTree = projectTree(client.fetchDisplayIr(nodeId).getOrThrow())
            assertEquals("Ringing", findNodeById(ringingTree, "doorbell-state-badge")?.data?.label)

            assertTrue(client.dispatchDisplayAction(nodeId, "doorbell-answer").isSuccess)
            val activeTree = projectTree(client.fetchDisplayIr(nodeId).getOrThrow())
            assertEquals("Two-Way Active", findNodeById(activeTree, "doorbell-state-badge")?.data?.label)

            assertTrue(client.dispatchDisplayAction(nodeId, "doorbell-talk").isSuccess)
            val talkTree = projectTree(client.fetchDisplayIr(nodeId).getOrThrow())
            assertEquals("Talkback: Active", findNodeById(talkTree, "doorbell-talk-badge")?.data?.label)

            // 3. Push phone camera & mic uplink frames and fetch operator return video & talkback audio
            val videoUpPayload = JSONObject()
                .put("seq", 1)
                .put("mime", "image/jpeg")
                .put("data_b64", "ZmFrZS1jYW1lcmEtZnJhbWU=")
                .toString()
            val audioUpPayload = JSONObject()
                .put("seq", 1)
                .put("sample_rate", 16000)
                .put("pcm_b64", "ZmFrZS1taWMtZnJhbWU=")
                .toString()
            assertTrue(client.pushPhoneVideoFrame(nodeId, videoUpPayload).isSuccess)
            assertTrue(client.pushPhoneAudioFrame(nodeId, audioUpPayload).isSuccess)
            assertEquals(1, videoUplinkFrames.size)
            assertEquals(1, audioUplinkFrames.size)

            val videoDownPayload = JSONObject()
                .put("seq", 10)
                .put("mime", "image/jpeg")
                .put("data_b64", "b3BlcmF0b3ItdmlkZW8=")
                .toString()
            val audioDownPayload = JSONObject()
                .put("seq", 10)
                .put("sample_rate", 16000)
                .put("pcm_b64", "b3BlcmF0b3ItYXVkaW8=")
                .toString()
            assertTrue(client.pushPhoneVideoDownlink(nodeId, videoDownPayload).isSuccess)
            assertTrue(client.pushPhoneAudioDownlink(nodeId, audioDownPayload).isSuccess)

            val fetchedVideoDown = JSONObject(client.fetchPhoneVideoDownlinkLatest(nodeId).getOrThrow())
            assertEquals(10, fetchedVideoDown.getInt("seq"))
            assertEquals("b3BlcmF0b3ItdmlkZW8=", fetchedVideoDown.getString("data_b64"))

            val fetchedAudioDown = JSONObject(client.fetchPhoneAudioDownlinkLatest(nodeId).getOrThrow())
            assertEquals(10, fetchedAudioDown.getInt("seq"))
            assertEquals("b3BlcmF0b3ItYXVkaW8=", fetchedAudioDown.getString("pcm_b64"))

            // 4. Dispatch doorbell-unlock and doorbell-hangup and verify Idle return
            assertTrue(client.dispatchDisplayAction(nodeId, "doorbell-unlock").isSuccess)
            val unlockedTree = projectTree(client.fetchDisplayIr(nodeId).getOrThrow())
            assertEquals("Unlocked", findNodeById(unlockedTree, "doorbell-state-badge")?.data?.value)

            assertTrue(client.dispatchDisplayAction(nodeId, "doorbell-hangup").isSuccess)
            val hangupTree = projectTree(client.fetchDisplayIr(nodeId).getOrThrow())
            val finalBadge = findNodeById(hangupTree, "doorbell-state-badge")
            assertEquals("Idle", finalBadge?.data?.label)
            assertEquals("Locked", finalBadge?.data?.value)
        } finally {
            server.stop(0)
        }
    }

    @Test
    fun downlinkRoutePathsMatchControllerApi() {
        assertEquals(
            "/api/v1/nodes/phone-1/phone-audio-downlink",
            ControllerFleetClient.phoneAudioDownlinkPath("phone-1"),
        )
        assertEquals(
            "/api/v1/nodes/phone-1/phone-audio-downlink/latest",
            ControllerFleetClient.phoneAudioDownlinkLatestPath("phone-1"),
        )
        assertEquals(
            "/api/v1/nodes/phone-1/phone-video-downlink",
            ControllerFleetClient.phoneVideoDownlinkPath("phone-1"),
        )
        assertEquals(
            "/api/v1/nodes/phone-1/phone-video-downlink/latest",
            ControllerFleetClient.phoneVideoDownlinkLatestPath("phone-1"),
        )
    }

    private fun projectTree(irJson: String): List<DisplayTreeNode> {
        val projection = OzmaNative.projectDisplayIrSafe(irJson).getOrThrow()
        return buildDisplayTree(projection.nodes)
    }

    private fun findNodeById(nodes: List<DisplayTreeNode>, id: String): DisplayTreeNode? {
        for (node in nodes) {
            if (node.data.id == id) return node
            val found = findNodeById(node.children, id)
            if (found != null) return found
        }
        return null
    }

    private fun respondJson(exchange: HttpExchange, statusCode: Int, json: String) {
        val bytes = json.toByteArray(StandardCharsets.UTF_8)
        exchange.responseHeaders.add("Content-Type", "application/json; charset=utf-8")
        exchange.sendResponseHeaders(statusCode, bytes.size.toLong())
        exchange.responseBody.use { it.write(bytes) }
    }

    private fun createStubX509Certificate(publicKey: PublicKey): X509Certificate {
        val now = Date()
        val later = Date(now.time + 86_400_000L)
        val principal = X500Principal("CN=ozma-test")
        return object : X509Certificate() {
            override fun hasUnsupportedCriticalExtension(): Boolean = false
            override fun getCriticalExtensionOIDs(): MutableSet<String>? = null
            override fun getNonCriticalExtensionOIDs(): MutableSet<String>? = null
            override fun getExtensionValue(oid: String?): ByteArray? = null
            override fun checkValidity() {}
            override fun checkValidity(date: Date?) {}
            override fun getVersion(): Int = 3
            override fun getSerialNumber(): BigInteger = BigInteger.ONE
            override fun getIssuerDN(): Principal = principal
            override fun getSubjectDN(): Principal = principal
            override fun getNotBefore(): Date = now
            override fun getNotAfter(): Date = later
            override fun getTBSCertificate(): ByteArray = ByteArray(0)
            override fun getSignature(): ByteArray = ByteArray(0)
            override fun getSigAlgName(): String = "SHA256withRSA"
            override fun getSigAlgOID(): String = "1.2.840.113549.1.1.11"
            override fun getSigAlgParams(): ByteArray? = null
            override fun getIssuerUniqueID(): BooleanArray? = null
            override fun getSubjectUniqueID(): BooleanArray? = null
            override fun getKeyUsage(): BooleanArray? = null
            override fun getBasicConstraints(): Int = -1
            override fun getEncoded(): ByteArray = ByteArray(0)
            override fun verify(key: PublicKey?) {}
            override fun verify(key: PublicKey?, sigProvider: String?) {}
            override fun toString(): String = "StubX509Certificate(CN=ozma-test)"
            override fun getPublicKey(): PublicKey = publicKey
        }
    }
}
