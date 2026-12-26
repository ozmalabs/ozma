package labs.ozma.libraryfixture

internal object SubtitleCues {
    const val FIRST = "Café"
    const val SECOND = "Déjà vu — été"
    const val DISABLED = "Après"

    fun utf8() = ("1\n00:00:01,000 --> 00:00:03,500\n$FIRST\n\n" +
        "2\n00:00:04,000 --> 00:00:07,500\n$SECOND\n\n" +
        "3\n00:00:08,000 --> 00:00:11,500\n$DISABLED\n\n").toByteArray(Charsets.UTF_8)
}

/** Accept only the two expected nonblank callbacks. A late callback after disable fails. */
internal class CaptionEvents {
    private val seen = mutableListOf<String>()
    var disabled = false
        private set
    var text = ""
        private set

    fun receive(raw: String?) {
        val cue = raw.orEmpty().trim()
        if (cue.isNotEmpty()) {
            check(!disabled) { "Caption callback after deselection" }
            val expected = listOf(SubtitleCues.FIRST, SubtitleCues.SECOND).getOrNull(seen.size)
            check(cue == expected) { "Unexpected UTF-8 cue at index ${seen.size}" }
            seen += cue
        }
        text = cue
    }

    fun disable() {
        check(!disabled && seen.size == 2 && text == SubtitleCues.SECOND)
        disabled = true
        text = ""
    }
}

/** Bidirectional coverage allows small differences between software and GPU rasterization. */
internal fun verifyGlyphs(actual: IntArray, reference: IntArray, width: Int) {
    require(width > 0 && actual.size == reference.size && actual.size % width == 0)
    val height = actual.size / width
    fun ink(pixel: Int) = minOf(pixel ushr 16 and 255, pixel ushr 8 and 255, pixel and 255) >= 160
    fun near(image: IntArray, x: Int, y: Int): Boolean {
        for (row in maxOf(0, y - 2)..minOf(height - 1, y + 2)) {
            for (col in maxOf(0, x - 2)..minOf(width - 1, x + 2)) {
                if (ink(image[row * width + col])) return true
            }
        }
        return false
    }
    fun coverage(from: IntArray, to: IntArray) {
        var count = 0
        var matches = 0
        for (i in from.indices) if (ink(from[i])) {
            count++
            if (near(to, i % width, i / width)) matches++
        }
        check(count >= 40 && matches * 10 >= count * 9) { "Glyph coverage $matches/$count" }
    }
    coverage(actual, reference)
    coverage(reference, actual)
}

/** The top row samples video, the remaining rows sample the opaque black caption strip. */
internal data class CaptionShot(val ms: Int, val white: Int, val span: Int, val video: Char) {
    companion object {
        fun measure(ms: Int, pixels: IntArray, width: Int): CaptionShot {
            require(width >= 16 && pixels.size >= width * 2 && pixels.size % width == 0)
            var white = 0
            var left = width
            var right = -1
            var nonBlack = 0
            var red = 0
            var green = 0
            var blue = 0
            for ((i, pixel) in pixels.withIndex()) {
                check(pixel ushr 24 == 255) { "Transparent window sample" }
                val r = pixel ushr 16 and 255
                val g = pixel ushr 8 and 255
                val b = pixel and 255
                if (i < width) {
                    if (r > 120 && r > g + 60 && r > b + 60) red++
                    if (g > 120 && g > r + 60 && g > b + 60) green++
                    if (b > 120 && b > r + 60 && b > g + 60) blue++
                } else {
                    if (maxOf(r, g, b) > 24) nonBlack++
                    if (minOf(r, g, b) >= 200) {
                        white++
                        left = minOf(left, i % width)
                        right = maxOf(right, i % width)
                    }
                }
            }
            val video = when {
                red > width * 3 / 4 -> 'R'
                green > width * 3 / 4 -> 'G'
                blue > width * 3 / 4 -> 'B'
                else -> '?'
            }
            val span = if (nonBlack == 0) 0 else if (white == 0) -1 else right - left + 1
            return CaptionShot(ms, white, span, video)
        }
    }

    fun report() = "$ms,$white,$span,$video"
}

internal fun subtitleReport(track: Int, first: CaptionShot, second: CaptionShot,
                            cleared: CaptionShot, suppressed: CaptionShot): String {
    check(track >= 0)
    check(first.ms in 1250..3250 && first.video == 'R' && first.white >= 40 && first.span >= 15) {
        "First caption missing: $first"
    }
    check(second.ms in 4350..5750 && second.video == 'G' && second.white >= 40 &&
        second.span > first.span * 3 / 2) { "Second caption did not replace first: $second" }
    check(cleared.ms in (second.ms + 200)..7250 && cleared.video == 'G' &&
        cleared.white == 0 && cleared.span == 0) { "Caption not cleared: $cleared" }
    check(suppressed.ms in 9000..11000 && suppressed.video == 'B' &&
        suppressed.white == 0 && suppressed.span == 0) { "Caption not suppressed: $suppressed" }
    return "track=$track;first=${first.report()};second=${second.report()};" +
        "clear=${cleared.report()};disabled=${suppressed.report()}"
}
