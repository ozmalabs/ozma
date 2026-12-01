package labs.ozma.android

import labs.ozma.android.network.ControllerFleetClient
import labs.ozma.android.usb.UsbTargetKind
import labs.ozma.android.usb.buildUsbProvisioningCommand
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class BiometricClipboardProvisionTest {

    @Test
    fun clipboardPathsMatchControllerApiRoutes() {
        assertEquals("/api/v1/remote/node-42/clipboard", ControllerFleetClient.remoteClipboardPath("node-42"))
        assertEquals("/api/v1/clipboard", ControllerFleetClient.clipboardPath())
    }

    @Test
    fun buildClipboardPayloadSerializesTextJson() {
        val payload = ControllerFleetClient.buildClipboardPayload("hello\nworld")
        val json = JSONObject(payload)
        assertEquals("hello\nworld", json.getString("text"))
    }

    @Test
    fun parseClipboardResponseHandlesJsonAndPlainText() {
        assertEquals("from-host", ControllerFleetClient.parseClipboardResponse("""{"text":"from-host"}"""))
        assertEquals("alt-field", ControllerFleetClient.parseClipboardResponse("""{"clipboard":"alt-field"}"""))
        assertEquals("plain-text", ControllerFleetClient.parseClipboardResponse("plain-text"))
        assertEquals("", ControllerFleetClient.parseClipboardResponse("   "))
    }

    @Test
    fun buildUsbProvisioningCommandProducesBoundedSingleLineBootstrapJson() {
        val cmd = buildUsbProvisioningCommand(
            controllerUrl = "https://controller.ozma.local:8443",
            nodeToken = "tok-abc-123",
            targetKind = UsbTargetKind.MILK_V_DUO_S,
        )
        assertFalse(cmd.contains('\n'))
        assertFalse(cmd.contains('\r'))

        val root = JSONObject(cmd)
        val bootstrap = root.getJSONObject("ozma_bootstrap")
        assertEquals("https://controller.ozma.local:8443", bootstrap.getString("controller"))
        assertEquals("tok-abc-123", bootstrap.getString("token"))
        assertEquals("milk_v_duo_s", bootstrap.getString("target"))
    }

    @Test(expected = IllegalArgumentException::class)
    fun buildUsbProvisioningCommandRejectsNewlineInControllerUrl() {
        buildUsbProvisioningCommand(
            controllerUrl = "https://controller.ozma.local:8443\nrm -rf /",
            nodeToken = "tok-abc-123",
            targetKind = UsbTargetKind.KVM_APPLIANCE_GADGET,
        )
    }

    @Test(expected = IllegalArgumentException::class)
    fun buildUsbProvisioningCommandRejectsCarriageReturnInToken() {
        buildUsbProvisioningCommand(
            controllerUrl = "https://controller.ozma.local:8443",
            nodeToken = "tok-abc\r",
            targetKind = UsbTargetKind.SERIAL_UART_CP210X,
        )
    }

    @Test(expected = IllegalArgumentException::class)
    fun buildUsbProvisioningCommandRejectsControlCharacters() {
        buildUsbProvisioningCommand(
            controllerUrl = "https://controller.ozma.local:8443",
            nodeToken = "tok\u0007bell",
            targetKind = UsbTargetKind.SERIAL_UART_FTDI,
        )
    }

    @Test(expected = IllegalArgumentException::class)
    fun buildUsbProvisioningCommandRejectsBlankFields() {
        buildUsbProvisioningCommand(
            controllerUrl = "   ",
            nodeToken = "tok-abc-123",
            targetKind = UsbTargetKind.RASPBERRY_PI_USB_BOOT,
        )
    }
}
