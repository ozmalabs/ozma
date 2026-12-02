package labs.ozma.android.network

import android.net.Uri
import labs.ozma.android.onboarding.OnboardingPayload
import labs.ozma.android.onboarding.QrAndNfcOnboarding
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import java.security.PrivateKey
import java.security.cert.X509Certificate

data class FleetNode(
    val id: String,
    val name: String,
    val meshIp: String,
    val hardwareTarget: String,
    val online: Boolean,
    val activeConsole: String? = null,
)

data class RemoteOzmaApp(
    val appId: String,
    val name: String,
    val category: String,
    val description: String,
)

enum class PowerAction(val wireValue: String, val label: String) {
    POWER_ON("power_on", "Power On"),
    POWER_OFF("power_off", "Power Off"),
    RESET("reset", "Reset"),
    POWER_CYCLE("power_cycle", "Power Cycle"),
}

data class PendingApproval(
    val id: String,
    val agentName: String,
    val actionSummary: String,
    val workstation: String,
    val createdAt: String? = null,
)

enum class ApprovalDecision(val wireValue: String) {
    APPROVE("approve"),
    ALWAYS_ALLOW("always_allow"),
    DENY("deny"),
}

data class NodeOnboardResponse(
    val nodeId: String? = null,
    val name: String? = null,
    val status: String = "onboarded",
)

/**
 * Controller mTLS REST client for fleet management, power/RPA actions, and Phase 3 approvals.
 *
 * Reuses [MobileEnrollmentClient.buildClient] so TLS session resumption remains disabled
 * and certificate revocations take effect immediately.
 */
