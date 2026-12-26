package labs.ozma.libraryfixture

/** Indices in MediaPlayer.trackInfo, including any non-audio tracks before them. */
internal data class AudioTracks(val english: Int, val french: Int) {
    companion object {
        fun from(audio: List<Pair<Int, String>>): AudioTracks {
            check(audio.size == 2 && audio.map { it.first }.distinct().size == 2 && audio.all { it.first >= 0 }) {
                "Expected two distinct audio track indices"
            }
            fun index(language: String) = checkNotNull(audio.singleOrNull { it.second == language }) {
                "Missing or ambiguous $language audio track"
            }.first
            return AudioTracks(index("eng"), index("fra"))
        }
    }
}

internal data class AudioProgress(val selected: Int, val startMs: Int, val endMs: Int) {
    fun verify(expected: Int, duration: Int) {
        check(selected == expected) { "Unexpected audio selection" }
        check(startMs in 0 until duration && endMs in (startMs + 300) until duration) {
            "Media time did not advance while selected"
        }
    }

    fun report() = "$selected,$startMs,$endMs"
}

/** Selection and player-clock observations only. No PCM was sampled. */
internal data class AudioEvidence(
    val tracks: AudioTracks,
    val durationMs: Int,
    val initial: AudioProgress,
    val switched: AudioProgress,
    val afterSeek: AudioProgress,
    val restored: AudioProgress,
) {
    fun verifiedReport(): String {
        check(durationMs in 11_800..12_200) { "Unexpected duration" }
        initial.verify(tracks.english, durationMs)
        switched.verify(tracks.french, durationMs)
        afterSeek.verify(tracks.french, durationMs)
        restored.verify(tracks.english, durationMs)
        check(initial.endMs <= switched.startMs && switched.endMs < 5000) { "Invalid pre-seek timeline" }
        check(afterSeek.startMs in 5750..6250 && afterSeek.endMs <= restored.startMs) {
            "Invalid post-seek timeline"
        }
        return "duration=$durationMs;eng=${tracks.english};fra=${tracks.french};default=${initial.report()};" +
            "switch=${switched.report()};seek=${afterSeek.report()};back=${restored.report()}"
    }
}
