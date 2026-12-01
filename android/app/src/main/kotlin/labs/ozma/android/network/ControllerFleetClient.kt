package labs.ozma.android.network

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

    /** `POST /api/v1/nodes/{id}/power` */
    fun powerAction(nodeId: String, action: PowerAction): Result<Unit> {
        val payload = buildPowerActionPayload(action)
        val req = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/v1/nodes/$nodeId/power")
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

        fun buildPowerActionPayload(action: PowerAction): String =
            JSONObject().put("action", action.wireValue).toString()

        fun buildApprovalDecisionPayload(decision: ApprovalDecision): String =
            JSONObject().put("decision", decision.wireValue).toString()

        fun buildAgentPausedPayload(paused: Boolean): String =
            JSONObject().put("paused", paused).toString()
    }
}
