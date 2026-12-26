package labs.ozma.libraryfixture

import android.app.Activity
import android.app.Instrumentation
import android.content.Context
import android.content.Intent
import android.graphics.SurfaceTexture
import android.media.MediaPlayer
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.view.Surface
import android.view.TextureView
import android.view.WindowManager
import java.security.MessageDigest
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit

/** Both phases must create a new activity and an unstarted player at position zero. */
class ColdPlaybackActivity : Activity(), TextureView.SurfaceTextureListener {
    private lateinit var texture: TextureView
    private var output: Surface? = null
    private var player: MediaPlayer? = null
    private var failure: String? = null
    private var prepared = false
    private var updates = 0
    internal var seekResult: Int? = null
        private set

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        if (state != null) failure = "Unexpected activity restoration"
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        texture = TextureView(this)
        texture.surfaceTextureListener = this
        setContentView(texture)
    }

    override fun onSurfaceTextureAvailable(source: SurfaceTexture, width: Int, height: Int) {
        if (output == null) output = Surface(source) else failure = "Surface replaced"
    }
    override fun onSurfaceTextureUpdated(source: SurfaceTexture) { updates++ }
    override fun onSurfaceTextureSizeChanged(source: SurfaceTexture, width: Int, height: Int) = Unit
    override fun onSurfaceTextureDestroyed(source: SurfaceTexture): Boolean {
        failure = "Surface lost"
        release()
        return true
    }

    internal fun healthy() { check(failure == null && !isDestroyed) { failure ?: "Activity destroyed" } }
    internal fun ready() = hasWindowFocus() && texture.isAvailable && output?.isValid == true

    internal fun prepare() {
        val p = MediaPlayer()
        player = p
        p.setSurface(checkNotNull(output))
        p.setVolume(0f, 0f)
        p.setOnErrorListener { _, what, extra -> failure = "Player error $what/$extra"; true }
        p.setOnCompletionListener { failure = "Unexpected completion" }
        p.setOnPreparedListener { prepared = true }
        p.setOnSeekCompleteListener {
            if (p.isPlaying) failure = "Seek completed during playback" else seekResult = p.currentPosition
        }
        assets.openFd(COLD_ASSET).use { p.setDataSource(it.fileDescriptor, it.startOffset, it.length) }
        p.prepareAsync()
    }

    internal fun initial(): Pair<Int, Int>? {
        if (!prepared) return null
        val p = checkNotNull(player)
        check(!p.isPlaying)
        val ms = p.currentPosition
        check(ms in 0..250 && p.duration in 11800..12200) { "Initial position=$ms duration=${p.duration}" }
        return ms to p.duration
    }

    internal fun seek(ms: Int) = checkNotNull(player).seekTo(ms.toLong(), MediaPlayer.SEEK_CLOSEST)
    internal fun play() {
        updates = 0
        checkNotNull(player).start()
    }
    internal fun playing(): Int? = checkNotNull(player).let { if (it.isPlaying) it.currentPosition else null }

    internal fun sample(range: IntRange, matches: (FrameSample) -> Boolean): FrameSample? {
        val ms = playing() ?: return null
        check(ms <= range.last) { "Missed $range at $ms updates=$updates" }
        if (ms < range.first || updates < 2 || !ready()) return null
        val p = checkNotNull(player)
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
        } finally {
            bitmap.recycle()
        }
    }

    internal fun stop(): Int {
        healthy()
        val ms = checkNotNull(playing())
        val p = checkNotNull(player)
        p.stop()
        check(!p.isPlaying)
        return ms
    }

    internal fun release() {
        val p = player
        val s = output
        player = null
        output = null
        try { p?.release() } finally { s?.release() }
    }

    override fun onDestroy() {
        try { release() } finally { super.onDestroy() }
    }
}

/** Only the phase comes from the caller. Progress is committed locally after successful teardown. */
class ColdResumeInstrumentation : Instrumentation() {
    private val ui = Handler(Looper.getMainLooper())
    private var phase: String? = null

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        phase = arguments?.getString("phase")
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
            check(phase == "save" || phase == "resume") { "Expected phase save or resume" }
            val save = phase == "save"
            val process = ColdProcess(Process.myPid(), Process.getStartElapsedRealtime())
            val prefs = targetContext.getSharedPreferences("cold_fixture_v1", Context.MODE_PRIVATE)
            val stored = prefs.getString("progress", null)
            val previous = if (save) {
                check(stored == null || stored == "consumed") { "Unconsumed checkpoint" }
                null
            } else ColdRecord.decode(checkNotNull(stored) { "No checkpoint" })
            val hash = MessageDigest.getInstance("SHA-256")
            targetContext.assets.open(COLD_ASSET).use { input ->
                val bytes = ByteArray(8192)
                while (true) {
                    val n = input.read(bytes)
                    if (n < 0) break
                    hash.update(bytes, 0, n)
                }
            }
            val digest = hash.digest().joinToString("") { (it.toInt() and 255).toString(16).padStart(2, '0') }
            val intent = Intent(targetContext, ColdPlaybackActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            val activity = startActivitySync(intent) as ColdPlaybackActivity
            val (report, next) = try {
                exercise(activity, previous, process, digest)
            } finally {
                main { try { activity.release() } finally { activity.finish() } }
            }
            check(prefs.edit().putString("progress", next).commit()) { "Private checkpoint commit failed" }
            result.putString("cold", "$phase-passed")
            result.putString("evidence", "$report;stop=ok;release=ok")
        } catch (failure: Throwable) {
            result.putString("cold", "failed")
            result.putString("failure", failure.stackTraceToString().take(3000))
            finish(Activity.RESULT_CANCELED, result)
            return
        }
        finish(Activity.RESULT_OK, result)
    }

    private fun exercise(a: ColdPlaybackActivity, prior: ColdRecord?, process: ColdProcess,
                         digest: String): Pair<String, String> {
        fun <T : Any> await(stage: String, read: () -> T?): T {
            val deadline = SystemClock.elapsedRealtime() + 10000
            while (SystemClock.elapsedRealtime() < deadline) {
                main { a.healthy(); read() }?.let { return it }
                SystemClock.sleep(40)
            }
            error("Timeout: $stage")
        }
        await("surface") { true.takeIf { a.ready() } }
        main { a.prepare() }
        val (initial, duration) = await("prepare", a::initial)
        if (prior == null) {
            main { a.play() }
            val red = await("fresh red") { a.sample(500..3500, FrameSample::red) }
            val (green, position) = await("checkpoint green") {
                a.sample(5000..5800, FrameSample::green)?.let { it to a.stop() }
            }
            val record = ColdRecord(process, SystemClock.elapsedRealtime(), digest, duration, position)
            return record.saveReport(initial, red, green) to record.encode()
        }
        prior.validateReader(process, SystemClock.elapsedRealtime(), digest, duration)
        main { a.seek(prior.position) }
        val seek = await("seek completion") { a.seekResult }
        main { a.play() }
        val playing = await("first playing position", a::playing)
        val green = await("resumed green") {
            a.sample(maxOf(6200, maxOf(seek, playing) + 150)..7700, FrameSample::green)
        }
        val blue = await("resumed blue") { a.sample(8300..11500, FrameSample::blue) }
        main { a.stop() }
        return prior.resumeReport(process, initial, seek, playing, green, blue) to "consumed"
    }
}
