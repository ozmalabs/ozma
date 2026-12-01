package labs.ozma.android

import labs.ozma.android.ffi.OzmaNative
import labs.ozma.android.ui.DisplayNodeKind
import labs.ozma.android.ui.buildDisplayTree
import labs.ozma.android.ui.classifyDisplayRole
import labs.ozma.android.ui.parseProgressFraction
import labs.ozma.android.usb.UsbOtgProvisioner
import labs.ozma.android.usb.UsbTargetKind
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DisplayIrAndUsbTest {

    @Test
    fun projectsAndBuildsNestedDisplayIrTree() {
        val sceneJson = """
            {
              "viewport": {"x": 0, "y": 0, "width": 1080, "height": 720},
              "nodes": [
                {
                  "id": "ctrl-panel",
                  "bounds": {"x": 0, "y": 0, "width": 1080, "height": 320},
                  "role": "panel",
                  "label": "Controller Status",
                  "children": [
                    {
                      "id": "hdr-row",
                      "bounds": {"x": 16, "y": 16, "width": 1000, "height": 40},
                      "role": "row",
                      "children": [
                        {
                          "id": "badge-online",
                          "bounds": {"x": 16, "y": 16, "width": 120, "height": 32},
                          "role": "status",
                          "label": "Online"
                        },
                        {
                          "id": "cpu-gauge",
                          "bounds": {"x": 150, "y": 16, "width": 300, "height": 32},
                          "role": "gauge",
                          "label": "CPU",
                          "value": "42%"
                        }
                      ]
                    },
                    {
                      "id": "btn-bios",
                      "bounds": {"x": 16, "y": 72, "width": 160, "height": 40},
                      "role": "button",
                      "label": "UEFI Setup",
                      "interactive": true,
                      "focused": true
                    }
                  ]
                }
              ]
            }
        """.trimIndent()

        val projection = OzmaNative.projectDisplayIrSafe(sceneJson).getOrThrow()
        assertEquals(5, projection.nodeCount)

        val roots = buildDisplayTree(projection.nodes)
        assertEquals(1, roots.size)

        val panel = roots.first()
        assertEquals("ctrl-panel", panel.data.id)
        assertEquals(DisplayNodeKind.PANEL, panel.kind)
        assertEquals(2, panel.children.size)

        val row = panel.children[0]
        assertEquals(DisplayNodeKind.ROW, row.kind)
        assertEquals(2, row.children.size)
        assertEquals(DisplayNodeKind.STATUS, row.children[0].kind)
        assertEquals(DisplayNodeKind.GAUGE, row.children[1].kind)
        assertEquals(0.42f, parseProgressFraction(row.children[1].data.value)!!, 0.001f)

        val btn = panel.children[1]
        assertEquals(DisplayNodeKind.BUTTON, btn.kind)
        assertTrue(btn.data.interactive)
        assertTrue(btn.data.focused)
    }

    @Test
    fun classifiesAllSupportedDisplayIrRoles() {
        assertEquals(DisplayNodeKind.HEADING, classifyDisplayRole("heading"))
        assertEquals(DisplayNodeKind.TEXT, classifyDisplayRole("TEXT"))
        assertEquals(DisplayNodeKind.CARD, classifyDisplayRole("card"))
        assertEquals(DisplayNodeKind.PANEL, classifyDisplayRole("panel"))
        assertEquals(DisplayNodeKind.CONTAINER, classifyDisplayRole("container"))
        assertEquals(DisplayNodeKind.GAUGE, classifyDisplayRole("gauge"))
        assertEquals(DisplayNodeKind.PROGRESS, classifyDisplayRole("progress"))
        assertEquals(DisplayNodeKind.STATUS, classifyDisplayRole("status"))
        assertEquals(DisplayNodeKind.BADGE, classifyDisplayRole("badge"))
        assertEquals(DisplayNodeKind.ROW, classifyDisplayRole("row"))
        assertEquals(DisplayNodeKind.COLUMN, classifyDisplayRole("column"))
        assertEquals(DisplayNodeKind.BUTTON, classifyDisplayRole("button"))
        assertEquals(DisplayNodeKind.UNKNOWN, classifyDisplayRole("custom_widget"))
    }

    @Test
    fun parsesProgressFractionsAndRejectsBlankScene() {
        assertEquals(0.65f, parseProgressFraction("65%")!!, 0.001f)
        assertEquals(0.42f, parseProgressFraction("0.42")!!, 0.001f)
        assertEquals(0.75f, parseProgressFraction("3 / 4")!!, 0.001f)
        assertEquals(1.0f, parseProgressFraction("150%")!!, 0.001f)
        assertNull(parseProgressFraction(null))
        assertNull(parseProgressFraction("unknown"))
        assertTrue(OzmaNative.projectDisplayIrSafe("   ").isFailure)
    }

    @Test
    fun classifiesOzmaSbcKvmAndUartUsbDevices() {
        val milkv = UsbOtgProvisioner.classifyUsbDevice(0x3346, 0x1000)
        assertNotNull(milkv)
        assertEquals(UsbTargetKind.MILK_V_DUO_S, milkv!!.kind)
        assertEquals("0x3346:0x1000", milkv.vidPidHex)
        assertTrue(milkv.supportsOtgProvisioning)

        val milkvAdb = UsbOtgProvisioner.classifyUsbDevice(0x18d1, 0x4ee7, productName = "Milk-V Duo S RNDIS")
        assertNotNull(milkvAdb)
        assertEquals(UsbTargetKind.MILK_V_DUO_S, milkvAdb!!.kind)

        val genericAdb = UsbOtgProvisioner.classifyUsbDevice(0x18d1, 0x4ee7)
        assertNotNull(genericAdb)
        assertEquals(UsbTargetKind.ANDROID_ADB_GADGET, genericAdb!!.kind)

        val rpiBoot = UsbOtgProvisioner.classifyUsbDevice(0x0a5c, 0x2711)
        assertNotNull(rpiBoot)
        assertEquals(UsbTargetKind.RASPBERRY_PI_USB_BOOT, rpiBoot!!.kind)

        val cp210x = UsbOtgProvisioner.classifyUsbDevice(0x10c4, 0xea60)
        assertNotNull(cp210x)
        assertEquals(UsbTargetKind.SERIAL_UART_CP210X, cp210x!!.kind)

        val ch340 = UsbOtgProvisioner.classifyUsbDevice(0x1a86, 0x7523)
        assertNotNull(ch340)
        assertEquals(UsbTargetKind.SERIAL_UART_CH340, ch340!!.kind)

        val ftdi = UsbOtgProvisioner.classifyUsbDevice(0x0403, 0x6001)
        assertNotNull(ftdi)
        assertEquals(UsbTargetKind.SERIAL_UART_FTDI, ftdi!!.kind)

        val compositeKvm = UsbOtgProvisioner.classifyUsbDevice(0x1d6b, 0x0104)
        assertNotNull(compositeKvm)
        assertEquals(UsbTargetKind.KVM_APPLIANCE_GADGET, compositeKvm!!.kind)

        val nanoKvm = UsbOtgProvisioner.classifyUsbDevice(0x3346, 0x1003, productName = "Sipeed NanoKVM")
        assertNotNull(nanoKvm)
        assertEquals(UsbTargetKind.KVM_APPLIANCE_GADGET, nanoKvm!!.kind)

        assertNull(UsbOtgProvisioner.classifyUsbDevice(0x1234, 0x5678, productName = "Generic Mouse"))
    }
}
