package labs.ozma.android

import labs.ozma.android.input.KvmViewportTransform
import org.junit.Assert.assertEquals
import org.junit.Test

class KvmViewportTransformTest {

    private val eps = 1e-4f

    @Test
    fun clampZoomEnforcesMinAndMaxBounds() {
        assertEquals(1.0f, KvmViewportTransform.clampZoom(0.25f), eps)
        assertEquals(1.0f, KvmViewportTransform.clampZoom(1.0f), eps)
        assertEquals(2.5f, KvmViewportTransform.clampZoom(2.5f), eps)
        assertEquals(4.0f, KvmViewportTransform.clampZoom(4.0f), eps)
        assertEquals(4.0f, KvmViewportTransform.clampZoom(9.0f), eps)
        assertEquals(1.0f, KvmViewportTransform.clampZoom(Float.NaN), eps)
    }

    @Test
    fun clampPanLocksToZeroAtUnityZoomAndBoundsAtZoomed() {
        val (px1, py1) = KvmViewportTransform.clampPan(150f, -80f, 1000f, 500f, 1.0f)
        assertEquals(0f, px1, eps)
        assertEquals(0f, py1, eps)

        // At zoom 2.0 on 1000x500, max pan is +/-500 on X and +/-250 on Y.
        val (px2, py2) = KvmViewportTransform.clampPan(999f, -999f, 1000f, 500f, 2.0f)
        assertEquals(500f, px2, eps)
        assertEquals(-250f, py2, eps)

        // Zero view dimensions safely return 0,0.
        val (px3, py3) = KvmViewportTransform.clampPan(50f, 50f, 0f, 500f, 2.0f)
        assertEquals(0f, px3, eps)
        assertEquals(0f, py3, eps)
    }

    @Test
    fun mapScreenToNormalizedMapsUnzoomedAndZoomedCoordinates() {
        val w = 1000f
        val h = 500f

        // Unzoomed center and corners.
        val (cx, cy) = KvmViewportTransform.mapScreenToNormalized(500f, 250f, w, h, 1.0f, 0f, 0f)
        assertEquals(0.5f, cx, eps)
        assertEquals(0.5f, cy, eps)

        val (tlx, tly) = KvmViewportTransform.mapScreenToNormalized(-50f, -10f, w, h, 1.0f, 0f, 0f)
        assertEquals(0.0f, tlx, eps)
        assertEquals(0.0f, tly, eps)

        // Zoomed 2.0x centered: screen (0,0) maps to (0.25, 0.25); (1000,500) maps to (0.75, 0.75).
        val (z0x, z0y) = KvmViewportTransform.mapScreenToNormalized(0f, 0f, w, h, 2.0f, 0f, 0f)
        assertEquals(0.25f, z0x, eps)
        assertEquals(0.25f, z0y, eps)

        val (z1x, z1y) = KvmViewportTransform.mapScreenToNormalized(1000f, 500f, w, h, 2.0f, 0f, 0f)
        assertEquals(0.75f, z1x, eps)
        assertEquals(0.75f, z1y, eps)

        // Zoomed 2.0x panned all the way right (+500, +250): screen (0,0) maps to video origin (0,0).
        val (px, py) = KvmViewportTransform.mapScreenToNormalized(0f, 0f, w, h, 2.0f, 500f, 250f)
        assertEquals(0.0f, px, eps)
        assertEquals(0.0f, py, eps)
    }
}
