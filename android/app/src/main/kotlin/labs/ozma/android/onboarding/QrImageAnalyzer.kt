package labs.ozma.android.onboarding

import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import com.google.zxing.BinaryBitmap
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader

/**
 * FOSS-compatible CameraX [ImageAnalysis.Analyzer] that decodes QR codes from
 * YUV plane-0 luma frames using ZXing (`com.google.zxing:core`).
 */
class QrImageAnalyzer(
    private val onQrDetected: (String) -> Unit,
) : ImageAnalysis.Analyzer {

    override fun analyze(imageProxy: ImageProxy) {
        try {
            val yBytes = extractLumaBytes(imageProxy) ?: return
            val decoded = decodeQrFromLuma(yBytes, imageProxy.width, imageProxy.height)
            if (!decoded.isNullOrBlank()) {
                onQrDetected(decoded)
            }
        } finally {
            imageProxy.close()
        }
    }

    private fun extractLumaBytes(imageProxy: ImageProxy): ByteArray? {
        val plane = imageProxy.planes.firstOrNull() ?: return null
        val width = imageProxy.width
        val height = imageProxy.height
        if (width <= 0 || height <= 0) return null

        val buffer = plane.buffer
        buffer.rewind()
        val rowStride = plane.rowStride
        val pixelStride = plane.pixelStride

        if (pixelStride == 1 && rowStride == width && buffer.remaining() >= width * height) {
            return ByteArray(width * height).also { buffer.get(it) }
        }

        val out = ByteArray(width * height)
        val rowBuffer = ByteArray(rowStride)
        for (row in 0 until height) {
            val toRead = minOf(rowStride, buffer.remaining())
            if (toRead <= 0) break
            buffer.get(rowBuffer, 0, toRead)
            if (pixelStride == 1) {
                System.arraycopy(rowBuffer, 0, out, row * width, minOf(width, toRead))
            } else {
                for (col in 0 until width) {
                    val idx = col * pixelStride
                    if (idx < toRead) {
                        out[row * width + col] = rowBuffer[idx]
                    }
                }
            }
        }
        return out
    }

    companion object {
        /**
         * Pure-JVM QR decoder operating on packed 8-bit luma (`Y`) bytes.
         */
        fun decodeQrFromLuma(yBytes: ByteArray, width: Int, height: Int): String? {
            if (width <= 0 || height <= 0 || yBytes.size < width * height) {
                return null
            }
            val source = PlanarYUVLuminanceSource(
                yBytes,
                width,
                height,
                0,
                0,
                width,
                height,
                false,
            )
            val bitmap = BinaryBitmap(HybridBinarizer(source))
            val reader = QRCodeReader()
            return try {
                reader.decode(bitmap).text
            } catch (_: ReaderException) {
                null
            } finally {
                reader.reset()
            }
        }
    }
}
