package labs.ozma.libraryfixture

import android.app.Activity
import android.app.Instrumentation
import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.MediaPlayer
import android.media.MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_AUDIO
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit

/** Self-targeted, muted track selection test using only the packaged ozma-audio.mp4. */
class AudioInstrumentation : Instrumentation() {
    private lateinit var handler: Handler
    // Access all player state, including listener flags, on one looper.
    private var player: MediaPlayer? = null
    private var failure: String? = null
    private var prepared = false
    private var seekComplete = false

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        start()
    }

    override fun onStart() {
        val result = Bundle()
        try {
            val thread = HandlerThread("synthetic-audio")
            thread.start()
            val evidence = try {
                handler = Handler(thread.looper)
                try {
                    exercise().verifiedReport()
                } finally {
                    onPlayerThread {
                        player?.release()
                        player = null
                        check(failure == null) { failure.orEmpty() }
                    }
                }
            } finally {
                thread.quitSafely()
                thread.join(3000)
                check(!thread.isAlive) { "Player thread failed to shut down" }
            }
            result.putString("evidence", "$evidence;stop=ok;release=ok")
            result.putString("audio", "passed")
        } catch (error: Throwable) {
            result.putString("audio", "failed")
            result.putString("failure", error.stackTraceToString().take(3000))
            finish(Activity.RESULT_CANCELED, result)
            return
        }
        finish(Activity.RESULT_OK, result)
    }

    private fun <T> onPlayerThread(block: () -> T): T {
        val task = FutureTask(block)
        check(handler.post(task))
        return task.get(5, TimeUnit.SECONDS)
    }

    private fun <T> withPlayer(block: MediaPlayer.() -> T): T = onPlayerThread {
        check(failure == null) { failure.orEmpty() }
        checkNotNull(player).block()
    }

    private fun <T : Any> await(stage: String, observe: MediaPlayer.() -> T?): T {
        val deadline = SystemClock.elapsedRealtime() + 6000
        while (SystemClock.elapsedRealtime() < deadline) {
            withPlayer(observe)?.let { return it }
            SystemClock.sleep(40)
        }
        error("Timeout: $stage")
    }

    private fun prepare() {
        val p = MediaPlayer()
        player = p
        p.setVolume(0f, 0f)
        p.setOnErrorListener { _, what, extra -> failure = "Player error $what/$extra"; true }
        p.setOnCompletionListener { failure = "Unexpected end of asset" }
        p.setOnPreparedListener { prepared = true }
        p.setOnSeekCompleteListener { seekComplete = true }
        targetContext.assets.openFd("ozma-audio.mp4").use { asset ->
            val extractor = MediaExtractor()
            try {
                extractor.setDataSource(asset.fileDescriptor, asset.startOffset, asset.length)
                val audio = (0 until extractor.trackCount).map(extractor::getTrackFormat)
                    .filter { it.getString(MediaFormat.KEY_MIME)?.startsWith("audio/") == true }
                check(audio.size == 2 && audio.all {
                    it.getString(MediaFormat.KEY_MIME) == MediaFormat.MIMETYPE_AUDIO_AAC &&
                        it.getInteger(MediaFormat.KEY_CHANNEL_COUNT) == 1
                }) { "Expected two mono AAC tracks" }
            } finally {
                extractor.release()
            }
            p.setDataSource(asset.fileDescriptor, asset.startOffset, asset.length)
        }
        p.prepareAsync()
    }

    private fun advance(stage: String, expected: Int, switch: Boolean = false): AudioProgress {
        if (switch) withPlayer { selectTrack(expected) }
        val start = await("$stage selection") {
            if (!isPlaying || getSelectedTrack(MEDIA_TRACK_TYPE_AUDIO) != expected) null else currentPosition
        }
        return await("$stage clock") {
            val selected = getSelectedTrack(MEDIA_TRACK_TYPE_AUDIO)
            check(selected == expected && isPlaying) { "$stage selection lost" }
            val end = currentPosition
            if (end - start >= 300) AudioProgress(selected, start, end) else null
        }
    }

    private fun exercise(): AudioEvidence {
        onPlayerThread { prepare() }
        val duration = await("prepare") { if (prepared) duration else null }
        val tracks = withPlayer {
            AudioTracks.from(trackInfo.mapIndexedNotNull { index, info ->
                if (info.trackType == MEDIA_TRACK_TYPE_AUDIO) index to info.language else null
            })
        }
        withPlayer { start() }
        // Observe the actual default before any explicit selection.
        val initial = advance("default", tracks.english)
        val switched = advance("French", tracks.french, switch = true)
        withPlayer { pause() }
        await("pause") { if (isPlaying) null else true }
        withPlayer { seekTo(6000L, MediaPlayer.SEEK_CLOSEST_SYNC) }
        await("seek complete") {
            if (!seekComplete) return@await null
            check(!isPlaying && currentPosition in 5750..6250) { "Seek missed target" }
            check(getSelectedTrack(MEDIA_TRACK_TYPE_AUDIO) == tracks.french) { "French lost across seek" }
            true
        }
        withPlayer { start() }
        val afterSeek = advance("French after seek", tracks.french)
        val restored = advance("English restored", tracks.english, switch = true)
        withPlayer { stop(); check(!isPlaying) { "Still playing after stop" } }
        return AudioEvidence(tracks, duration, initial, switched, afterSeek, restored)
    }
}
