package labs.ozma.android

import labs.ozma.android.media.KvmMediaPipeline
import labs.ozma.android.media.VideoCodec
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class KvmMediaPipelineTest {

    @Test
    fun detectsH264SpsAndPpsInAnnexB() {
        val sps = byteArrayOf(0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E)
        val pps = byteArrayOf(0x00, 0x00, 0x01, 0x68, 0xCE.toByte(), 0x38, 0x80.toByte())
        val pFrame = byteArrayOf(0x00, 0x00, 0x01, 0x41, 0x9A.toByte(), 0x01)

        assertTrue(KvmMediaPipeline.containsAnnexBParameterSet(sps, VideoCodec.H264))
        assertTrue(KvmMediaPipeline.containsAnnexBParameterSet(pps, VideoCodec.H264))
        assertFalse(KvmMediaPipeline.containsAnnexBParameterSet(pFrame, VideoCodec.H264))
        assertFalse(KvmMediaPipeline.containsAnnexBParameterSet(byteArrayOf(), VideoCodec.H264))
        assertFalse(KvmMediaPipeline.containsAnnexBParameterSet(byteArrayOf(0x00, 0x00, 0x01), VideoCodec.H264))
    }

    @Test
    fun detectsH265VpsSpsAndPpsInAnnexB() {
        // HEVC NAL header: (nalType << 1)
        val vps = byteArrayOf(0x00, 0x00, 0x00, 0x01, 0x40, 0x01, 0x0C) // nalType 32
        val sps = byteArrayOf(0x00, 0x00, 0x01, 0x42, 0x01, 0x01) // nalType 33
        val pps = byteArrayOf(0x00, 0x00, 0x01, 0x44, 0x01, 0xC0.toByte()) // nalType 34
        val trail = byteArrayOf(0x00, 0x00, 0x01, 0x02, 0x01, 0xD0.toByte()) // nalType 1

        assertTrue(KvmMediaPipeline.containsAnnexBParameterSet(vps, VideoCodec.H265))
        assertTrue(KvmMediaPipeline.containsAnnexBParameterSet(sps, VideoCodec.H265))
        assertTrue(KvmMediaPipeline.containsAnnexBParameterSet(pps, VideoCodec.H265))
        assertFalse(KvmMediaPipeline.containsAnnexBParameterSet(trail, VideoCodec.H265))
    }

    @Test
    fun detectsH264AndH265Keyframes() {
        val h264Idr = byteArrayOf(0x00, 0x00, 0x00, 0x01, 0x65, 0x88.toByte(), 0x84.toByte())
        val h264SpsPpsIdr = byteArrayOf(
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42,
            0x00, 0x00, 0x01, 0x68, 0xCE.toByte(),
            0x00, 0x00, 0x01, 0x65, 0x88.toByte(),
        )
        val h264NonIdr = byteArrayOf(0x00, 0x00, 0x01, 0x41, 0x9A.toByte())

        assertTrue(KvmMediaPipeline.isAnnexBKeyframe(h264Idr, VideoCodec.H264))
        assertTrue(KvmMediaPipeline.isAnnexBKeyframe(h264SpsPpsIdr, VideoCodec.H264))
        assertFalse(KvmMediaPipeline.isAnnexBKeyframe(h264NonIdr, VideoCodec.H264))

        val hevcBla = byteArrayOf(0x00, 0x00, 0x00, 0x01, 0x20, 0x01) // nalType 16
        val hevcIdr = byteArrayOf(0x00, 0x00, 0x01, 0x26, 0x01) // nalType 19
        val hevcCra = byteArrayOf(0x00, 0x00, 0x01, 0x2A, 0x01) // nalType 21
        val hevcTrail = byteArrayOf(0x00, 0x00, 0x01, 0x02, 0x01) // nalType 1

        assertTrue(KvmMediaPipeline.isAnnexBKeyframe(hevcBla, VideoCodec.H265))
        assertTrue(KvmMediaPipeline.isAnnexBKeyframe(hevcIdr, VideoCodec.H265))
        assertTrue(KvmMediaPipeline.isAnnexBKeyframe(hevcCra, VideoCodec.H265))
        assertFalse(KvmMediaPipeline.isAnnexBKeyframe(hevcTrail, VideoCodec.H265))
    }

    @Test
    fun selectsCodecMimeFromStrings() {
        assertEquals(VideoCodec.H264, KvmMediaPipeline.selectCodecMime("h264"))
        assertEquals(VideoCodec.H264, KvmMediaPipeline.selectCodecMime("H.264"))
        assertEquals(VideoCodec.H264, KvmMediaPipeline.selectCodecMime("avc"))
        assertEquals(VideoCodec.H264, KvmMediaPipeline.selectCodecMime("video/avc"))
        assertEquals(VideoCodec.H264, KvmMediaPipeline.selectCodecMime("unknown"))

        assertEquals(VideoCodec.H265, KvmMediaPipeline.selectCodecMime("h265"))
        assertEquals(VideoCodec.H265, KvmMediaPipeline.selectCodecMime("H.265"))
        assertEquals(VideoCodec.H265, KvmMediaPipeline.selectCodecMime("hevc"))
        assertEquals(VideoCodec.H265, KvmMediaPipeline.selectCodecMime("  VIDEO/HEVC "))
    }
}
