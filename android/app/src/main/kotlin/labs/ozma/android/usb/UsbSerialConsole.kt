package labs.ozma.android.usb

import android.hardware.usb.UsbConstants
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbDeviceConnection
import android.hardware.usb.UsbEndpoint
import android.hardware.usb.UsbInterface
import android.hardware.usb.UsbManager
import org.json.JSONObject
import java.io.Closeable
import java.nio.charset.StandardCharsets
import java.util.Locale

private const val MAX_PROVISION_FIELD_CHARS = 512

private fun validateProvisioningField(value: String, fieldName: String): String {
    for (ch in value) {
        if (ch == '\r' || ch == '\n' || ch == '\t' || ch.code < 0x20 || ch.code == 0x7F || ch.code in 0x80..0x9F) {
            throw IllegalArgumentException("$fieldName contains forbidden control or newline characters")
        }
    }
    val trimmed = value.trim()
    require(trimmed.isNotEmpty()) { "$fieldName must not be blank" }
    require(trimmed.length <= MAX_PROVISION_FIELD_CHARS) {
        "$fieldName exceeds $MAX_PROVISION_FIELD_CHARS characters"
    }
    return trimmed
}

/**
 * Builds a bounded, single-line JSON bootstrap command for USB OTG serial
 * node provisioning (`{"ozma_bootstrap":{"controller":...,"token":...,"target":...}}`).
 *
 * Rejects blank inputs, oversized values, and any newline or control characters.
 */
fun buildUsbProvisioningCommand(
    controllerUrl: String,
    nodeToken: String,
    targetKind: UsbTargetKind,
): String {
    val cleanController = validateProvisioningField(controllerUrl, "controllerUrl")
    val cleanToken = validateProvisioningField(nodeToken, "nodeToken")
    val inner = JSONObject()
        .put("controller", cleanController)
        .put("token", cleanToken)
        .put("target", targetKind.name.lowercase(Locale.ROOT))
    return JSONObject()
        .put("ozma_bootstrap", inner)
        .toString()
}

/**
 * Builds the 7-byte USB CDC-ACM `SET_LINE_CODING` control transfer payload
 * (`dwDTERate` little-endian, `bCharFormat`, `bParityType`, `bDataBits`).
 */
fun cdcSetLineCodingPayload(
    baudRate: Int,
    stopBits: Int = 0,
    parityType: Int = 0,
    dataBits: Int = 8,
): ByteArray {
    require(baudRate > 0) { "baudRate must be positive" }
    require(stopBits in 0..2) { "stopBits must be 0 (1), 1 (1.5), or 2 (2)" }
    require(parityType in 0..4) { "parityType must be in 0..4" }
    require(dataBits in setOf(5, 6, 7, 8, 16)) { "dataBits must be 5, 6, 7, 8, or 16" }

    return byteArrayOf(
        (baudRate and 0xFF).toByte(),
        ((baudRate ushr 8) and 0xFF).toByte(),
        ((baudRate ushr 16) and 0xFF).toByte(),
        ((baudRate ushr 24) and 0xFF).toByte(),
        stopBits.toByte(),
        parityType.toByte(),
        dataBits.toByte(),
    )
}

/**
 * Pure-Kotlin bounded serial console line accumulator.
 *
 * Splits incoming chunks on `\r\n` or `\n`, strips non-printable control
 * characters (preserving `\t`), caps the incomplete pending line at
 * [maxPendingChars], and retains at most [maxLines] completed lines.
 */
