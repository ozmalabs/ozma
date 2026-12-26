package labs.ozma.libraryfixture

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.graphics.SurfaceTexture
import android.media.MediaPlayer
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Surface
import android.view.TextureView
import android.view.WindowManager
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit

/** A separate opaque window drives real pause/stop callbacks without leaving the test package. */
class LifecycleCoverActivity : Activity()

class LifecyclePlaybackActivity : Activity(), TextureView.SurfaceTextureListener {
    private lateinit var view: TextureView
    private var surface: Surface? = null
    private var player: MediaPlayer? = null
    private var prepared = false
    private var seeking = false
    private var foreground = false
    private var error: String? = null
    private var updates = 0
    internal var pauses = 0
        private set
    internal var stops = 0
        private set
    internal var pausedAt: Int? = null
        private set
    internal var saved: Int? = null
        private set
    internal var restored: Int? = null
        private set
    internal var seekResult: Int? = null
        private set
    internal var released = false
        private set

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        restored = state?.getInt("positionMs", -1)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        view = TextureView(this)
        view.surfaceTextureListener = this
        setContentView(view)
    }

    private fun guarded(block: () -> Unit) {
        try {
            block()
        } catch (e: Exception) {
            error = e.toString()
        }
    }

    internal fun healthy() = check(error == null) { error.orEmpty() }

    override fun onSurfaceTextureAvailable(texture: SurfaceTexture, width: Int, height: Int) = guarded {
        if (released) return@guarded
        check(surface == null)
        val output = Surface(texture)
        surface = output
        val existing = player
        if (existing != null) {
            existing.setSurface(output)
            startIfReady()
            return@guarded
        }
        val p = MediaPlayer()
        player = p
        p.setSurface(output)
        p.setVolume(0f, 0f)
        p.setOnErrorListener { _, what, extra -> error = "Player error $what/$extra"; true }
        p.setOnCompletionListener { error = "Unexpected end of video" }
        p.setOnPreparedListener {
            guarded {
                check(p.duration in 11800..12200)
                prepared = true
                val position = restored
                if (position != null) {
                    check(position in 500..3950) { "Missing or invalid position: $position" }
                    seeking = true
                    p.seekTo(position.toLong(), MediaPlayer.SEEK_CLOSEST)
                } else startIfReady()
            }
        }
        p.setOnSeekCompleteListener {
            guarded {
                check(seeking && !p.isPlaying)
                seekResult = p.currentPosition
                updates = 0 // Count only updates delivered after the replacement seek.
                seeking = false
                startIfReady()
            }
        }
        assets.openFd("ozma-timing.mp4").use { p.setDataSource(it.fileDescriptor, it.startOffset, it.length) }
        p.prepareAsync()
    }

    private fun startIfReady() {
        if (foreground && prepared && !seeking && surface?.isValid == true) checkNotNull(player).start()
    }

    override fun onResume() {
        super.onResume()
        foreground = true
        saved = null // A prior save while covered cannot satisfy the recreation check.
        guarded { startIfReady() }
    }

    override fun onPause() {
        foreground = false
        guarded {
            val p = player
            if (prepared && p != null && p.isPlaying) {
                p.pause()
                pausedAt = p.currentPosition
                pauses++
            }
        }
        super.onPause()
    }

    override fun onStop() {
        stops++
        super.onStop()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        guarded {
            val position = checkNotNull(pausedAt)
            saved = position
            outState.putInt("positionMs", position)
        }
    }

    override fun onSurfaceTextureUpdated(texture: SurfaceTexture) { updates++ }
    override fun onSurfaceTextureSizeChanged(texture: SurfaceTexture, width: Int, height: Int) = Unit
    override fun onSurfaceTextureDestroyed(texture: SurfaceTexture): Boolean {
        guarded { player?.setSurface(null) }
        surface?.release()
        surface = null
        return true
    }

    internal fun backgroundPosition(): Int {
        healthy()
        val p = checkNotNull(player)
        check(!foreground && !hasWindowFocus() && stops == 1 && pauses == 1 && !p.isPlaying) {
            "Expected stopped activity and paused player: pauses=$pauses stops=$stops"
        }
        return p.currentPosition
    }

    internal fun playingPosition(): Int? {
        healthy()
        val p = checkNotNull(player)
        return if (foreground && p.isPlaying) p.currentPosition else null
    }

    internal fun sample(range: IntRange, color: (FrameSample) -> Boolean): FrameSample? {
        healthy()
        val p = player ?: return null
        if (!foreground || !prepared || seeking || !hasWindowFocus() || !view.isAvailable || !p.isPlaying) return null
        val ms = p.currentPosition
        check(ms <= range.last) { "Missed frame window $range at $ms, updates=$updates" }
        if (ms < range.first || updates < 2) return null
        check(p.videoWidth == 640 && p.videoHeight == 360)
        val bitmap = view.getBitmap(32, 18) ?: return null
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
            return FrameSample(ms, updates, r / 32, g / 32, b / 32).takeIf(color)
        } finally {
            bitmap.recycle()
        }
    }

    internal fun stopPlayback() {
        healthy()
        val p = checkNotNull(player)
        check(p.isPlaying)
        p.stop()
        check(!p.isPlaying)
        prepared = false
    }

    internal fun releaseResources() {
        val p = player
        player = null
        prepared = false
        try { p?.release() } finally {
            surface?.release()
            surface = null
        }
        released = true
    }

    override fun onDestroy() {
        try { releaseResources() } finally { super.onDestroy() }
    }
}

