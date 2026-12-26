package labs.ozma.libraryfixture

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.media.MediaDataSource
import android.media.MediaPlayer
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Surface
import android.view.TextureView
import android.view.WindowManager
import java.io.IOException
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit

private class FixtureSource(val store: RangeBytes) : MediaDataSource() {
    override fun getSize() = store.size()
    override fun readAt(position: Long, buffer: ByteArray, offset: Int, size: Int) =
        store.read(position, buffer, offset, size)
    override fun close() = store.close()
}

/** Direct boundary probes never contribute to the player's callback statistics. */
private fun probe(bytes: ByteArray) {
    val source = FixtureSource(RangeBytes(bytes))
    val target = ByteArray(16) { 42 }
    val end = source.size
    source.use {
        check(it.readAt(end - 3, target, 4, 10) == 3)
        check(target.copyOfRange(4, 7).contentEquals(bytes.takeLast(3).toByteArray()))
        check(target.indices.all { n -> n in 4..6 || target[n] == 42.toByte() })
        check(it.readAt(end, target, 0, 1) == -1 && it.readAt(Long.MAX_VALUE, target, 0, 1) == -1)
        check(it.readAt(end, target, target.size, 0) == 0)
        check(it.readAt(0, target, 0, 8) == 8 && target.copyOf(8).contentEquals(bytes.copyOf(8)))
    }
    source.close()
    try {
        source.readAt(0, target, 0, 1)
        error("Closed source accepted a read")
    } catch (_: IOException) { /* expected */ }
}

class RangePlaybackActivity : Activity() {
    private lateinit var texture: TextureView
    private var surface: Surface? = null
    private var player: MediaPlayer? = null
    private var prepared = false
    private var failure: String? = null
    private var seeks = 0
    private var updates = 0

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        texture = TextureView(this)
        texture.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(t: android.graphics.SurfaceTexture, w: Int, h: Int) {
                if (surface == null) surface = Surface(t) else failure = "Surface replaced"
            }
            override fun onSurfaceTextureUpdated(t: android.graphics.SurfaceTexture) { updates++ }
            override fun onSurfaceTextureSizeChanged(t: android.graphics.SurfaceTexture, w: Int, h: Int) = Unit
            override fun onSurfaceTextureDestroyed(t: android.graphics.SurfaceTexture): Boolean {
                failure = "Surface lost"
                release()
                return true
            }
        }
        setContentView(texture)
    }

    internal fun ready() = texture.isAvailable && hasWindowFocus() && surface?.isValid == true
    internal fun healthy() { check(failure == null && !isDestroyed) { failure ?: "Destroyed" } }

    internal fun prepare(source: MediaDataSource) {
        val p = MediaPlayer()
        player = p
        p.setSurface(checkNotNull(surface))
        p.setVolume(0f, 0f)
        p.setOnErrorListener { _, what, extra -> failure = "Player error $what/$extra"; true }
        p.setOnCompletionListener { failure = "Unexpected end of media" }
        p.setOnPreparedListener { prepared = true }
        p.setOnSeekCompleteListener { seeks++ }
        p.setDataSource(source)
        p.prepareAsync()
    }

    internal fun duration(): Int? = if (prepared) checkNotNull(player).duration else null
    internal fun play() = checkNotNull(player).start()
    internal fun pause() = checkNotNull(player).pause()
    internal fun paused() = !checkNotNull(player).isPlaying
    internal fun seek(ms: Int, ordinal: Int) {
        check(paused() && seeks == ordinal - 1)
        checkNotNull(player).seekTo(ms.toLong(), MediaPlayer.SEEK_CLOSEST_SYNC)
    }
    internal fun seekResult(ordinal: Int): Int? {
        if (seeks < ordinal) return null
        check(seeks == ordinal && paused())
        return checkNotNull(player).currentPosition
    }

    internal fun sample(range: IntRange, matches: (FrameSample) -> Boolean): FrameSample? {
        val p = checkNotNull(player)
        val ms = p.currentPosition
        check(ms <= range.last) { "Missed $range at $ms updates=$updates" }
        if (ms < range.first || !p.isPlaying || !ready() || updates < 2) return null
        check(p.videoWidth == 640 && p.videoHeight == 360)
        val bitmap = texture.getBitmap(32, 18) ?: return null
        try {
            var r = 0
            var g = 0
            var b = 0
            for (y in 7..10) for (x in 12..19) {
                val pixel = bitmap.getPixel(x, y)
                r += pixel ushr 16 and 255
                g += pixel ushr 8 and 255
                b += pixel and 255
            }
            return FrameSample(ms, updates, r / 32, g / 32, b / 32).takeIf(matches)
        } finally { bitmap.recycle() }
    }

    internal fun stopPlayback() {
        healthy()
        val p = checkNotNull(player)
        check(p.isPlaying && seeks == 3)
        p.stop()
        check(!p.isPlaying)
    }

    internal fun release() {
        val p = player
        val s = surface
        player = null
        surface = null
        try { p?.release() } finally { s?.release() }
    }

    override fun onDestroy() {
        try { release() } finally { super.onDestroy() }
    }
}

