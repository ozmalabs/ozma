package labs.ozma.libraryfixture

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Rect
import android.media.MediaPlayer
import android.media.MediaPlayer.TrackInfo.MEDIA_TRACK_TYPE_TIMEDTEXT
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.TypedValue
import android.view.Gravity
import android.view.PixelCopy
import android.view.Surface
import android.view.TextureView
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import java.io.File
import java.util.concurrent.CompletableFuture
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit

/** No timer-driven captions: only MediaPlayer callbacks populate the visible TextView. */
class SubtitleFixtureActivity : Activity() {
    private lateinit var video: TextureView
    private lateinit var caption: TextView
    private val events = CaptionEvents()
    private var player: MediaPlayer? = null
    private var output: Surface? = null
    private var source: File? = null
    private var prepared = false
    private var metadata = false
    private var error: String? = null
    private var top: Boolean? = null

    override fun onTopResumedActivityChanged(isTopResumedActivity: Boolean) {
        super.onTopResumedActivityChanged(isTopResumedActivity)
        top = isTopResumedActivity
    }

    internal fun observeFocus(probe: FocusProbe, elapsed: Long) = probe.observe(this, video, caption, top, elapsed)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // KEEP_SCREEN_ON alone cannot wake a sleeping emulator display.
        if (android.os.Build.VERSION.SDK_INT >= 27) setTurnScreenOn(true)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        video = TextureView(this)
        caption = TextView(this).apply {
            gravity = Gravity.CENTER
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.BLACK)
            setTextSize(TypedValue.COMPLEX_UNIT_PX, 32f)
            setSingleLine()
        }
        setContentView(FrameLayout(this).apply {
            addView(video, FrameLayout.LayoutParams(-1, -1))
            addView(caption, FrameLayout.LayoutParams(-1, 80, Gravity.CENTER))
        })
    }

    internal fun healthy() {
        check(error == null) { error.orEmpty() }
        check(!isFinishing && !isDestroyed)
    }

    internal fun ready() = video.isAvailable && hasWindowFocus() && caption.width >= 320

    internal fun windowState() = "surface=${video.isAvailable} focus=${hasWindowFocus()} " +
        "width=${caption.width} display=${video.display?.state} shown=${caption.isShown}"

    internal fun prepare() {
        val surface = Surface(requireNotNull(video.surfaceTexture))
        output = surface
        val p = MediaPlayer()
        player = p
        p.setVolume(0f, 0f)
        p.setSurface(surface)
        p.setOnErrorListener { _, what, extra -> error = "Player error $what/$extra"; true }
        p.setOnCompletionListener { error = "Video ended before verification" }
        p.setOnPreparedListener { prepared = true }
        p.setOnInfoListener { _, what, _ ->
            when (what) {
                MediaPlayer.MEDIA_INFO_METADATA_UPDATE -> metadata = true
                MediaPlayer.MEDIA_INFO_UNSUPPORTED_SUBTITLE, MediaPlayer.MEDIA_INFO_SUBTITLE_TIMED_OUT ->
                    error = "Subtitle load error $what"
            }
            false
        }
        p.setOnTimedTextListener { _, timed ->
            try {
                events.receive(timed?.text)
                caption.text = events.text
            } catch (failure: IllegalStateException) {
                error = failure.message ?: "Invalid cue"
            }
        }
        assets.openFd("ozma-timing.mp4").use {
            p.setDataSource(it.fileDescriptor, it.startOffset, it.length)
        }
        p.prepareAsync()
    }

    internal fun isPrepared() = prepared

    internal fun addCues() {
        val file = File.createTempFile("captions-", ".srt", cacheDir)
        source = file
        file.writeBytes(SubtitleCues.utf8())
        metadata = false
        checkNotNull(player).addTimedTextSource(file.absolutePath, "application/x-subrip")
    }

    internal fun track(): Int? {
        if (!metadata) return null
        val tracks = checkNotNull(player).trackInfo
        return tracks.indices.single { tracks[it].trackType == MEDIA_TRACK_TYPE_TIMEDTEXT }
    }

    internal fun start(index: Int) {
        val p = checkNotNull(player)
        p.selectTrack(index)
        p.start()
    }

    internal fun disable(index: Int) {
        val p = checkNotNull(player)
        check(p.currentPosition < 7000) { "Too late to test active cue removal" }
        p.deselectTrack(index)
        events.disable()
        caption.text = events.text
    }

    internal fun position(expected: String, index: Int, windowMs: IntRange): Int? {
        healthy()
        val p = checkNotNull(player)
        val ms = p.currentPosition
        check(ms <= windowMs.last) { "Missed $windowMs at $ms; selected=${p.getSelectedTrack(MEDIA_TRACK_TYPE_TIMEDTEXT)} text=${events.text}" }
        if (ms < windowMs.first || !p.isPlaying || !ready()) return null
        if (p.getSelectedTrack(MEDIA_TRACK_TYPE_TIMEDTEXT) != index) return null
        if (events.text != expected || caption.text.toString() != expected) return null
        return ms
    }

    internal fun copyWindow(): CompletableFuture<Bitmap> {
        val xy = IntArray(2)
        caption.getLocationInWindow(xy)
        // Include a video row above the strip; avoid the edges of the opaque background.
        val rect = Rect(xy[0] + 2, xy[1] - 12, xy[0] + caption.width - 2, xy[1] + caption.height - 2)
        val bitmap = Bitmap.createBitmap(rect.width(), rect.height(), Bitmap.Config.ARGB_8888)
        val future = CompletableFuture<Bitmap>()
        PixelCopy.request(window, rect, bitmap, { status ->
            if (status == PixelCopy.SUCCESS) future.complete(bitmap)
            else {
                bitmap.recycle()
                future.completeExceptionally(IllegalStateException("PixelCopy status $status"))
            }
        }, Handler(mainLooper))
        return future
    }

    // A detached reference only. It is never composited into the sampled window.
    internal fun reference(text: String): IntArray {
        val w = caption.width - 4
        val h = caption.height - 4
        val bitmap = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
        try {
            val paint = Paint(caption.paint).apply { color = Color.WHITE; textAlign = Paint.Align.CENTER }
            check(paint.measureText(text) < w && caption.baseline > 2)
            bitmap.eraseColor(Color.BLACK)
            Canvas(bitmap).drawText(text, w / 2f, caption.baseline - 2f, paint)
            return IntArray(w * h).also { bitmap.getPixels(it, 0, w, 0, 0, w, h) }
        } finally {
            bitmap.recycle()
        }
    }

    internal fun stopPlayback() {
        healthy()
        val p = checkNotNull(player)
        check(p.isPlaying && p.getSelectedTrack(MEDIA_TRACK_TYPE_TIMEDTEXT) == -1)
        p.stop()
        check(!p.isPlaying)
    }

    internal fun releaseResources() {
        try {
            player?.release()
            player = null
        } finally {
            output?.release()
            output = null
            source?.let { check(it.delete() || !it.exists()) { "SRT cleanup failed" } }
            source = null
        }
    }

    override fun onDestroy() {
        try { releaseResources() } finally { super.onDestroy() }
    }
}