class LifecycleInstrumentation : Instrumentation() {
    private val ui = Handler(Looper.getMainLooper())
    // References are used solely to observe instances. No position is injected into the replacement.
    private var playback: LifecyclePlaybackActivity? = null
    private var cover: LifecycleCoverActivity? = null

    override fun callActivityOnCreate(activity: Activity, icicle: Bundle?) {
        super.callActivityOnCreate(activity, icicle)
        if (activity is LifecyclePlaybackActivity) playback = activity
        if (activity is LifecycleCoverActivity) cover = activity
    }

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        start()
    }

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

    override fun onStart() {
        val result = Bundle()
        try {
            val report = try {
                exercise().report()
            } finally {
                main {
                    cover?.takeUnless { it.isDestroyed }?.finish()
                    playback?.let { try { it.releaseResources() } finally { it.finish() } }
                }
            }
            result.putString("lifecycle", "passed")
            result.putString("evidence", "$report;stop=ok;release=ok")
        } catch (e: Throwable) {
            result.putString("lifecycle", "failed")
            result.putString("failure", e.stackTraceToString().take(3000))
            finish(Activity.RESULT_CANCELED, result)
            return
        }
        finish(Activity.RESULT_OK, result)
    }

    private fun exercise(): LifecycleEvidence {
        val intent = Intent(targetContext, LifecyclePlaybackActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
        val old = startActivitySync(intent) as LifecyclePlaybackActivity
        val before = await("initial red") { old.sample(500..3500, FrameSample::red) }
        main {
            check(playback === old && old.restored == null && old.pauses == 0)
            old.startActivity(Intent(old, LifecycleCoverActivity::class.java))
        }
        val paused = await("opaque cover and onStop") {
            old.healthy()
            if (cover?.hasWindowFocus() != true || old.stops == 0) return@await null
            val initial = checkNotNull(old.pausedAt)
            val atStop = old.backgroundPosition()
            check(kotlin.math.abs(atStop.toLong() - initial) <= 120) { "Background drift paused=$initial stopped=$atStop" }
            initial
        }
        val start = SystemClock.elapsedRealtime()
        var held: Int
        do {
            SystemClock.sleep(50)
            held = main {
                check(cover?.hasWindowFocus() == true && playback === old)
                old.backgroundPosition()
            }
            check(kotlin.math.abs(held.toLong() - paused) <= 120) { "Background drift paused=$paused held=$held" }
        } while (SystemClock.elapsedRealtime() - start < 700)
        val elapsed = SystemClock.elapsedRealtime() - start
        main { checkNotNull(cover).finish() }
        val returned = await("return from cover") {
            old.sample((held + 150)..3500, FrameSample::red)?.takeIf { it.updates > before.updates }
        }
        main {
            check(old.saved == null && old.pauses == 1 && old.stops == 1)
            old.recreate()
        }
        val fresh = await("replacement activity") {
            old.healthy()
            playback?.takeIf { it !== old && old.isDestroyed && old.released }
        }
        val (saved, restored) = main {
            check(old.isChangingConfigurations && old.pauses == 2 && old.stops == 2)
            checkNotNull(old.saved) to checkNotNull(fresh.restored)
        }
        val seek = await("restore seek") { fresh.healthy(); fresh.seekResult }
        check(saved == restored && kotlin.math.abs(seek.toLong() - saved) <= 250) {
            "Position mismatch saved=$saved restored=$restored seek=$seek"
        }
        val playing = await("first playing position", fresh::playingPosition)
        val resumed = await("recreated red") { fresh.sample((maxOf(playing, seek) + 150)..3900, FrameSample::red) }
        val green = await("recreated green") { fresh.sample(6200..7700, FrameSample::green) }
        val blue = await("recreated blue") { fresh.sample(8300..11500, FrameSample::blue) }
        main { check(playback === fresh); fresh.stopPlayback() }
        return LifecycleEvidence(before, paused, held, elapsed, returned, saved, restored, seek, playing, resumed, green, blue)
    }
}