class UsbSerialLineBuffer(
    private val maxLines: Int = DEFAULT_MAX_LINES,
    private val maxPendingChars: Int = DEFAULT_MAX_PENDING_CHARS,
) {
    companion object {
        const val DEFAULT_MAX_LINES = 200
        const val DEFAULT_MAX_PENDING_CHARS = 4096
    }

    init {
        require(maxLines > 0) { "maxLines must be positive" }
        require(maxPendingChars > 0) { "maxPendingChars must be positive" }
    }

    private val completedLines = ArrayDeque<String>()
    private val pending = StringBuilder()

    /**
     * Appends [chunk] to the buffer and returns the newly completed lines
     * produced by this chunk.
     */
    @Synchronized
    fun append(chunk: String): List<String> {
        if (chunk.isEmpty()) return emptyList()
        val emitted = mutableListOf<String>()
        for (ch in chunk) {
            when {
                ch == '\r' -> {
                    // Ignore CR so both \r\n and chunk-split \r + \n collapse cleanly.
                }
                ch == '\n' -> {
                    emitted += flushPendingLineLocked()
                }
                ch == '\t' || (ch.code >= 0x20 && ch.code != 0x7F && ch.code !in 0x80..0x9F) -> {
                    pending.append(ch)
                    if (pending.length >= maxPendingChars) {
                        emitted += flushPendingLineLocked()
                    }
                }
                else -> {
                    // Drop non-printable C0/C1/DEL control characters.
                }
            }
        }
        return emitted
    }

    /**
     * Decodes [length] bytes of [bytes] as UTF-8 and appends them to the buffer.
     */
    fun appendBytes(bytes: ByteArray, length: Int = bytes.size): List<String> {
        if (length <= 0 || bytes.isEmpty()) return emptyList()
        val safeLen = length.coerceAtMost(bytes.size)
        return append(String(bytes, 0, safeLen, StandardCharsets.UTF_8))
    }

    @Synchronized
    fun lines(): List<String> = completedLines.toList()

    @Synchronized
    fun pendingLine(): String = pending.toString()

    @Synchronized
    fun allText(): String = buildString {
        completedLines.forEachIndexed { index, line ->
            if (index > 0) append('\n')
            append(line)
        }
        if (pending.isNotEmpty()) {
            if (completedLines.isNotEmpty()) append('\n')
            append(pending)
        }
    }

    @Synchronized
    fun clear() {
        completedLines.clear()
        pending.setLength(0)
    }

    private fun flushPendingLineLocked(): String {
        val line = pending.toString()
        pending.setLength(0)
        if (completedLines.size >= maxLines) {
            completedLines.removeFirst()
        }
        completedLines.addLast(line)
        return line
    }
}

/**
 * Android USB OTG bulk serial session wrapping [UsbDeviceConnection] and
 * discovered bulk IN/OUT endpoints (`USB_CLASS_CDC_DATA` or vendor UARTs).
 */
