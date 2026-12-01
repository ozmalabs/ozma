package labs.ozma.android.ffi

import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.roundToInt

/**
 * JNI bridge to `libozma_android_ffi.so` with pure-Kotlin fallbacks for JVM unit tests
 * and environments where the native shared library is not loaded.
 */
object OzmaNative {

    private const val ENROLLMENT_SCHEME = "ozma-enroll://"
    private const val ENROLLMENT_VERSION = "v1"
    private const val MIN_TOKEN_LEN = 8
    private const val MAX_TOKEN_LEN = 512

    @Volatile
    var isNativeLoaded: Boolean = false
        private set

    init {
        isNativeLoaded = try {
            System.loadLibrary("ozma_android_ffi")
            true
        } catch (_: UnsatisfiedLinkError) {
            false
        }
    }

    /** Native C-ABI/JNI entry point for parsing `ozma-enroll://v1/...` URIs. */
    external fun parseEnrollmentUri(uri: String): String

    /** Native C-ABI/JNI entry point for translating touch/trackpad JSON into `InputEvent`s. */
    external fun translateTouch(requestJson: String): String

    /** Native C-ABI/JNI entry point for flattening `ozma-display-ir` `PhysicalScene` JSON. */
    external fun projectDisplayIr(sceneJson: String): String

    /**
     * Parses an `ozma-enroll://v1/<token>/<fingerprint>/<endpoint>` URI using the native
     * library when available, or the pure-Kotlin fallback otherwise.
     */
    fun parseEnrollmentUriSafe(uri: String): Result<EnrollmentUriData> {
        val json = if (isNativeLoaded) {
            parseEnrollmentUri(uri)
        } else {
            parseEnrollmentUriFallback(uri)
        }
        return decodeEnvelope(json) { data ->
            EnrollmentUriData(
                version = data.getString("version"),
                token = data.getString("token"),
                controllerFingerprint = data.getString("controller_fingerprint"),
                endpoint = data.getString("endpoint"),
                host = data.getString("host"),
                port = data.getInt("port"),
            )
        }
    }

    /**
     * Translates a touch/trackpad JSON request using the native library when available,
     * or the pure-Kotlin fallback otherwise.
     */
    fun translateTouchSafe(requestJson: String): Result<List<JSONObject>> {
        val json = if (isNativeLoaded) {
            translateTouch(requestJson)
        } else {
            translateTouchFallback(requestJson)
        }
        return decodeArrayEnvelope(json)
    }

    /**
     * Projects a `PhysicalScene` JSON string into a flat [DisplayProjectionData] list.
     */
    fun projectDisplayIrSafe(sceneJson: String): Result<DisplayProjectionData> {
        val json = if (isNativeLoaded) {
            projectDisplayIr(sceneJson)
        } else {
            projectDisplayIrFallback(sceneJson)
        }
        return decodeEnvelope(json) { data ->
            val nodesJson = data.optJSONArray("nodes") ?: JSONArray()
            val nodes = buildList(nodesJson.length()) {
                for (i in 0 until nodesJson.length()) {
                    val n = nodesJson.getJSONObject(i)
                    add(
                        DisplayNodeData(
                            id = n.getString("id"),
                            parentId = n.optString("parent_id", "").ifEmpty { null },
                            depth = n.optInt("depth", 0),
                            x = n.optInt("x", 0),
                            y = n.optInt("y", 0),
                            width = n.optInt("width", 0),
                            height = n.optInt("height", 0),
                            role = n.optString("role", "unknown"),
                            label = n.optString("label", "").ifEmpty { null },
                            value = n.optString("value", "").ifEmpty { null },
                            interactive = n.optBoolean("interactive", false),
                            focused = n.optBoolean("focused", false),
                            occluded = n.optBoolean("occluded", false),
                        ),
                    )
                }
            }
            DisplayProjectionData(
                nodeCount = data.optInt("node_count", nodes.size),
                nodes = nodes,
            )
        }
    }

