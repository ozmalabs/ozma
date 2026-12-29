# Persistent synthetic recording and authenticated delivery

Run `python3 -B test_cdn.py -v` from this directory. Requires Python 3 with
SQLite and FFmpeg with lavfi, libx264, DASH muxing with HLS playlists, and
HTTP/HLS/DASH decoding. No workspace build or package installation. The test
uses ephemeral IPv4 loopback ports and a private temporary directory here.
It removes the database after the run. Each recorder process exits and its
source and staging files disappear before playback.

## Local result

For a streaming worker set `OV_PYAV` to a Python interpreter with PyAV 16.1.0 alongside the same-publication options above. The studio admits the first record immediately, then appends ordered observations as they arrive. `OV_STREAM_FRAMES` selects 16–120 pictures, default 120. The worker requests one verified tile batch at a time from Node, updates a single current raster, and shares conversion among persistent software encoders. No raw raster file is created. The quality harness separately downscales and buffers YUV references for final verification. MP4 delivery is still at span completion. Keep the non-streaming path available by omitting `OV_PYAV`.

`OV_JOINT_PLAN=1` exercises a two-slot budget and three viewers with overlapping compatible codecs. The bounded planner uses synthetic cost estimates and checks realized storage and egress before commit. Compute is estimated; this is not an OS reservation. Delivery checks include independent authorization, selective revocation and PTS verification. The local fixture assumes a private directory, trusted same-host IPC, and no physical capture. Run `python3 -B -m unittest test_dispatch_plan` and use the PyAV interpreter for `test_stream_encode.py`.

The studio options `OV_SAME_PUBLICATION=1 OV_REBROADCAST=1 OV_RECORD_MIRROR=1 OV_DURABLE=1 OV_STUDIO_FULL=1` send a bounded 16-position live mirror prefix to SQLite. `reconstruct.mjs` uses the installed WASM decoder to verify the region history. A temporary raw spool feeds three serial FFmpeg encoders. `regional_span.py` checks the decoded 640×360 YUV420p PSNR against the downscaled source, and checks each decoded timestamp against the original source tick relative to the first picture. Two independently granted viewers retrieve the retained MP4s through a relay. `catalogue.json` lists only permitted variants of the same clip. This path uses synthetic grants, a single local worker and temporary storage, with no live encoding throughput guarantee. `OV_CDN_PLAYBACK=1` additionally exercises a separate conventional clip.

Run `python3 -B -m unittest test_cdn test_derivatives test_rebroadcast` for the extended fixture. This also requires ffprobe, libx265 and libaom-av1. Each immutable clip may retain up to three 256 KiB encoded variants in addition to the source budget and one raw raster. `issue(..., codecs=['avc'])` grants access to the clip and its AVC derivative. `regional=True` separately permits regional record delivery. Retained variants bypass the compute slot. Missing or damaged variants require available capacity and valid source checksums. Source eviction cascades to derived records. The independent HTTP relay forwards credentials only to its configured loopback origin and stores no content. The schema is for fresh temporary databases. Production migrations, encrypted transport and distributed resource leases are outside this fixture.

Passed on FFmpeg 6.1.1-3ubuntu5. Four recorder invocations generated two-second
320×180 AVC clips at 25 fps. Clip 3 occupied 62,522 bytes including both
manifests, shared fMP4 initialization and two one-second media segments.
Separate FFmpeg HLS and DASH processes with different grants each decoded
50 frames over HTTP. After terminating the origin and closing all database
handles, a fresh origin and two fresh players repeated playback. All four
raw YUV420p outputs matched the pre-packaging source decode (SHA-256
`4cdc5eed054c9e859144ecc2abdaaef1405bd4cdeb9f8f77cf9fcdf49d64f55f`).
The test recomputes the reference since encoders and builds can differ.

* The two-clip limit evicted clip 1 on insert 3. Insert 4 used a ten-clip
  limit and a byte budget of clip 3's size plus 1,024 bytes; only clip 4
  remained. Eviction removed dependent objects and grants transactionally.
  An oversized admission failed without replacing the current clip.
* Direct GETs checked both manifests and every shared object byte for byte.
  Missing, invalid, wrong-clip, expired, revoked and evicted grants got empty
  401 responses. A one-second grant worked before expiry. Revoking one viewer
  left the other authorized. Expiry and revocation held across restart.

## Boundary

`origin.py` is a local test authority and HTTP origin. Ozma's volatile
`src/retention.rs` expects caller-authenticated scope. This fixture exercises
neither that cache nor runtime identity integration. A trusted local caller
issues random recording-scoped bearer tokens; SQLite stores digests and UTC
expiry times. Each request checks the exact object path and current grant.
Revocation affects subsequent requests; it cannot recall delivered bytes.
Responses specify `private, no-store`. FFmpeg receives throwaway tokens in
process arguments visible locally. Use only on a trusted test host.

Limits cover committed recording count and object bytes, excluding SQLite
overhead, reusable pages, grants, staging and in-flight responses. No age
purge or secure erasure. This tests completed VOD clips and process restart,
without power-loss testing, live capture, range support, TLS, an edge cache,
distributed invalidation, production credentials or deployment.
