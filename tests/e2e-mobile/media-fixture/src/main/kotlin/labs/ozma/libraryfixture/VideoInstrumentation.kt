package labs.ozma.libraryfixture

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.graphics.SurfaceTexture
import android.media.MediaExtractor
import android.media.MediaFormat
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

private const val ASSET = "ozma-timing.mp4"

/** Only the synthetic packaged asset, with a visible hardware-accelerated output. */
class VideoFixtureActivity : Activity(), TextureView.SurfaceTextureListener {
    private lateinit var texture: TextureView
    private var surface: Surface? = null
    private var player: MediaPlayer? = null
    private var failure: String? = null
    private var updates = 0
    private var prepared = false
    private var sought = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        texture = TextureView(this)
        texture.surfaceTextureListener = this
        setContentView(texture)
    }

    override fun onSurfaceTextureAvailable(source: SurfaceTexture, width: Int, height: Int) {
        if (surface != null) failure = "surface replaced"
        else surface = Surface(source)
    }

    override fun onSurfaceTextureUpdated(source: SurfaceTexture) { updates++ }
    override fun onSurfaceTextureSizeChanged(source: SurfaceTexture, width: Int, height: Int) = Unit
    override fun onSurfaceTextureDestroyed(source: SurfaceTexture): Boolean {
        failure = "surface lost"
        releaseResources()
        return true // TextureView releases its own SurfaceTexture.
    }

    internal fun healthy() { check(failure == null) { failure.orEmpty() } }
    internal fun ready() = surface?.isValid == true && texture.isAvailable && texture.isHardwareAccelerated

    internal fun prepare() {
        check(ready())
        val p = MediaPlayer()
        player = p
        p.setOnErrorListener { _, what, extra -> failure = "player error $what/$extra"; true }
        p.setOnCompletionListener { failure = "unexpected end before stop" }
        p.setOnPreparedListener { prepared = true }
        p.setOnSeekCompleteListener { sought = true }
        p.setVolume(0f, 0f)
        p.setSurface(requireNotNull(surface))
        assets.openFd(ASSET).use { fd ->
            val extractor = MediaExtractor()
            try {
                extractor.setDataSource(fd.fileDescriptor, fd.startOffset, fd.length)
                val video = (0 until extractor.trackCount).map(extractor::getTrackFormat)
                    .single { it.getString(MediaFormat.KEY_MIME)?.startsWith("video/") == true }
                check(video.getString(MediaFormat.KEY_MIME) == "video/avc") { "expected AVC" }
                check(video.getInteger(MediaFormat.KEY_WIDTH) == 640 &&
                    video.getInteger(MediaFormat.KEY_HEIGHT) == 360) { "unexpected video size" }
            } finally {
                extractor.release()
            }
            p.setDataSource(fd.fileDescriptor, fd.startOffset, fd.length)
        }
        p.prepareAsync()
    }

    internal fun preparedDuration(): Int? {
        if (!prepared) return null
        return checkNotNull(player).duration
    }

    internal fun play() = checkNotNull(player).start()
    internal fun pause() = checkNotNull(player).pause()
    internal fun pausedPosition(): Int? = checkNotNull(player).let { if (it.isPlaying) null else it.currentPosition }
    internal fun seek() = checkNotNull(player).seekTo(6000L, MediaPlayer.SEEK_CLOSEST_SYNC)
    internal fun seekPosition(): Int? = if (sought) pausedPosition() else null

    internal fun sample(window: IntRange): FrameSample? {
        val p = checkNotNull(player)
        val ms = p.currentPosition
        check(ms <= window.last) { "missed sample window $window at $ms" }
        if (ms < window.first || !p.isPlaying || updates < 2 || !ready()) return null
        check(p.videoWidth == 640 && p.videoHeight == 360) { "unexpected decoder dimensions" }
        val image = texture.getBitmap(32, 18) ?: return null
        try {
            var r = 0
            var g = 0
            var b = 0
            for (y in 7..10) for (x in 12..19) {
                val pixel = image.getPixel(x, y)
                r += (pixel ushr 16) and 255
                g += (pixel ushr 8) and 255
                b += pixel and 255
            }
            return FrameSample(ms, updates, r / 32, g / 32, b / 32)
        } finally {
            image.recycle()
        }
    }

    internal fun stopPlayback() {
        val p = checkNotNull(player)
        check(p.isPlaying) { "not playing before stop" }
        p.stop()
        check(!p.isPlaying) { "still playing after stop" }
    }

    internal fun releaseResources() {
        val p = player
        val s = surface
        player = null
        surface = null
        try { p?.release() } finally { s?.release() }
    }

    override fun onDestroy() {
        try { releaseResources() } finally { super.onDestroy() }
    }
}

/** Independent of the Compose library runner. Every MediaPlayer call runs on its creation looper. */
class VideoInstrumentation : Instrumentation() {
    private val ui = Handler(Looper.getMainLooper())

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        start()
    }

    private fun <T> main(block: () -> T): T {
        val task = FutureTask(block)
        check(ui.post(task))
        return task.get(5, TimeUnit.SECONDS)
    }

    override fun onStart() {
        val result = Bundle()
        try {
            val intent = Intent(targetContext, VideoFixtureActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
            val activity = startActivitySync(intent) as VideoFixtureActivity
            val report = try {
                exercise(activity).verifiedReport()
            } finally {
                main {
                    try { activity.releaseResources() } finally { activity.finish() }
                }
            }
            result.putString("evidence", "$report;stop=ok;release=ok")
            result.putString("video", "passed")
        } catch (failure: Throwable) {
            result.putString("video", "failed")
            result.putString("failure", failure.stackTraceToString().take(3000))
            finish(Activity.RESULT_CANCELED, result)
            return
        }
        finish(Activity.RESULT_OK, result)
    }

    private fun exercise(a: VideoFixtureActivity): TimingEvidence {
        fun <T : Any> await(stage: String, read: () -> T?): T {
            val deadline = SystemClock.elapsedRealtime() + 8000
            while (SystemClock.elapsedRealtime() < deadline) {
                main { a.healthy(); read() }?.let { return it }
                SystemClock.sleep(40)
            }
            error("timeout: $stage")
        }
        await("surface") { true.takeIf { a.ready() } }
        main { a.prepare() }
        val duration = await("prepare", a::preparedDuration)
        main { a.play() }
        val red = await("red") { a.sample(500..3500)?.takeIf { it.red() } }
        // A playing clock can lead the reported paused position. Confirm
        // another rendered frame and playback progress before pausing.
        await("red progress") {
            a.sample((red.ms + 150)..3900)?.takeIf { it.red() && it.updates > red.updates }
        }
        main { a.pause() }
        val paused = await("pause", a::pausedPosition)
        val start = SystemClock.elapsedRealtime()
        SystemClock.sleep(700)
        val held = main { a.healthy(); checkNotNull(a.pausedPosition()) }
        val elapsed = SystemClock.elapsedRealtime() - start
        main { a.seek() }
        val seek = await("seek", a::seekPosition)
        main { a.play() }
        val green = await("green") { a.sample(6200..7700)?.takeIf { it.green() && it.ms >= seek + 150 } }
        val blue = await("blue") { a.sample(8300..11500)?.takeIf { it.blue() } }
        main { a.healthy(); a.stopPlayback() }
        return TimingEvidence(duration, red, paused, held, elapsed, seek, green, blue)
    }
}
