package labs.ozma.android

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import labs.ozma.android.onboarding.QrImageAnalyzer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class QrImageAnalyzerTest {

    @Test
    fun decodeQrFromLumaDecodesOzmaEnrollUri() {
        val enrollUri = "ozma-enroll://v1/tok_abc123456789/ctrl.ozma.local:8443/deadbeef01234567"
        val width = 256
        val height = 256
        val matrix = QRCodeWriter().encode(enrollUri, BarcodeFormat.QR_CODE, width, height)
        val yBytes = ByteArray(width * height) { idx ->
            val x = idx % width
            val y = idx / width
            if (matrix.get(x, y)) 0x00.toByte() else 0xFF.toByte()
        }

        val decoded = QrImageAnalyzer.decodeQrFromLuma(yBytes, width, height)
        assertEquals(enrollUri, decoded)
    }

    @Test
    fun decodeQrFromLumaReturnsNullForBlankOrInvalidFrames() {
        val blank = ByteArray(64 * 64) { 0xFF.toByte() }
        assertNull(QrImageAnalyzer.decodeQrFromLuma(blank, 64, 64))
        assertNull(QrImageAnalyzer.decodeQrFromLuma(ByteArray(10), 64, 64))
        assertNull(QrImageAnalyzer.decodeQrFromLuma(blank, 0, 64))
    }
}
