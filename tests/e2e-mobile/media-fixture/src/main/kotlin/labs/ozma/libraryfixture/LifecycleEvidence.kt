package labs.ozma.libraryfixture

import kotlin.math.abs

/** Update counts are local to an activity and restart on recreation. */
internal data class LifecycleEvidence(
    val before: FrameSample,
    val paused: Int,
    val held: Int,
    val elapsed: Long,
    val returned: FrameSample,
    val saved: Int,
    val restored: Int,
    val seek: Int,
    val playing: Int,
    val resumed: FrameSample,
    val green: FrameSample,
    val blue: FrameSample,
) {
    fun report(): String {
        check(before.ms in 500..3500 && before.updates >= 2 && before.red()) { "Initial frame $before" }
        check(paused in before.ms..3950 && elapsed >= 600 && abs(held.toLong() - paused) <= 120) {
            "Background pause before=${before.ms} paused=$paused held=$held elapsed=$elapsed"
        }
        check(returned.ms in (held + 150)..3500 && returned.red() && returned.updates > before.updates) {
            "No playback on return: held=$held returned=$returned"
        }
        check(saved in returned.ms..3950 && restored == saved && abs(seek.toLong() - saved) <= 250) {
            "Recreation returned=${returned.ms} saved=$saved restored=$restored seek=$seek"
        }
        check(abs(playing.toLong() - seek) <= 250 && abs(playing.toLong() - saved) <= 250) {
            "Playback restarted away from saved=$saved seek=$seek playing=$playing"
        }
        check(resumed.ms in (maxOf(playing, seek) + 150)..3900 && resumed.red() && resumed.updates >= 2) {
            "Missing fresh red frame after seek=$seek playing=$playing: $resumed"
        }
        check(green.ms in 6200..7700 && green.green() && green.updates > resumed.updates) { "Green: $green" }
        check(blue.ms in 8300..11500 && blue.blue() && blue.updates > green.updates) { "Blue: $blue" }
        return "before=${before.report()};pause=$paused,$held,$elapsed;return=${returned.report()};" +
            "restore=$saved,$restored,$seek,$playing;resumed=${resumed.report()};green=${green.report()};blue=${blue.report()}"
    }
}
