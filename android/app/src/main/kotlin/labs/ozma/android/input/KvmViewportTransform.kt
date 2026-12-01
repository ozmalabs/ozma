package labs.ozma.android.input

/**
 * Pure-Kotlin viewport zoom/pan clamping and screen-to-normalized-video coordinate mapping
 * for the mobile KVM `SurfaceView`.
 */
object KvmViewportTransform {

    const val MIN_ZOOM: Float = 1.0f
    const val MAX_ZOOM: Float = 4.0f

    fun clampZoom(zoom: Float): Float {
        if (zoom.isNaN()) return MIN_ZOOM
        return zoom.coerceIn(MIN_ZOOM, MAX_ZOOM)
    }

    /**
     * Clamps pan offsets so the scaled video remains flush with the viewport edges
     * when zoomed centered around `(viewW / 2, viewH / 2)`.
     */
    fun clampPan(
        panX: Float,
        panY: Float,
        viewW: Float,
        viewH: Float,
        zoom: Float,
    ): Pair<Float, Float> {
        if (viewW <= 0f || viewH <= 0f) return 0f to 0f
        val z = clampZoom(zoom)
        val maxPanX = (viewW * (z - 1f)) / 2f
        val maxPanY = (viewH * (z - 1f)) / 2f
        val safeX = if (panX.isNaN()) 0f else panX.coerceIn(-maxPanX, maxPanX)
        val safeY = if (panY.isNaN()) 0f else panY.coerceIn(-maxPanY, maxPanY)
        return safeX to safeY
    }

    /**
     * Maps screen-space touch coordinates `(x, y)` inside a viewport of `(viewW, viewH)`
     * with center-pivoted [zoom] and clamped `(panX, panY)` to normalized `[0.0, 1.0]`
     * video coordinates.
     */
    fun mapScreenToNormalized(
        x: Float,
        y: Float,
        viewW: Float,
        viewH: Float,
        zoom: Float,
        panX: Float,
        panY: Float,
    ): Pair<Float, Float> {
        if (viewW <= 0f || viewH <= 0f) return 0f to 0f
        val z = clampZoom(zoom)
        val (clampedPanX, clampedPanY) = clampPan(panX, panY, viewW, viewH, z)
        val halfW = viewW / 2f
        val halfH = viewH / 2f
        val videoX = (x - clampedPanX - halfW) / z + halfW
        val videoY = (y - clampedPanY - halfH) / z + halfH
        val normX = (videoX / viewW).coerceIn(0f, 1f)
        val normY = (videoY / viewH).coerceIn(0f, 1f)
        return normX to normY
    }
}