class RangeInstrumentation : Instrumentation() {
    private var account = false
    private val ui = Handler(Looper.getMainLooper())
    private fun <T> main(block: () -> T): T {
        val task = FutureTask(block)
        check(ui.post(task))
        return task.get(5, TimeUnit.SECONDS)
    }

    private fun <T : Any> await(stage: String, read: () -> T?): T {
        val deadline = SystemClock.elapsedRealtime() + 10000
        while (SystemClock.elapsedRealtime() < deadline) {
            main(read)?.let { return it }
            SystemClock.sleep(40)
        }
        error("Timeout: $stage")
    }

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        account = arguments?.getString("rangeAccounting") == "1"
        start()
    }

    override fun onStart() {
        val result = Bundle()
        var source: FixtureSource? = null
        try {
            val bytes = targetContext.assets.openFd("ozma-timing.mp4").use { asset ->
                check(asset.length in 8L..MAX_ASSET.toLong())
                val data = ByteArray(asset.length.toInt())
                asset.createInputStream().use { java.io.DataInputStream(it).readFully(data) }
                data
            }
            probe(bytes)
            val rejected = rejectBrokenSource(bytes)
            val good = FixtureSource(RangeBytes(bytes, account = account))
            source = good
            val journey = good.use {
                val intent = Intent(targetContext, RangePlaybackActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                val activity = startActivitySync(intent) as RangePlaybackActivity
                try { exercise(activity, good).report() } finally {
                    main { try { activity.release() } finally { activity.finish() } }
                }
            }
            result.putString("evidence", "$journey;${good.store.verifiedReport()};probe=ok;reject=$rejected;stop=ok;close=ok")
            result.putString("range", "passed")
            if (account) {
                // Optional telemetry must never decide the playback outcome.
                val metrics = try { good.store.accountingReport() } catch (_: Exception) { null }
                result.putString("accounting", metrics ?: "unavailable")
            }
        } catch (e: Exception) {
            result.putString("range", "failed")
            result.putString("failure", "${source?.store?.summary().orEmpty()} ${e.stackTraceToString()}".take(3000))
            finish(Activity.RESULT_CANCELED, result)
            return
        }
        finish(Activity.RESULT_OK, result)
    }

    /** An unrelated platform error is insufficient: an injected read must actually have occurred. */
    private fun rejectBrokenSource(bytes: ByteArray): String {
        val broken = FixtureSource(RangeBytes(bytes, failReads = true))
        return broken.use {
            val p = main { MediaPlayer() }
            var outcome: String? = null
            try {
                main {
                    p.setOnPreparedListener { outcome = "prepared" }
                    p.setOnErrorListener { _, _, _ -> outcome = "error"; true }
                    try {
                        p.setDataSource(broken)
                        p.prepareAsync()
                    } catch (_: IOException) { outcome = "io" }
                }
                val status = await("injected read rejection") { outcome }
                val injected = broken.store.injectedReads()
                check(status != "prepared" && injected in 1..MAX_CALLS) {
                    "Unexpected failure probe status=$status injected=$injected ${broken.store.summary()}"
                }
                "$status,$injected"
            } finally { main { p.release() } }
        }
    }

    private fun exercise(a: RangePlaybackActivity, source: MediaDataSource): RangeJourney {
        fun frame(range: IntRange, matches: (FrameSample) -> Boolean) = await("frame $range") {
            a.healthy(); a.sample(range, matches)
        }
        fun seek(target: Int, ordinal: Int): Int {
            main { a.healthy(); a.pause() }
            await("pause $ordinal") { a.healthy(); true.takeIf { a.paused() } }
            main { a.seek(target, ordinal) }
            val position = await("seek $ordinal") { a.healthy(); a.seekResult(ordinal) }
            check(position in target - 250..target + 250) { "Seek target=$target actual=$position" }
            main { a.play() }
            return position
        }
        await("surface") { a.healthy(); true.takeIf { a.ready() } }
        main { a.prepare(source) }
        val duration = await("prepare") { a.healthy(); a.duration() }
        main { a.play() }
        val red = frame(500..3500, FrameSample::red)
        val forward = seek(6000, 1)
        val green = frame(maxOf(6200, forward + 150)..7700, FrameSample::green)
        val backward = seek(2000, 2)
        val returned = frame(maxOf(2200, backward + 150)..3500, FrameSample::red)
        val last = seek(9000, 3)
        val blue = frame(maxOf(9200, last + 150)..11500, FrameSample::blue)
        main { a.stopPlayback() }
        return RangeJourney(duration, red, forward, green, backward, returned, last, blue)
    }
}
