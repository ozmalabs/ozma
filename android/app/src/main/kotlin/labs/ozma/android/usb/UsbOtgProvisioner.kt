package labs.ozma.android.usb

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbDeviceConnection
import android.hardware.usb.UsbManager
import android.os.Build

/**
 * Hardware target categories recognized by [UsbOtgProvisioner] for USB OTG
 * serial console, RNDIS/CDC networking, and appliance provisioning.
 */
enum class UsbTargetKind {
    MILK_V_DUO_S,
    RASPBERRY_PI_USB_BOOT,
    SERIAL_UART_CP210X,
    SERIAL_UART_CH340,
    SERIAL_UART_FTDI,
    KVM_APPLIANCE_GADGET,
    ANDROID_ADB_GADGET,
}

/**
 * Classification metadata for a matched USB OTG device.
 */
data class UsbDeviceMatch(
    val vendorId: Int,
    val productId: Int,
    val kind: UsbTargetKind,
    val label: String,
    val hardwareHint: String,
    val supportsOtgProvisioning: Boolean,
) {
    val vidPidHex: String
        get() = "0x%04x:0x%04x".format(vendorId and 0xFFFF, productId and 0xFFFF)
}

/**
 * Enumerated Android [UsbDevice] paired with its optional Ozma target classification.
 */
data class EnumeratedUsbDevice(
    val deviceName: String,
    val device: UsbDevice,
    val match: UsbDeviceMatch?,
    val hasPermission: Boolean,
)

/**
 * Enumerates attached USB OTG hardware and classifies Ozma-compatible SBCs,
 * KVM-USB appliances, and USB-to-UART debug adapters.
 */
class UsbOtgProvisioner(context: Context) {

    private val appContext: Context = context.applicationContext

    private val usbManager: UsbManager? =
        appContext.getSystemService(Context.USB_SERVICE) as? UsbManager

    fun isUsbHostSupported(): Boolean = usbManager != null

    /**
     * Lists all currently attached USB devices with their Ozma target match and
     * current Android USB permission state.
     */
    fun enumerateDevices(): List<EnumeratedUsbDevice> {
        val manager = usbManager ?: return emptyList()
        return manager.deviceList.entries
            .sortedBy { it.key }
            .map { (name, device) ->
                EnumeratedUsbDevice(
                    deviceName = name,
                    device = device,
                    match = classifyUsbDevice(
                        vendorId = device.vendorId,
                        productId = device.productId,
                        productName = device.productName,
                        manufacturerName = device.manufacturerName,
                    ),
                    hasPermission = manager.hasPermission(device),
                )
            }
    }

    /**
     * Returns only attached USB devices that match a known Ozma SBC, KVM, or UART target.
     */
    fun enumerateMatchedDevices(): List<EnumeratedUsbDevice> =
        enumerateDevices().filter { it.match != null }

    fun hasPermission(device: UsbDevice): Boolean =
        usbManager?.hasPermission(device) == true

    fun requestPermission(device: UsbDevice, permissionIntent: PendingIntent) {
        usbManager?.requestPermission(device, permissionIntent)
    }

    /**
     * Requests Android USB host permission for [device] using a package-scoped
     * broadcast [PendingIntent] targeting [ACTION_USB_PERMISSION].
     *
     * Returns `true` if the system [UsbManager] is available and the request was
     * dispatched (or permission was already granted).
     */
    fun requestPermission(device: UsbDevice): Boolean {
        val manager = usbManager ?: return false
        if (manager.hasPermission(device)) return true
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0
        val intent = Intent(ACTION_USB_PERMISSION).setPackage(appContext.packageName)
        val pendingIntent = PendingIntent.getBroadcast(
            appContext,
            device.deviceId,
            intent,
            flags,
        )
        manager.requestPermission(device, pendingIntent)
        return true
    }

    fun openDevice(device: UsbDevice): UsbDeviceConnection? =
        usbManager?.openDevice(device)

