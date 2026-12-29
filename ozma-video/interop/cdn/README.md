# Persistent synthetic recording and authenticated delivery

Run `python3 -B test_cdn.py -v` from this directory. Requires Python 3 with
SQLite and FFmpeg with lavfi, libx264, DASH muxing with HLS playlists, and
HTTP/HLS/DASH decoding. No workspace build or package installation. The test
uses ephemeral IPv4 loopback ports and a private temporary directory here.
It removes the database after the run. Each recorder process exits and its
source and staging files disappear before playback.

## Local result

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