    internal fun parseEnrollmentUriFallback(raw: String): String {
        if (raw.isEmpty()) {
            return errorJson("enrollment URI must not be empty")
        }
        if (raw.any { it.isISOControl() || it.isWhitespace() }) {
            return errorJson("enrollment URI contains control characters or whitespace")
        }
        if (!raw.startsWith(ENROLLMENT_SCHEME)) {
            return errorJson("enrollment URI must start with `$ENROLLMENT_SCHEME`")
        }

        val rest = raw.removePrefix(ENROLLMENT_SCHEME)
        val parts = rest.split('/')
        if (parts.size != 4) {
            return errorJson("enrollment URI must have format `ozma-enroll://v1/<token>/<controller_fingerprint>/<endpoint>`")
        }

        val (version, token, fingerprintRaw, endpointRaw) = parts
        if (version != ENROLLMENT_VERSION) {
            return errorJson("unsupported enrollment URI version `$version`; expected `$ENROLLMENT_VERSION`")
        }

        if (token.length < MIN_TOKEN_LEN || token.length > MAX_TOKEN_LEN ||
            !token.all { it.isLetterOrDigit() || it == '-' || it == '_' }
        ) {
            return errorJson("invalid enrollment token: expected 8..512 URL-safe characters")
        }

        val fpNormalized = fingerprintRaw.removePrefix("sha256:").removePrefix("SHA256:").lowercase()
        if (fpNormalized.length != 64 || !fpNormalized.all { it in '0'..'9' || it in 'a'..'f' }) {
            return errorJson("invalid controller fingerprint: expected 64 hex characters")
        }

        val (host, port) = parseEndpoint(endpointRaw)
            ?: return errorJson("invalid controller endpoint: `$endpointRaw`")
        val canonicalEndpoint = if (host.contains(':')) "[$host]:$port" else "$host:$port"

        val data = JSONObject()
            .put("version", version)
            .put("token", token)
            .put("controller_fingerprint", fpNormalized)
            .put("endpoint", canonicalEndpoint)
            .put("host", host)
            .put("port", port)

        return JSONObject().put("ok", true).put("data", data).toString()
    }

    internal fun translateTouchFallback(requestJson: String): String {
        return try {
            val req = JSONObject(requestJson)
            val mode = req.optString("mode", "direct_touch")
            if (mode == "view_only") {
                return JSONObject().put("ok", true).put("data", JSONArray()).toString()
            }

            val width = req.getInt("target_width").coerceAtLeast(1)
            val height = req.getInt("target_height").coerceAtLeast(1)
            val sensitivity = req.optDouble("trackpad_sensitivity", 1.0)
            val displayId = req.optString("display_id", "").ifEmpty { null }
            val event = req.getJSONObject("event")
            val action = event.getString("action")
            val x = event.getDouble("x")
            val y = event.getDouble("y")
            val pointerCount = event.optInt("pointer_count", 1)
            val button = event.optString("button", "left")

            val out = JSONArray()
            when (mode) {
                "direct_touch" -> {
                    val absX = (x.coerceIn(0.0, 1.0) * width).roundToInt().coerceIn(0, width)
                    val absY = (y.coerceIn(0.0, 1.0) * height).roundToInt().coerceIn(0, height)
                    val ptrAbs = JSONObject()
                        .put("type", "pointer_absolute")
                        .put(
                            "data",
                            JSONObject()
                                .put("x", absX)
                                .put("y", absY)
                                .apply { if (displayId != null) put("display_id", displayId) },
                        )
                    out.put(ptrAbs)
                    if (action == "down" || action == "up" || action == "cancel") {
                        out.put(
                            JSONObject()
                                .put("type", "button")
                                .put(
                                    "data",
                                    JSONObject()
                                        .put("button", button)
                                        .put("down", action == "down"),
                                ),
                        )
                    }
                }

                "trackpad" -> {
                    if (action == "scroll" || (action == "move" && pointerCount >= 2)) {
                        out.put(
                            JSONObject()
                                .put("type", "scroll")
                                .put(
                                    "data",
                                    JSONObject()
                                        .put("dx", (x * sensitivity).roundToInt())
                                        .put("dy", (y * sensitivity).roundToInt()),
                                ),
                        )
                    } else if (action == "move") {
                        out.put(
                            JSONObject()
                                .put("type", "pointer_relative")
                                .put(
                                    "data",
                                    JSONObject()
                                        .put("dx", (x * sensitivity).roundToInt())
                                        .put("dy", (y * sensitivity).roundToInt()),
                                ),
                        )
                    } else if (action == "down" || action == "up") {
                        out.put(
                            JSONObject()
                                .put("type", "button")
                                .put(
                                    "data",
                                    JSONObject()
                                        .put("button", button)
                                        .put("down", action == "down"),
                                ),
                        )
                    }
                }

                else -> return errorJson("unknown pointer mode: $mode")
            }

            JSONObject().put("ok", true).put("data", out).toString()
        } catch (e: Exception) {
            errorJson("invalid touch request JSON: ${e.message}")
        }
    }

