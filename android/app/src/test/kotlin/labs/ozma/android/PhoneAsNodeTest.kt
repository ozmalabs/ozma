package labs.ozma.android

import labs.ozma.android.node.PhoneNodeCapabilities
import labs.ozma.android.node.buildPhoneNodeRegistrationPayload
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PhoneAsNodeTest {

    @Test
    fun buildsFullPhoneNodePayloadWithUac2AndCamera() {
        val raw = buildPhoneNodeRegistrationPayload(
            deviceId = "pixel-9-pro",
            meshIp = "10.202.0.12",
            cameraEnabled = true,
            micEnabled = true,
            uac2Enabled = true,
        )

        val root = JSONObject(raw)
        assertEquals("pixel-9-pro", root.getString("id"))
        assertEquals("phone", root.getString("type"))
        assertEquals("10.202.0.12", root.getString("mesh_ip"))
        assertTrue(root.getBoolean("mobile"))
        assertEquals("Android", root.getString("vendor"))
        assertEquals("usb", root.getString("connection"))

        val caps = root.getJSONObject("capabilities")
        assertTrue(caps.getBoolean("camera"))
        assertTrue(caps.getBoolean("microphone"))
        assertTrue(caps.getBoolean("uac2_audio"))

        val ports = root.getJSONArray("ports")
        val portMap = (0 until ports.length()).associate { idx ->
            val p = ports.getJSONObject(idx)
            p.getString("id") to (p.getString("direction") to p.getString("media_type"))
        }
        assertEquals("source" to "video", portMap["camera"])
        assertEquals("source" to "audio", portMap["audio_in"])
        assertEquals("sink" to "audio", portMap["audio_out"])
        assertEquals("source" to "data", portMap["battery"])
    }

    @Test
    fun buildsMinimalWireGuardPhonePayloadWithoutMediaPorts() {
        val raw = buildPhoneNodeRegistrationPayload(
            deviceId = "graphene-phone",
            meshIp = "10.202.0.44",
            cameraEnabled = false,
            micEnabled = false,
            uac2Enabled = false,
        )

        val root = JSONObject(raw)
        assertEquals("graphene-phone", root.getString("id"))
        assertEquals("phone", root.getString("type"))
        assertEquals("wireguard", root.getString("connection"))

        val caps = root.getJSONObject("capabilities")
        assertFalse(caps.getBoolean("camera"))
        assertFalse(caps.getBoolean("microphone"))
        assertFalse(caps.getBoolean("uac2_audio"))

        val ports = root.getJSONArray("ports")
        assertEquals(1, ports.length())
        assertEquals("battery", ports.getJSONObject(0).getString("id"))
    }

    @Test
    fun micOnlyEnablesAudioInWithoutAudioOut() {
        val caps = PhoneNodeCapabilities(
            deviceId = "field-phone",
            meshIp = "10.202.0.99",
            cameraEnabled = false,
            micEnabled = true,
            uac2Enabled = false,
        )
        assertTrue(caps.hasMediaPorts)
        val portIds = caps.toPorts().map { it.id }
        assertEquals(listOf("audio_in", "battery"), portIds)

        val root = JSONObject(buildPhoneNodeRegistrationPayload(caps))
        assertEquals("wireguard", root.getString("connection"))
        assertTrue(root.getJSONObject("capabilities").getBoolean("microphone"))
        assertFalse(root.getJSONObject("capabilities").getBoolean("uac2_audio"))
    }

    @Test(expected = IllegalArgumentException::class)
    fun rejectsBlankDeviceId() {
        buildPhoneNodeRegistrationPayload(
            deviceId = "   ",
            meshIp = "10.202.0.10",
            cameraEnabled = false,
            micEnabled = false,
            uac2Enabled = false,
        )
    }

    @Test(expected = IllegalArgumentException::class)
    fun rejectsBlankMeshIp() {
        buildPhoneNodeRegistrationPayload(
            deviceId = "pixel-8",
            meshIp = "",
            cameraEnabled = false,
            micEnabled = false,
            uac2Enabled = false,
        )
    }
}