class UsbSerialSession private constructor(
    private val connection: UsbDeviceConnection,
    private val dataInterface: UsbInterface,
    private val controlInterface: UsbInterface?,
    private val inEndpoint: UsbEndpoint,
    private val outEndpoint: UsbEndpoint,
    val baudRate: Int,
) : Closeable {

    @Volatile
    private var closed = false

    fun read(buffer: ByteArray, timeoutMs: Int = DEFAULT_IO_TIMEOUT_MS): Int {
        if (closed || buffer.isEmpty()) return -1
        val count = buffer.size.coerceAtMost(MAX_TRANSFER_BYTES)
        return connection.bulkTransfer(inEndpoint, buffer, count, timeoutMs)
    }

    fun readAvailable(maxBytes: Int = 512, timeoutMs: Int = 100): ByteArray {
        if (closed || maxBytes <= 0) return ByteArray(0)
        val buf = ByteArray(maxBytes.coerceAtMost(MAX_TRANSFER_BYTES))
        val read = read(buf, timeoutMs)
        return if (read > 0) buf.copyOf(read) else ByteArray(0)
    }

    fun write(data: ByteArray, timeoutMs: Int = DEFAULT_IO_TIMEOUT_MS): Int {
        if (closed) return -1
        if (data.isEmpty()) return 0
        var offset = 0
        while (offset < data.size) {
            val chunkLen = (data.size - offset).coerceAtMost(MAX_TRANSFER_BYTES)
            val written = connection.bulkTransfer(outEndpoint, data, offset, chunkLen, timeoutMs)
            if (written < 0) {
                return if (offset > 0) offset else written
            }
            offset += written
            if (written == 0) break
        }
        return offset
    }

    fun writeLine(
        line: String,
        lineEnding: String = "\r\n",
        timeoutMs: Int = DEFAULT_IO_TIMEOUT_MS,
    ): Int {
        val bytes = (line + lineEnding).toByteArray(StandardCharsets.UTF_8)
        return write(bytes, timeoutMs)
    }

    override fun close() {
        if (closed) return
        closed = true
        runCatching { connection.releaseInterface(dataInterface) }
        controlInterface?.let { ctrl ->
            if (ctrl.id != dataInterface.id) {
                runCatching { connection.releaseInterface(ctrl) }
            }
        }
        runCatching { connection.close() }
    }

    companion object {
        const val DEFAULT_BAUD_RATE = 115_200
        const val DEFAULT_IO_TIMEOUT_MS = 250
        const val MAX_TRANSFER_BYTES = 4096

        private const val CDC_SET_LINE_CODING = 0x20
        private const val CDC_SET_CONTROL_LINE_STATE = 0x22
        private const val USB_RT_CDC_ACM = 0x21

        fun open(
            usbManager: UsbManager,
            device: UsbDevice,
            baudRate: Int = DEFAULT_BAUD_RATE,
        ): Result<UsbSerialSession> {
            val connection = usbManager.openDevice(device)
                ?: return Result.failure(
                    IllegalStateException("Unable to open USB device ${device.deviceName}"),
                )
            return openWithConnection(connection, device, baudRate)
        }

        internal fun openWithConnection(
            connection: UsbDeviceConnection,
            device: UsbDevice,
            baudRate: Int = DEFAULT_BAUD_RATE,
        ): Result<UsbSerialSession> {
            val endpoints = discoverBulkSerialEndpoints(device)
            if (endpoints == null) {
                runCatching { connection.close() }
                return Result.failure(
                    IllegalStateException("No bulk IN/OUT serial endpoints found on ${device.deviceName}"),
                )
            }
            val (dataIface, inEp, outEp, commIface) = endpoints
            if (!connection.claimInterface(dataIface, true)) {
                runCatching { connection.close() }
                return Result.failure(
                    IllegalStateException("Failed to claim USB serial interface ${dataIface.id}"),
                )
            }
            if (commIface != null && commIface.id != dataIface.id) {
                connection.claimInterface(commIface, true)
            }

            // Best-effort CDC-ACM line coding and DTR/RTS assertion.
            val targetIfaceId = commIface?.id ?: dataIface.id
            val lineCoding = cdcSetLineCodingPayload(baudRate)
            runCatching {
                connection.controlTransfer(
                    USB_RT_CDC_ACM,
                    CDC_SET_LINE_CODING,
                    0,
                    targetIfaceId,
                    lineCoding,
                    lineCoding.size,
                    DEFAULT_IO_TIMEOUT_MS,
                )
                connection.controlTransfer(
                    USB_RT_CDC_ACM,
                    CDC_SET_CONTROL_LINE_STATE,
                    0x03,
                    targetIfaceId,
                    null,
                    0,
                    DEFAULT_IO_TIMEOUT_MS,
                )
            }

            return Result.success(
                UsbSerialSession(
                    connection = connection,
                    dataInterface = dataIface,
                    controlInterface = commIface,
                    inEndpoint = inEp,
                    outEndpoint = outEp,
                    baudRate = baudRate,
                ),
            )
        }

        private data class DiscoveredSerialEndpoints(
            val dataInterface: UsbInterface,
            val inEndpoint: UsbEndpoint,
            val outEndpoint: UsbEndpoint,
            val controlInterface: UsbInterface?,
        )

        private fun discoverBulkSerialEndpoints(device: UsbDevice): DiscoveredSerialEndpoints? {
            var controlIface: UsbInterface? = null
            val candidates = mutableListOf<DiscoveredSerialEndpoints>()

            for (i in 0 until device.interfaceCount) {
                val iface = device.getInterface(i)
                if (iface.interfaceClass == UsbConstants.USB_CLASS_COMM && controlIface == null) {
                    controlIface = iface
                }
                var bulkIn: UsbEndpoint? = null
                var bulkOut: UsbEndpoint? = null
                for (j in 0 until iface.endpointCount) {
                    val ep = iface.getEndpoint(j)
                    if (ep.type == UsbConstants.USB_ENDPOINT_XFER_BULK) {
                        if (ep.direction == UsbConstants.USB_DIR_IN && bulkIn == null) {
                            bulkIn = ep
                        } else if (ep.direction == UsbConstants.USB_DIR_OUT && bulkOut == null) {
                            bulkOut = ep
                        }
                    }
                }
                if (bulkIn != null && bulkOut != null) {
                    candidates += DiscoveredSerialEndpoints(
                        dataInterface = iface,
                        inEndpoint = bulkIn,
                        outEndpoint = bulkOut,
                        controlInterface = null,
                    )
                }
            }

            val selected = candidates.firstOrNull {
                it.dataInterface.interfaceClass == UsbConstants.USB_CLASS_CDC_DATA
            } ?: candidates.firstOrNull {
                it.dataInterface.interfaceClass == UsbConstants.USB_CLASS_VENDOR_SPEC
            } ?: candidates.firstOrNull()

            return selected?.copy(controlInterface = controlIface)
        }
    }
}
