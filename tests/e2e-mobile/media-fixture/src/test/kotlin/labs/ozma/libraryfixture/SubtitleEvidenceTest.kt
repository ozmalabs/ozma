package labs.ozma.libraryfixture

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class SubtitleEvidenceTest {
    private val first = CaptionShot(1400, 240, 60, 'R')
    private val second = CaptionShot(4500, 660, 170, 'G')
    private val clear = CaptionShot(4800, 0, 0, 'G')
    private val off = CaptionShot(9300, 0, 0, 'B')

    @Test fun generatesThreeUtf8Cues() {
        assertEquals("1\n00:00:01,000 --> 00:00:03,500\nCafé\n\n" +
            "2\n00:00:04,000 --> 00:00:07,500\nDéjà vu — été\n\n" +
            "3\n00:00:08,000 --> 00:00:11,500\nAprès\n\n",
            SubtitleCues.utf8().toString(Charsets.UTF_8))
    }

    @Test fun checksCallbackOrderUnicodeAndDeselection() {
        val events = CaptionEvents()
        assertThrows(IllegalStateException::class.java) { events.receive("Cafe") }
        assertThrows(IllegalStateException::class.java) { events.receive(SubtitleCues.SECOND) }
        events.receive("Café\n")
        assertEquals("Café", events.text)
        assertThrows(IllegalStateException::class.java) { events.disable() }
        events.receive(null)
        events.receive("Déjà vu — été\r\n")
        events.disable()
        assertEquals("", events.text)
        events.receive(null)
        assertThrows(IllegalStateException::class.java) { events.receive("Après") }
    }

    @Test fun separatesVideoFromCaptionAndRejectsResidualInk() {
        val pixels = IntArray(320) { if (it < 80) 0xffee1100.toInt() else 0xff000000.toInt() }
        assertEquals(CaptionShot(1400, 0, 0, 'R'), CaptionShot.measure(1400, pixels, 80))
        pixels[90] = 0xff444444.toInt()
        assertEquals(-1, CaptionShot.measure(1400, pixels, 80).span)
        pixels.fill(-1, 90, 150)
        assertEquals(CaptionShot(1400, 60, 60, 'R'), CaptionShot.measure(1400, pixels, 80))
        pixels[90] = 0
        assertThrows(IllegalStateException::class.java) { CaptionShot.measure(1400, pixels, 80) }
    }

    @Test fun verifiesOutputFormat() {
        assertEquals("track=2;first=1400,240,60,R;second=4500,660,170,G;" +
            "clear=4800,0,0,G;disabled=9300,0,0,B", subtitleReport(2, first, second, clear, off))
    }

    @Test fun rejectsUnrelatedInkMissingGlyphsAndSolidBlocks() {
        fun marks(offset: Int, count: Int) = IntArray(100 * 32) {
            if (it / 100 in 8..22 && it % 100 - offset in 0 until count * 10 &&
                (it % 100 - offset) % 10 < 3) -1 else 0
        }
        val expected = marks(10, 6)
        verifyGlyphs(marks(11, 6), expected, 100)
        for (wrong in listOf(marks(10, 3), marks(10, 8), marks(15, 6), IntArray(3200) { -1 })) {
            assertThrows(IllegalStateException::class.java) { verifyGlyphs(wrong, expected, 100) }
        }
    }

    @Test fun rejectsMissingStaleLateOrUnclearedCaptions() {
        fun reject(a: CaptionShot = first, b: CaptionShot = second, c: CaptionShot = clear,
                   d: CaptionShot = off, track: Int = 2) {
            assertThrows(IllegalStateException::class.java) { subtitleReport(track, a, b, c, d) }
        }
        reject(track = -1)
        reject(a = first.copy(white = 0))
        reject(a = first.copy(ms = 4000))
        reject(b = second.copy(span = first.span))
        reject(b = second.copy(video = 'R'))
        reject(c = clear.copy(ms = 7600))
        reject(c = clear.copy(span = -1))
        reject(c = clear.copy(white = 1))
        reject(d = off.copy(ms = 7900))
        reject(d = off.copy(video = '?'))
        reject(d = off.copy(white = 60, span = 40))
    }
}
