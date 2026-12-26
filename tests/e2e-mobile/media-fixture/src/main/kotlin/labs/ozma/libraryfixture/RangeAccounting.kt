package labs.ozma.libraryfixture

import java.util.BitSet

/** Metadata only. Called under RangeBytes' lock after copying, never consulted to serve a read. */
internal class RangeAccounting(private val size: Int) {
    // One slot per possible positive callback. No media bytes or per-callback allocations.
    private val starts = IntArray(MAX_CALLS)
    private val lengths = IntArray(MAX_CALLS)
    private var used = 0
    private var incomplete = false

    fun record(start: Int, length: Int) {
        if (used >= MAX_CALLS || start < 0 || length <= 0 || length > size || start > size - length) {
            incomplete = true
            return
        }
        starts[used] = start
        lengths[used] = length
        used++
    }

    /** Replay after close. Visit intersecting pages once per callback in ascending byte order. */
    fun report(): String? {
        if (incomplete || size !in 1..MAX_ASSET) return null
        val covered = BitSet(size)
        val pageSize = 4096
        val recent = IntArray(4) { -1 } // MRU first, initially cold, no read-ahead.
        var delivered = 0L
        var touches = 0
        var fetches = 0
        var fetchedBytes = 0L
        for (i in 0 until used) {
            val start = starts[i]
            val end = start + lengths[i]
            covered.set(start, end)
            delivered += lengths[i]
            for (page in start / pageSize..(end - 1) / pageSize) {
                touches++
                val hit = recent.indexOf(page)
                if (hit < 0) {
                    fetches++
                    fetchedBytes += minOf(pageSize, size - page * pageSize)
                }
                val from = if (hit < 0) recent.lastIndex else hit
                for (slot in from downTo 1) recent[slot] = recent[slot - 1]
                recent[0] = page
            }
        }
        val unique = covered.cardinality()
        return "v1;positive=$used;unique=$unique;repeat=${delivered - unique};" +
            "lru=$pageSize,${recent.size},$touches,$fetches,$fetchedBytes"
    }
}
