package labs.ozma.libraryfixture

import android.app.Activity
import android.app.Instrumentation
import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.os.Bundle
import android.os.SystemClock

/** Decode into byte buffers only. No player, audio sink, activity, surface or PCM file. */
class PcmInstrumentation : Instrumentation() {
    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        start()
    }

    override fun onStart() {
        val result = Bundle()
        try {
            val english = decode("eng")
            val french = decode("fra")
            result.putString("evidence", pcmReport(english, french))
            result.putString("pcm", "passed")
        } catch (failure: Exception) {
            result.putString("pcm", "failed")
            result.putString("failure", failure.stackTraceToString().take(3000))
            finish(Activity.RESULT_CANCELED, result)
            return
        }
        finish(Activity.RESULT_OK, result)
    }

    private fun checkFormat(format: MediaFormat, expected: String) {
        check(format.getString(MediaFormat.KEY_MIME) == expected &&
            format.getInteger(MediaFormat.KEY_CHANNEL_COUNT) == 1 &&
            format.getInteger(MediaFormat.KEY_SAMPLE_RATE) == PCM_RATE) {
            "Expected mono $expected at $PCM_RATE Hz, got $format"
        }
    }

    private fun decode(language: String): PcmResult {
        val extractor = MediaExtractor()
        val window = PcmWindow()
        var index = -1
        var packets = 0
        var buffers = 0
        var encoding: String? = null
        var stage = "extractor"
        val start = SystemClock.elapsedRealtime()
        try {
            targetContext.assets.openFd("ozma-audio.mp4").use { fd ->
                extractor.setDataSource(fd.fileDescriptor, fd.startOffset, fd.length)
            }
            val tracks = (0 until extractor.trackCount).map(extractor::getTrackFormat)
            val audio = tracks.indices.filter { tracks[it].getString(MediaFormat.KEY_MIME)?.startsWith("audio/") == true }
            check(audio.size == 2 && audio.map { tracks[it].getString(MediaFormat.KEY_LANGUAGE) }.toSet() ==
                setOf("eng", "fra")) { "Expected exactly eng and fra audio" }
            index = audio.single { tracks[it].getString(MediaFormat.KEY_LANGUAGE) == language }
            val input = tracks[index]
            checkFormat(input, MediaFormat.MIMETYPE_AUDIO_AAC)
            extractor.selectTrack(index)
            stage = "configure"
            val codec = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
            try {
                codec.configure(input, null, null, 0)
                codec.start()
                try {
                    val info = MediaCodec.BufferInfo()
                    var inputDone = false
                    var iterations = 0
                    while (!window.full) {
                        check(++iterations <= 1024 && SystemClock.elapsedRealtime() - start < 10000) { "Decode budget exhausted" }
                        stage = "input"
                        val slot = if (inputDone) -1 else codec.dequeueInputBuffer(5000L)
                        if (slot >= 0) {
                            if (packets == 96 || extractor.sampleTrackIndex < 0) {
                                codec.queueInputBuffer(slot, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                                inputDone = true
                            } else {
                                check(extractor.sampleTrackIndex == index)
                                val data = checkNotNull(codec.getInputBuffer(slot))
                                data.clear()
                                val size = extractor.readSampleData(data, 0)
                                check(size in 1..data.capacity()) { "Invalid packet length $size" }
                                codec.queueInputBuffer(slot, 0, size, extractor.sampleTime, 0)
                                packets++
                                extractor.advance()
                            }
                        }
                        stage = "output"
                        val out = codec.dequeueOutputBuffer(info, 5000L)
                        if (out == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                            checkFormat(codec.outputFormat, MediaFormat.MIMETYPE_AUDIO_RAW)
                        }
                        if (out < 0) continue
                        try {
                            if (info.size > 0 && info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) {
                                check(++buffers <= 96) { "Output buffer limit" }
                                val format = codec.getOutputFormat(out)
                                checkFormat(format, MediaFormat.MIMETYPE_AUDIO_RAW)
                                // Android's default raw PCM encoding when the optional key is absent is signed 16-bit.
                                val kind = when (format.getInteger(MediaFormat.KEY_PCM_ENCODING, AudioFormat.ENCODING_PCM_16BIT)) {
                                    AudioFormat.ENCODING_PCM_16BIT -> "s16"
                                    AudioFormat.ENCODING_PCM_FLOAT -> "f32"
                                    else -> error("Unsupported PCM format $format")
                                }
                                check(encoding == null || encoding == kind) { "PCM encoding changed" }
                                encoding = kind
                                window.append(checkNotNull(codec.getOutputBuffer(out)), info.offset, info.size, kind == "f32")
                            }
                            check(window.full || info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM == 0) { "Early EOS" }
                        } finally {
                            codec.releaseOutputBuffer(out, false)
                        }
                    }
                    stage = "stop"
                } finally {
                    codec.stop()
                }
            } finally {
                codec.release()
            }
            stage = "analyze"
            val tone = window.analyze()
            tone.verify(language)
            return PcmResult(index, checkNotNull(encoding), packets, buffers, tone)
        } catch (failure: Exception) {
            throw IllegalStateException("$language track=$index stage=$stage packets=$packets buffers=$buffers " +
                "samples=${window.count} encoding=$encoding elapsedMs=${SystemClock.elapsedRealtime() - start}: ${failure.message}", failure)
        } finally {
            extractor.release()
        }
    }
}