    internal fun projectDisplayIrFallback(sceneJson: String): String {
        if (sceneJson.isBlank()) {
            return errorJson("display IR JSON must not be empty")
        }
        return try {
            val scene = JSONObject(sceneJson)
            val rawNodes = scene.optJSONArray("nodes") ?: JSONArray()
            val flatNodes = JSONArray()

            fun flatten(arr: JSONArray, parentId: String?, depth: Int) {
                for (i in 0 until arr.length()) {
                    val node = arr.getJSONObject(i)
                    val id = node.getString("id")
                    val bounds = node.optJSONObject("bounds") ?: JSONObject()
                    flatNodes.put(
                        JSONObject()
                            .put("id", id)
                            .apply { if (parentId != null) put("parent_id", parentId) }
                            .put("depth", depth)
                            .put("x", bounds.optInt("x", 0))
                            .put("y", bounds.optInt("y", 0))
                            .put("width", bounds.optInt("width", 0))
                            .put("height", bounds.optInt("height", 0))
                            .put("role", node.optString("role", "unknown").lowercase())
                            .apply {
                                if (node.has("label") && !node.isNull("label")) {
                                    put("label", node.getString("label"))
                                }
                                if (node.has("value") && !node.isNull("value")) {
                                    put("value", node.getString("value"))
                                }
                            }
                            .put("interactive", node.optBoolean("interactive", false))
                            .put("focused", node.optBoolean("focused", false))
                            .put("occluded", node.optBoolean("occluded", false)),
                    )
                    val children = node.optJSONArray("children")
                    if (children != null) {
                        flatten(children, id, depth + 1)
                    }
                }
            }

            flatten(rawNodes, null, 0)
            val data = JSONObject()
                .put("node_count", flatNodes.length())
                .put("nodes", flatNodes)
            JSONObject().put("ok", true).put("data", data).toString()
        } catch (e: Exception) {
            errorJson("failed to parse PhysicalScene JSON: ${e.message}")
        }
    }

    private fun parseEndpoint(raw: String): Pair<String, Int>? {
        if (raw.isEmpty()) return null
        val host: String
        val portStr: String
        if (raw.startsWith('[')) {
            val closeIdx = raw.indexOf(']')
            if (closeIdx <= 1 || closeIdx + 2 > raw.length || raw[closeIdx + 1] != ':') {
                return null
            }
            host = raw.substring(1, closeIdx)
            portStr = raw.substring(closeIdx + 2)
        } else {
            val colonIdx = raw.lastIndexOf(':')
            if (colonIdx <= 0 || colonIdx == raw.length - 1) return null
            host = raw.substring(0, colonIdx)
            portStr = raw.substring(colonIdx + 1)
            if (host.contains(':')) return null
        }

        val port = portStr.toIntOrNull() ?: return null
        if (port !in 1..65535) return null
        return host to port
    }

    private fun <T> decodeEnvelope(json: String, mapper: (JSONObject) -> T): Result<T> {
        return try {
            val root = JSONObject(json)
            if (root.optBoolean("ok", false)) {
                Result.success(mapper(root.getJSONObject("data")))
            } else {
                Result.failure(IllegalArgumentException(root.optString("error", "unknown FFI error")))
            }
        } catch (e: Exception) {
            Result.failure(e)
        }
    }

    private fun decodeArrayEnvelope(json: String): Result<List<JSONObject>> {
        return try {
            val root = JSONObject(json)
            if (root.optBoolean("ok", false)) {
                val arr = root.getJSONArray("data")
                val list = buildList(arr.length()) {
                    for (i in 0 until arr.length()) {
                        add(arr.getJSONObject(i))
                    }
                }
                Result.success(list)
            } else {
                Result.failure(IllegalArgumentException(root.optString("error", "unknown FFI error")))
            }
        } catch (e: Exception) {
            Result.failure(e)
        }
    }

    private fun errorJson(message: String): String =
        JSONObject().put("ok", false).put("error", message).toString()
}

data class EnrollmentUriData(
    val version: String,
    val token: String,
    val controllerFingerprint: String,
    val endpoint: String,
    val host: String,
    val port: Int,
)

data class DisplayNodeData(
    val id: String,
    val parentId: String?,
    val depth: Int,
    val x: Int,
    val y: Int,
    val width: Int,
    val height: Int,
    val role: String,
    val label: String?,
    val value: String?,
    val interactive: Boolean,
    val focused: Boolean,
    val occluded: Boolean,
)

data class DisplayProjectionData(
    val nodeCount: Int,
    val nodes: List<DisplayNodeData>,
)
