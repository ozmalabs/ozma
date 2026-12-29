"""Generate matched grayscale step wedges: 10-bit PQ and 8-bit sRGB fallback."""
import subprocess
import struct
import sys
from pathlib import Path

out = Path(__file__).resolve().parent
sys.path.insert(0, str(out.parents[2]))
from controller.picture_mix import _pq_code, _srgb_code

steps = [0, 0.1, 1, 5, 10, 25, 50, 100, 203, 400, 600, 1000]
width, height = 48 * len(steps), 192
for hdr in (True, False):
    if hdr:
        # BT.2020 non-constant luminance Y'CbCr, limited range neutral chroma.
        row = b''.join(struct.pack('<H', 64 + round(876*_pq_code(n)/1023))*48 for n in steps)
        raw = row*height + struct.pack('<H',512)*(width*height//2)
        pixel_format = 'yuv420p10le'
        options = ['-c:v','libaom-av1','-still-picture','1','-crf','0','-color_range','tv',
                   '-color_primaries','bt2020','-color_trc','smpte2084','-colorspace','bt2020nc']
        name = 'picture-hdr.avif'
    else:
        # Soft shoulder above 100 nits for the SDR comparison.
        raw = b''.join(bytes([_srgb_code(n/(n+100)*1.1)])*48*3 for n in steps)*height
        pixel_format, options, name = 'rgb24', ['-c:v','png'], 'picture-sdr.png'
    subprocess.run(['ffmpeg','-v','error','-y','-f','rawvideo','-pix_fmt',pixel_format,
                    '-s',f'{width}x{height}','-i','pipe:0','-frames:v','1',*options,str(out/name)],
                   input=raw,check=True)