class ControllerFleetClient(
    private val baseUrl: String,
    pinnedControllerSha256: String? = null,
    clientKeyProvider: (() -> Pair<PrivateKey, X509Certificate>?)? = null,
) {
    private val jsonMediaType = "application/json; charset=utf-8".toMediaType()
    private val mtlsFactory = MobileEnrollmentClient(
        baseUrl = baseUrl,
        pinnedControllerSha256 = pinnedControllerSha256,
        clientKeyProvider = clientKeyProvider,
    )

    internal fun buildMtlsClient(): OkHttpClient = mtlsFactory.buildClient(requireMtls = true)

    /** `GET /api/v1/nodes` */
    fun listNodes(): Result<List<FleetNode>> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/nodes")
            .get()
            .build()
        return executeRaw(req) { body -> parseNodesJson(body) }
    }

    /** `POST /api/v1/nodes/{id}/power/{action}` */
    fun powerAction(nodeId: String, action: PowerAction): Result<Unit> {
        val payload = buildPowerActionPayload(action)
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${powerActionPath(nodeId, action)}")
            .post(payload.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `POST /api/v1/nodes/{id}/rpa/set_boot_usb` */
    fun rpaSetBootUsb(nodeId: String): Result<Unit> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/nodes/$nodeId/rpa/set_boot_usb")
            .post("{}".toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `POST /api/v1/nodes/{id}/rpa/enter_bios` */
    fun rpaEnterBios(nodeId: String): Result<Unit> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/nodes/$nodeId/rpa/enter_bios")
            .post("{}".toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `GET /api/v1/approvals/pending` */
    fun listPendingApprovals(): Result<List<PendingApproval>> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/approvals/pending")
            .get()
            .build()
        return executeRaw(req) { body -> parseApprovalsJson(body) }
    }

    /** `POST /api/v1/approvals/{id}/decide` */
    fun decideApproval(id: String, decision: ApprovalDecision): Result<Unit> {
        val payload = buildApprovalDecisionPayload(decision)
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/approvals/$id/decide")
            .post(payload.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `POST /api/v1/agent/pause` */
    fun setAgentPaused(paused: Boolean): Result<Unit> {
        val payload = buildAgentPausedPayload(paused)
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/agent/pause")
            .post(payload.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** Fetch the controller's Ozma app catalog. */
    fun listRemoteApps(): Result<List<RemoteOzmaApp>> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/apps")
            .get()
            .build()
        return executeRaw(req) { raw ->
            val apps = JSONObject(raw).optJSONArray("apps") ?: JSONArray()
            List(apps.length()) { index ->
                val app = apps.getJSONObject(index)
                RemoteOzmaApp(
                    appId = app.optString("app_id"),
                    name = app.optString("name", app.optString("app_id")),
                    category = app.optString("category", "custom"),
                    description = app.optString("description", ""),
                )
            }
        }
    }

    /** Request a complete remote app frame, including every window graph node. */
    fun remoteAppFrame(appId: String): Result<String> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/apps/${Uri.encode(appId)}/remote-display-ir")
            .get()
            .build()
        return executeRaw(req) { body -> body }
    }

    /** Send a remote app widget action. */
    fun remoteAppAction(appId: String, payloadJson: String): Result<String> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/apps/${Uri.encode(appId)}/remote-display-ir/action")
            .post(payloadJson.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { body -> body }
    }

    /** Move/resize one remote app window in desktop-global coordinates. */
    fun placeRemoteAppWindow(appId: String, payloadJson: String): Result<String> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/apps/${Uri.encode(appId)}/remote-display-ir/windows/placement")
            .post(payloadJson.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { body -> body }
    }

    /** `POST /api/v1/nodes/onboard` */
    fun onboardNodeOrDisplayStick(payload: String): Result<NodeOnboardResponse> {
        val body = buildNodeOnboardPayload(payload)
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/nodes/onboard")
            .post(body.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { raw -> parseNodeOnboardResponse(raw) }
    }

    /** `POST /api/v1/nodes/register-phone` */
    fun registerPhoneNode(payloadJson: String): Result<String> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${registerPhoneNodePath()}")
            .post(payloadJson.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { body -> body }
    }

    /** `POST /api/v1/nodes/{id}/phone-audio` */
    fun pushPhoneAudioFrame(nodeId: String, payloadJson: String): Result<Unit> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${phoneAudioPath(nodeId)}")
            .post(payloadJson.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `POST /api/v1/nodes/{id}/phone-video` */
    fun pushPhoneVideoFrame(nodeId: String, payloadJson: String): Result<Unit> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${phoneVideoPath(nodeId)}")
            .post(payloadJson.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `POST /api/v1/nodes/{id}/phone-audio-downlink` */
    fun pushPhoneAudioDownlink(nodeId: String, payloadJson: String): Result<Unit> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${phoneAudioDownlinkPath(nodeId)}")
            .post(payloadJson.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `GET /api/v1/nodes/{id}/phone-audio-downlink/latest` */
    fun fetchPhoneAudioDownlinkLatest(nodeId: String): Result<String> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${phoneAudioDownlinkLatestPath(nodeId)}")
            .get()
            .build()
        return executeRaw(req) { body -> body }
    }

    /** `POST /api/v1/nodes/{id}/phone-video-downlink` */
    fun pushPhoneVideoDownlink(nodeId: String, payloadJson: String): Result<Unit> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${phoneVideoDownlinkPath(nodeId)}")
            .post(payloadJson.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `GET /api/v1/nodes/{id}/phone-video-downlink/latest` */
    fun fetchPhoneVideoDownlinkLatest(nodeId: String): Result<String> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${phoneVideoDownlinkLatestPath(nodeId)}")
            .get()
            .build()
        return executeRaw(req) { body -> body }
    }

    /** `GET /api/v1/nodes/{id}/display-ir` or `GET /api/v1/display/ir` */
    fun fetchDisplayIr(nodeId: String? = null): Result<String> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${displayIrPath(nodeId)}")
            .get()
            .build()
        return executeRaw(req) { body -> body }
    }

    /** `POST /api/v1/display/ir/action` */
    fun dispatchDisplayAction(nodeId: String?, actionId: String): Result<Unit> {
        val payload = buildDisplayActionPayload(nodeId, actionId)
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${displayActionPath()}")
            .post(payload.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    /** `GET /api/v1/remote/{id}/clipboard` */
    fun fetchRemoteClipboard(nodeId: String): Result<String> {
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${remoteClipboardPath(nodeId)}")
            .get()
            .build()
        return executeRaw(req) { body -> parseClipboardResponse(body) }
    }

    /** `POST /api/v1/clipboard` */
    fun pushClipboardText(text: String): Result<Unit> {
        val payload = buildClipboardPayload(text)
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}${clipboardPath()}")
            .post(payload.toRequestBody(jsonMediaType))
            .build()
        return executeRaw(req) { Unit }
    }

    private fun <T> executeRaw(request: Request, mapper: (String) -> T): Result<T> {
        return try {
            buildMtlsClient().newCall(request).execute().use { response ->
                val body = response.body?.string().orEmpty()
                if (!response.isSuccessful) {
                    return Result.failure(
                        MobileApiException(response.code, body.ifEmpty { response.message }),
                    )
                }
                Result.success(mapper(body))
            }
        } catch (e: Exception) {
            Result.failure(e)
        }
    }

    companion object {
        /**
         * Pure-Kotlin JSON parser for `/api/v1/nodes` supporting both `{"nodes": [...]}`
         * and bare `[...]` JSON arrays.
         */
        fun parseNodesJson(rawJson: String): List<FleetNode> {
            val trimmed = rawJson.trim()
            if (trimmed.isEmpty()) return emptyList()

            val arr = if (trimmed.startsWith("[")) {
                JSONArray(trimmed)
            } else {
                val root = JSONObject(trimmed)
                root.optJSONArray("nodes") ?: JSONArray()
            }

            return List(arr.length()) { idx ->
                val obj = arr.getJSONObject(idx)
                val meshIp = obj.optString("mesh_ip", "").ifEmpty { obj.optString("meshIp", "") }
                val hardwareTarget = obj.optString("hardware_target", "")
                    .ifEmpty { obj.optString("hardwareTarget", "unknown") }
                val activeConsoleRaw = if (obj.has("active_console") && !obj.isNull("active_console")) {
                    obj.optString("active_console", "").ifEmpty { null }
                } else if (obj.has("activeConsole") && !obj.isNull("activeConsole")) {
                    obj.optString("activeConsole", "").ifEmpty { null }
                } else {
                    null
                }
                FleetNode(
                    id = obj.getString("id"),
                    name = obj.optString("name", obj.getString("id")),
                    meshIp = meshIp,
                    hardwareTarget = hardwareTarget,
                    online = obj.optBoolean("online", false),
                    activeConsole = activeConsoleRaw,
                )
            }
        }

        /**
         * Pure-Kotlin JSON parser for `/api/v1/approvals/pending` supporting both
         * `{"approvals": [...]}` and bare `[...]` JSON arrays.
         */
        fun parseApprovalsJson(rawJson: String): List<PendingApproval> {
            val trimmed = rawJson.trim()
            if (trimmed.isEmpty()) return emptyList()

            val arr = if (trimmed.startsWith("[")) {
                JSONArray(trimmed)
            } else {
                val root = JSONObject(trimmed)
                root.optJSONArray("approvals") ?: JSONArray()
            }

            return List(arr.length()) { idx ->
                val obj = arr.getJSONObject(idx)
                val agentName = obj.optString("agent_name", "")
                    .ifEmpty { obj.optString("agentName", "ozma-agent") }
                val actionSummary = obj.optString("action_summary", "")
                    .ifEmpty { obj.optString("actionSummary", "") }
                val workstation = obj.optString("workstation", "")
                    .ifEmpty { obj.optString("node_name", "") }
                val createdAt = if (obj.has("created_at") && !obj.isNull("created_at")) {
                    obj.optString("created_at", "").ifEmpty { null }
                } else {
                    null
                }
                PendingApproval(
                    id = obj.getString("id"),
                    agentName = agentName,
                    actionSummary = actionSummary,
                    workstation = workstation,
                    createdAt = createdAt,
                )
            }
        }

        internal fun powerActionPath(nodeId: String, action: PowerAction): String =
            "/api/v1/nodes/$nodeId/power/${action.wireValue}"

        internal fun registerPhoneNodePath(): String = "/api/v1/nodes/register-phone"

        internal fun phoneAudioPath(nodeId: String): String = "/api/v1/nodes/$nodeId/phone-audio"

        internal fun phoneVideoPath(nodeId: String): String = "/api/v1/nodes/$nodeId/phone-video"

        internal fun phoneAudioDownlinkPath(nodeId: String): String =
            "/api/v1/nodes/$nodeId/phone-audio-downlink"

        internal fun phoneAudioDownlinkLatestPath(nodeId: String): String =
            "/api/v1/nodes/$nodeId/phone-audio-downlink/latest"

        internal fun phoneVideoDownlinkPath(nodeId: String): String =
            "/api/v1/nodes/$nodeId/phone-video-downlink"

        internal fun phoneVideoDownlinkLatestPath(nodeId: String): String =
            "/api/v1/nodes/$nodeId/phone-video-downlink/latest"

        internal fun displayIrPath(nodeId: String? = null): String =
            if (!nodeId.isNullOrBlank()) {
                "/api/v1/nodes/$nodeId/display-ir"
            } else {
                "/api/v1/display/ir"
            }

        internal fun displayActionPath(): String = "/api/v1/display/ir/action"

        internal fun remoteClipboardPath(nodeId: String): String =
            "/api/v1/remote/$nodeId/clipboard"

        internal fun clipboardPath(): String = "/api/v1/clipboard"

        fun buildClipboardPayload(text: String): String =
            JSONObject().put("text", text).toString()

        fun parseClipboardResponse(rawJson: String): String {
            val trimmed = rawJson.trim()
            if (trimmed.isEmpty()) return ""
            return if (trimmed.startsWith("{")) {
                val obj = JSONObject(trimmed)
                obj.optString("text", "")
                    .ifEmpty { obj.optString("clipboard", "") }
                    .ifEmpty { obj.optString("content", "") }
            } else {
                rawJson
            }
        }

        fun buildDisplayActionPayload(nodeId: String?, actionId: String): String =
            JSONObject()
                .put("action_id", actionId)
                .apply {
                    if (!nodeId.isNullOrBlank()) {
                        put("node_id", nodeId)
                    }
                }
                .toString()

        fun buildPowerActionPayload(action: PowerAction): String =
            JSONObject().put("action", action.wireValue).toString()

        fun buildApprovalDecisionPayload(decision: ApprovalDecision): String =
            JSONObject().put("decision", decision.wireValue).toString()

        fun buildAgentPausedPayload(paused: Boolean): String =
            JSONObject().put("paused", paused).toString()

        fun buildNodeOnboardPayload(rawPayload: String): String {
            val trimmed = rawPayload.trim()
            if (trimmed.startsWith("{")) {
                return try {
                    JSONObject(trimmed).toString()
                } catch (_: Exception) {
                    JSONObject().put("payload", trimmed).toString()
                }
            }
            val parsed = QrAndNfcOnboarding.classifyAndParse(trimmed).getOrNull()
            return if (parsed is OnboardingPayload.NodeOrDisplayStick) {
                JSONObject()
                    .put("payload", parsed.rawPayload)
                    .put("token", parsed.token)
                    .apply {
                        if (!parsed.hardwareTarget.isNullOrBlank()) {
                            put("hardware_target", parsed.hardwareTarget)
                        }
                        if (!parsed.nodeName.isNullOrBlank()) {
                            put("name", parsed.nodeName)
                        }
                        if (!parsed.endpoint.isNullOrBlank()) {
                            put("endpoint", parsed.endpoint)
                        }
                    }
                    .toString()
            } else {
                JSONObject().put("payload", trimmed).toString()
            }
        }

        fun parseNodeOnboardResponse(rawJson: String): NodeOnboardResponse {
            val trimmed = rawJson.trim()
            if (trimmed.isEmpty()) return NodeOnboardResponse()
            val obj = JSONObject(trimmed)
            val nodeId = obj.optString("node_id", "").ifEmpty { obj.optString("id", "").ifEmpty { null } }
            val name = obj.optString("name", "").ifEmpty { null }
            val status = obj.optString("status", "onboarded").ifEmpty { "onboarded" }
            return NodeOnboardResponse(nodeId = nodeId, name = name, status = status)
        }
    }
}