class SubtitleInstrumentation : Instrumentation() {
    private val ui = Handler(Looper.getMainLooper())
    private var diagnoseFocus = false
    private var focusReport: String? = null

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        diagnoseFocus = android.os.Build.VERSION.SDK_INT == 35 && arguments?.getString("focusEvidence") == "1"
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
            val intent = Intent(targetContext, SubtitleFixtureActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK)
            val activity = startActivitySync(intent) as SubtitleFixtureActivity
            val report = try {
                exercise(activity)
            } finally {
                main { try { activity.releaseResources() } finally { activity.finish() } }
            }
            result.putString("subtitle", "passed")
            result.putString("evidence", "$report;stop=ok;release=ok")
        } catch (failure: Throwable) {
            result.putString("subtitle", "failed")
            result.putString("failure", if (diagnoseFocus) focusReport ?: "diagnostic_run_failed"
                else failure.stackTraceToString().take(3000))
            finish(Activity.RESULT_CANCELED, result)
            return
        }
        finish(Activity.RESULT_OK, result)
    }

    private fun exercise(a: SubtitleFixtureActivity): String {
        fun <T : Any> await(stage: String, poll: () -> T?): T {
            val probe = if (diagnoseFocus && stage == "window") FocusProbe() else null
            val deadline = SystemClock.elapsedRealtime() + 8000
            try {
                while (SystemClock.elapsedRealtime() < deadline) {
                    main {
                        a.healthy()
                        val value = poll()
                        if (probe != null) {
                            if (value == null) a.observeFocus(probe, SystemClock.elapsedRealtime() - (deadline - 8000))
                            else probe.finish()
                        }
                        value
                    }?.let { return it }
                    SystemClock.sleep(40)
                }
                val state = main {
                    if (probe != null) focusReport = "window_timeout focusEvidence=${probe.finish()}"
                    a.windowState()
                }
                error("Timeout: $stage; $state")
            } catch (failure: Throwable) {
                if (probe != null && focusReport == null) probe.cancel()
                throw failure
            }
        }
        fun sample(text: String, selected: Int, range: IntRange): CaptionShot {
            await("caption $range") { a.position(text, selected, range) }
            val bitmap = main { a.copyWindow() }.get(3, TimeUnit.SECONDS)
            try {
                val ms = main { checkNotNull(a.position(text, selected, range)) { "Changed during capture" } }
                val w = bitmap.width
                val pixels = IntArray(w * (bitmap.height - 13))
                bitmap.getPixels(pixels, 0, w, 0, 0, w, 1)
                bitmap.getPixels(pixels, w, w, 0, 14, w, bitmap.height - 14)
                if (text.isNotEmpty()) {
                    verifyGlyphs(pixels.copyOfRange(w, pixels.size), main { a.reference(text) }, w)
                }
                return CaptionShot.measure(ms, pixels, w)
            } finally {
                bitmap.recycle()
            }
        }
        await("window") { true.takeIf { a.ready() } }
        main { a.prepare() }
        await("prepare") { true.takeIf { a.isPrepared() } }
        main { a.addCues() }
        val track = await("SRT metadata", a::track)
        main { a.start(track) }
        val first = sample(SubtitleCues.FIRST, track, 1250..3250)
        val second = sample(SubtitleCues.SECOND, track, 4350..5750)
        main { a.disable(track) }
        val cleared = sample("", -1, (second.ms + 200)..7250)
        val suppressed = sample("", -1, 9000..11000)
        main { a.stopPlayback() }
        return subtitleReport(track, first, second, cleared, suppressed)
    }
}
