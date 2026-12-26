package labs.ozma.libraryfixture

import kotlin.math.abs

internal const val COLD_ASSET = "ozma-timing.mp4"
internal data class ColdProcess(val pid: Int, val started: Long) {
    init { require(pid > 0 && started > 0) }
    fun report() = "$pid,$started"
}

/** Canonical private record. Elapsed realtime and process start use the same boot clock. */
internal data class ColdRecord(
    val writer: ColdProcess, val written: Long, val digest: String, val duration: Int, val position: Int,
) {
    init {
        require(written > writer.started && digest.matches(Regex("[0-9a-f]{64}")))
        require(duration in 11800..12200 && position in 5000..6100) { "Invalid duration=$duration position=$position" }
    }

    fun encode() = "v1;$COLD_ASSET;$digest;$duration;$position;${writer.pid};${writer.started};$written"

    fun validateReader(reader: ColdProcess, now: Long, asset: String, length: Int) {
        check(reader.pid != writer.pid && reader.started > written && reader.started <= now) {
            "Expected a new process: writer=$writer written=$written reader=$reader"
        }
        check(now - written in 1..180000) { "Expired progress" }
        check(digest == asset && duration == length) { "Resource mismatch" }
    }

    fun report() = "writer=${writer.report()};written=$written;sha256=$digest;duration=$duration;saved=$position"

    companion object {
        fun decode(text: String): ColdRecord {
            val fields = text.split(';')
            require(fields.size == 8 && fields[0] == "v1" && fields[1] == COLD_ASSET)
            val record = ColdRecord(ColdProcess(fields[5].toInt(), fields[6].toLong()), fields[7].toLong(),
                fields[2], fields[3].toInt(), fields[4].toInt())
            require(record.encode() == text)
            return record
        }
    }
}

internal fun ColdRecord.saveReport(initial: Int, red: FrameSample, green: FrameSample): String {
    check(initial in 0..250 && red.ms in 500..3500 && red.updates >= 2 && red.red()) { "Fresh start $initial $red" }
    check(green.ms in 5000..5800 && green.green() && green.updates > red.updates &&
        position - green.ms in 0..250) { "Invalid checkpoint $green saved=$position" }
    return "${report()};initial=$initial;red=${red.report()};green=${green.report()}"
}

internal fun ColdRecord.resumeReport(reader: ColdProcess, initial: Int, seek: Int, playing: Int,
                                    green: FrameSample, blue: FrameSample): String {
    check(initial in 0..250 && abs(seek.toLong() - position) <= 250 && abs(playing.toLong() - position) <= 250 &&
        abs(playing.toLong() - seek) <= 250) { "Resume saved=$position initial=$initial seek=$seek playing=$playing" }
    check(green.ms in (maxOf(seek, playing) + 150)..7700 && green.ms >= 6200 &&
        green.green() && green.updates >= 2) { "Missing resumed green $green" }
    check(blue.ms in 8300..11500 && blue.blue() && blue.updates > green.updates) { "Missing blue $blue" }
    return "${report()};reader=${reader.report()};initial=$initial;seek=$seek;playing=$playing;" +
        "green=${green.report()};blue=${blue.report()}"
}
