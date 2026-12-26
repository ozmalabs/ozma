package labs.ozma.libraryfixture

/** Mean RGB of the central patch in an actual TextureView readback. */
internal data class FrameSample(val ms: Int, val updates: Int, val r: Int, val g: Int, val b: Int) {
    fun red() = r >= 90 && r >= g + 60 && r >= b + 60
    fun green() = g >= 90 && g >= r + 60 && g >= b + 60
    fun blue() = b >= 90 && b >= r + 60 && b >= g + 60
    fun report() = "$ms,$updates,$r,$g,$b"
}

internal data class TimingEvidence(
    val durationMs: Int,
    val red: FrameSample,
    val pausedMs: Int,
    val heldMs: Int,
    val holdElapsedMs: Long,
    val seekMs: Int,
    val green: FrameSample,
    val blue: FrameSample,
) {
    fun verifiedReport(): String {
        check(durationMs in 11_800..12_200) { "unexpected duration" }
        check(red.ms in 500..3_500 && red.updates >= 2 && red.red()) { "missing red playback" }
        val deltaMs = heldMs.toLong() - pausedMs
        fun pauseFailure(reason: String) = "$reason: redMs=${red.ms} pausedMs=$pausedMs heldMs=$heldMs " +
            "elapsedMs=$holdElapsedMs deltaMs=$deltaMs"
        check(pausedMs >= red.ms) { pauseFailure("pause before red") }
        check(pausedMs <= 3_950) { pauseFailure("pause after window") }
        check(holdElapsedMs >= 600) { pauseFailure("pause hold too short") }
        check(kotlin.math.abs(deltaMs) <= 120) { pauseFailure("pause drift") }
        check(seekMs in 5_750..6_250) { "seek outside tolerance" }
        check(green.ms in 6_200..7_700 && green.ms >= seekMs + 150 && green.green() &&
            green.updates > red.updates) { "missing green after resume" }
        check(blue.ms in 8_300..11_500 && blue.blue() && blue.updates > green.updates) { "missing blue playback" }
        return "duration=$durationMs;red=${red.report()};pause=$pausedMs,$heldMs,$holdElapsedMs;" +
            "seek=$seekMs;green=${green.report()};blue=${blue.report()}"
    }
}
