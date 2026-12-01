package labs.ozma.android.node

import org.json.JSONArray
import org.json.JSONObject

/**
 * A single directed media/control/telemetry port exposed by an Ozma `phone`
 * device primitive (see `docs/routing/graph-primitives.md` §2.2/§2.9 and
 * `docs/routing/devices.md`).
 */
data class PhoneNodePort(
    val id: String,
    val direction: String,
    val mediaType: String,
)

/**
 * Pure-Kotlin capability descriptor for registering an Android device as an
 * optional Ozma `phone` node on the WireGuard mesh or USB UAC2 bridge.
 */
data class PhoneNodeCapabilities(
    val deviceId: String,
    val meshIp: String,
    val cameraEnabled: Boolean = false,
    val micEnabled: Boolean = false,
    val uac2Enabled: Boolean = false,
    val vendor: String = "Android",
    val connection: String = if (uac2Enabled) "usb" else "wireguard",
) {
    init {
        require(deviceId.isNotBlank()) { "deviceId must not be blank" }
        require(meshIp.isNotBlank()) { "meshIp must not be blank" }
    }

    val hasMediaPorts: Boolean
        get() = cameraEnabled || micEnabled || uac2Enabled

    fun toPorts(): List<PhoneNodePort> = buildList {
        if (cameraEnabled) {
            add(PhoneNodePort(id = "camera", direction = "source", mediaType = "video"))
        }
        if (micEnabled || uac2Enabled) {
            add(PhoneNodePort(id = "audio_in", direction = "source", mediaType = "audio"))
        }
        if (uac2Enabled) {
            add(PhoneNodePort(id = "audio_out", direction = "sink", mediaType = "audio"))
        }
        add(PhoneNodePort(id = "battery", direction = "source", mediaType = "data"))
    }
}

/**
 * Builds the JSON registration payload for Ozma's `phone` node primitive
 * (`docs/routing/graph-primitives.md` §2.9).
 */
fun buildPhoneNodeRegistrationPayload(
    deviceId: String,
    meshIp: String,
    cameraEnabled: Boolean = false,
    micEnabled: Boolean = false,
    uac2Enabled: Boolean = false,
): String = buildPhoneNodeRegistrationPayload(
    PhoneNodeCapabilities(
        deviceId = deviceId,
        meshIp = meshIp,
        cameraEnabled = cameraEnabled,
        micEnabled = micEnabled,
        uac2Enabled = uac2Enabled,
    ),
)

/**
 * Serializes [capabilities] into an Ozma `phone` node registration JSON payload.
 */
fun buildPhoneNodeRegistrationPayload(capabilities: PhoneNodeCapabilities): String {
    val portsArray = JSONArray()
    capabilities.toPorts().forEach { port ->
        portsArray.put(
            JSONObject()
                .put("id", port.id)
                .put("direction", port.direction)
                .put("media_type", port.mediaType),
        )
    }

    val capabilitiesJson = JSONObject()
        .put("camera", capabilities.cameraEnabled)
        .put("microphone", capabilities.micEnabled)
        .put("uac2_audio", capabilities.uac2Enabled)

    return JSONObject()
        .put("id", capabilities.deviceId)
        .put("type", "phone")
        .put("mesh_ip", capabilities.meshIp)
        .put("mobile", true)
        .put("vendor", capabilities.vendor)
        .put("connection", capabilities.connection)
        .put("capabilities", capabilitiesJson)
        .put("ports", portsArray)
        .toString()
}