    companion object {
        const val ACTION_USB_PERMISSION = "labs.ozma.android.USB_PERMISSION"
        const val VID_SOPHGO_CVITEK = 0x3346
        const val VID_GOOGLE_ADB = 0x18d1
        const val VID_BROADCOM_RPI_BOOT = 0x0a5c
        const val VID_RASPBERRY_PI = 0x2e8a
        const val VID_SILICON_LABS_CP210X = 0x10c4
        const val VID_WCH_CH340 = 0x1a86
        const val VID_FTDI = 0x0403
        const val VID_LINUX_FOUNDATION_GADGET = 0x1d6b

        /**
         * Pure-Kotlin VID:PID and descriptor classifier for Ozma SBC, KVM-USB,
         * and UART debug hardware targets. Returns `null` for unrecognized devices.
         */
        fun classifyUsbDevice(
            vendorId: Int,
            productId: Int,
            productName: String? = null,
            manufacturerName: String? = null,
        ): UsbDeviceMatch? {
            val descriptor = "${manufacturerName.orEmpty()} ${productName.orEmpty()}".lowercase()

            if (isKvmApplianceDescriptor(descriptor)) {
                return UsbDeviceMatch(
                    vendorId = vendorId,
                    productId = productId,
                    kind = UsbTargetKind.KVM_APPLIANCE_GADGET,
                    label = productName?.takeIf { it.isNotBlank() } ?: "KVM-USB Appliance (HID/CDC)",
                    hardwareHint = "kvm-usb",
                    supportsOtgProvisioning = true,
                )
            }

            return when (vendorId) {
                VID_SOPHGO_CVITEK -> UsbDeviceMatch(
                    vendorId = vendorId,
                    productId = productId,
                    kind = UsbTargetKind.MILK_V_DUO_S,
                    label = productName?.takeIf { it.isNotBlank() } ?: "Milk-V Duo S (SG2000 RNDIS/CDC)",
                    hardwareHint = "milkv-duo-s",
                    supportsOtgProvisioning = true,
                )

                VID_GOOGLE_ADB -> {
                    val isMilkV = descriptor.contains("milk") ||
                        descriptor.contains("duo") ||
                        descriptor.contains("rndis")
                    UsbDeviceMatch(
                        vendorId = vendorId,
                        productId = productId,
                        kind = if (isMilkV) UsbTargetKind.MILK_V_DUO_S else UsbTargetKind.ANDROID_ADB_GADGET,
                        label = productName?.takeIf { it.isNotBlank() }
                            ?: if (isMilkV) "Milk-V Duo S (ADB/RNDIS)" else "ADB / RNDIS USB Gadget",
                        hardwareHint = if (isMilkV) "milkv-duo-s" else "adb-rndis",
                        supportsOtgProvisioning = true,
                    )
                }

                VID_BROADCOM_RPI_BOOT,
                VID_RASPBERRY_PI,
                -> UsbDeviceMatch(
                    vendorId = vendorId,
                    productId = productId,
                    kind = UsbTargetKind.RASPBERRY_PI_USB_BOOT,
                    label = productName?.takeIf { it.isNotBlank() } ?: "Raspberry Pi USB Boot / Gadget",
                    hardwareHint = "raspberry-pi",
                    supportsOtgProvisioning = true,
                )

                VID_SILICON_LABS_CP210X -> UsbDeviceMatch(
                    vendorId = vendorId,
                    productId = productId,
                    kind = UsbTargetKind.SERIAL_UART_CP210X,
                    label = productName?.takeIf { it.isNotBlank() } ?: "Silicon Labs CP210x UART",
                    hardwareHint = "uart-cp210x",
                    supportsOtgProvisioning = true,
                )

                VID_WCH_CH340 -> UsbDeviceMatch(
                    vendorId = vendorId,
                    productId = productId,
                    kind = UsbTargetKind.SERIAL_UART_CH340,
                    label = productName?.takeIf { it.isNotBlank() } ?: "WCH CH340/CH341 UART",
                    hardwareHint = "uart-ch340",
                    supportsOtgProvisioning = true,
                )

                VID_FTDI -> UsbDeviceMatch(
                    vendorId = vendorId,
                    productId = productId,
                    kind = UsbTargetKind.SERIAL_UART_FTDI,
                    label = productName?.takeIf { it.isNotBlank() } ?: "FTDI USB-Serial UART",
                    hardwareHint = "uart-ftdi",
                    supportsOtgProvisioning = true,
                )

                VID_LINUX_FOUNDATION_GADGET -> UsbDeviceMatch(
                    vendorId = vendorId,
                    productId = productId,
                    kind = UsbTargetKind.KVM_APPLIANCE_GADGET,
                    label = productName?.takeIf { it.isNotBlank() } ?: "PiKVM / NanoKVM Composite HID+CDC",
                    hardwareHint = "kvm-usb",
                    supportsOtgProvisioning = true,
                )

                else -> null
            }
        }

        private fun isKvmApplianceDescriptor(descriptor: String): Boolean =
            descriptor.contains("nanokvm") ||
                descriptor.contains("pikvm") ||
                descriptor.contains("blikvm") ||
                descriptor.contains("tinypilot") ||
                descriptor.contains("jetkvm") ||
                descriptor.contains("gl.inet comet")
    }
}
