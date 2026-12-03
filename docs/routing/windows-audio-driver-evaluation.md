# Windows Virtual Audio Driver Evaluation

**Status:** Evaluation required
**Related:** [Audio Routing](audio.md) · [Windows Audio Implementation Plan](windows-audio-implementation-plan.md)

## Candidate clearance snapshot — 2026-12-03

No candidate currently clears the combination of Microsoft kernel policy,
Ozma redistribution rights, and clean install/update/rollback/removal. Published
vendor claims and release labels are useful screening evidence, but they do
not substitute for inspecting and testing the exact redistributable package.

| Candidate and exact version | Microsoft kernel policy | Redistribution | Install/update/remove | Current disposition |
|---|---|---|---|---|
| VDC/VAD 25.7.23 | **Failed:** hosted Windows SDK SignTool `/kp` audit failed catalog chain to Microsoft Root Cert ([run 46933265018](https://github.com/ozmalabs/ozma/actions/runs/46933265018)). | Open; not established by the signature audit. | Not tested. | Reject this package for normal-security retail integration/distribution. |
| Virtual Audio Driver 25.7.14 | **Failed:** hosted `/kp` audit rejected catalog chain; timestamp and zero files verified, membership checks not reached ([run 46933498200](https://github.com/ozmalabs/ozma/actions/runs/46933498200)). | Open; upstream source license does not by itself establish binary package rights. | Not tested. | Reject this package for normal-security retail integration/distribution. |
| [Thesycon TVirtAudio 2.10](https://thesycon.de/eng/virtual_audiodriver.shtml) | Exact evaluation/production package not obtained; current package signatures and Microsoft policy result unknown. | The vendor says pricing and license agreement are available by inquiry; exact Ozma redistribution terms are not published. | Vendor lists an installer/uninstaller utility, but no Ozma install, update, rollback, or removal test exists. The page lists a free 90-day evaluation, renewable on request. | Priority 1 evaluation candidate; no qualification. |
| [Virtual Audio Streaming SDK](https://www.virtualaudiostreaming.net/sdk-license.html) (SDK version not stated) | The publicly downloadable standalone `VASetup.exe` x64 catalog and INF/SYS membership pass SignTool `/kp` in [run 46976494602](https://github.com/ozmalabs/ozma/actions/runs/46976494602); this is not the separate SDK package. | Vendor says the SDK is required for redistribution; advertised one-time/no-royalty terms are not the complete agreement. | Vendor describes install/uninstall APIs/tools; clean Windows 11 install/update/rollback/removal is untested. | Public standalone driver clears the SignTool x64 check only. SDK remains conditional; no Ozma qualification. |
| Scream 4.0 | Exact release package not inspected or tested under `/kp`; the README's Windows 11 instructions require disabling Secure Boot and enabling test signing for its documented path. | Repository identifies MS-PL; release packaging rights and exact package contents still need review. | Retail-mode install/update/removal not tested. | Reject as an Ozma local endpoint candidate on current evidence. |

Repository packaging inspection on this date found no tracked `.inf`, `.cat`,
`.sys`, or `.cab` files. The reviewed Ozma installer/package paths do not
contain an audio-driver package or install/update/remove integration. This is
a source-tree observation, not evidence about a built artifact outside the
repository. No unqualified candidate has been integrated or installed by
Ozma.

**Next verification step:** obtain Thesycon's current evaluation package and
license text through the normal owner/vendor process (no vendor contact was
made for this review). For VAS, obtain the actual SDK package and license; the
public standalone installer is not evidence of SDK package identity or
redistribution rights. On clean Windows 11 x64 and ARM64 hosts, record exact
package hashes and inspect every driver binary/catalog with Windows SDK
SignTool `/kp`; verify retail Code Integrity with Secure Boot and normal
security settings; review redistribution terms; then test elevated install,
upgrade, rollback, and clean removal. SignTool `/kp` is necessary evidence,
not a substitute for live Code Integrity and lifecycle testing. This changes
the next evaluation target, not any implementation-plan exit gate or the
driver go/no-go.

## Decision summary

Prioritize an evaluation of Thesycon's [TVirtAudio SDK](https://thesycon.de/eng/virtual_audiodriver.shtml)
as the best documented technical fit so far, with Virtual Audio Streaming's
[SDK](https://www.virtualaudiostreaming.net/sdk-license.html) as a second
commercial candidate. Their vendor pages describe OEM virtual endpoints and
application-controlled audio paths, but neither establishes retail Code
Integrity acceptance, exact package signatures, or Ozma's redistribution
rights. Do not integrate or distribute either candidate until those are
verified on a Windows host under normal security settings and the SDK terms are
reviewed.

Keep the [Virtual Audio Driver](https://github.com/VirtualDrivers/Virtual-Audio-Driver)
and [VDC 25.7.23 bundle](#separate-bundled-candidate-virtual-driver-control-25723)
as lower-priority alternatives. Their current candidate packages remain on
hold pending Windows verification and binary redistribution review. If the
commercial SDKs cannot satisfy those gates, evaluate a commercial arrangement
for VB-Audio Matrix's VAIO endpoints or scope an Ozma-maintained Sysvad-derived
driver. Keep route policy and application mixing in Ozma's user-mode service
whichever endpoint provider is selected.

## Candidate comparison

| Candidate | Relevant capabilities | License and distribution | Assessment |
|---|---|---|---|
| **VirtualDrivers/Virtual-Audio-Driver** | Exposes a virtual speaker and microphone endpoint. Its README claims Windows 10 build 1903+ and Windows 11, x64 tested and ARM64, with formats up to 192 kHz / 32-bit. The inspected `25.7.14` package contains an AMD64 SYS and an INF decorated for `NTamd64.10.0...22000`; it does not substantiate the broader README platform claims. The [release](https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases/tag/25.7.14) is labeled “Signed” and names SignPath.io and the SignPath Foundation, while the README warns that the beta requires test signing. | Repository says its original code is MIT and Microsoft sample-derived code is MS-PL. Inspect notices for source changes and the exact release package before redistribution. Neither the release label nor the certificate note proves Microsoft Hardware Dev Center signing, retail-mode Code Integrity acceptance, Windows certification, or a clean install with normal security settings. | **Evaluation only; hold integration/distribution.** Reconsider only after exact package signature inspection and clean retail-mode installation. |
| **Virtual Driver Control bundle 25.7.23** | Portable VDC control application bundles a newer signed-claimed VAD. The packaged VAD is AMD64-only, `DriverVer 07/14/2025,23.44.14.151`, and INF-decorated for Windows build 22000. The companion ARM64 package is VDD, not VAD. See the separate asset/hash audit below. | Release-era VDC source has an MIT license and VAD source has MIT plus Microsoft sample-derived MS-PL components. The signed release binary and signed VAD package need separate provenance and redistribution review; the old app source uses bundled DevCon install/remove and does not hash-check the VAD files. | **Rejected for Ozma's normal-security retail release path.** The hosted Windows SDK SignTool `/kp` audit failed the catalog policy-chain check; keep this candidate out of integration and packaging. |
| **Thesycon TVirtAudio SDK 2.10** | Vendor documents programmable virtual render and capture endpoints, a private user-mode API, internal arbitrary channel routing/mixing, peak meters, multiple channels, and an installer/uninstaller utility intended for integration. It supports Windows 11 x64/ARM64, Windows 10 x64 1803+, and Server 2019+. It does not route across mixer clock domains or do sample-rate conversion. | Vendor offers a 90-day evaluation; prices and license terms are available on request. Kernel driver packages and API headers are included; driver source is separately licensed on request. ASIO support is optional and separately licensed. The page does not state what signing chain ships with the current binaries or what redistribution rights the standard SDK license grants. | **Priority 1 commercial evaluation.** Strongest published fit for Ozma's local endpoint and mixer requirements; still HOLD pending exact package signature/kernel-policy verification, retail install, API integration test, and signed redistribution terms. |
| **Virtual Audio Streaming SDK** | Vendor says its SDK can install/uninstall virtual sound-card drivers, control them through a DLL, record separate streams, and change system default playback/recording devices. It claims Windows XP through 11 and 32-/64-bit support, with audio formats up to 24-bit/192 kHz. The page does not document endpoint counts, channel-routing topology, default-change API mechanism, or current Windows 11 driver architecture. | The vendor advertises SDK redistribution, a one-time fee, and no royalties. Exact license text, package provenance, source availability, driver signing chain, and Windows retail Code Integrity behavior are not established by the licensing page. The advertised default-device changer must not be assumed to use a documented public Windows API. | **Priority 2 commercial evaluation.** Potentially addresses virtual endpoints and default-change workarounds; first verify the exact driver on current Windows 11 with Secure Boot/normal Code Integrity enabled and review the signed SDK redistribution contract. |
| **VB-Audio Matrix / VAIO** | Matrix documents a real-time routing matrix and virtual I/O with up to eight playback and eight recording endpoints, each up to eight channels. VAIO is documented for MME, WASAPI, DirectX, and KS applications. | Proprietary product with vendor licensing. VB-Audio's licensing page requires a license for redistribution/resale and gives conditions for donationware distribution; Matrix is included in its list of products requiring a purchased license. | **Feature benchmark or commercial inquiry.** Do not assume the driver can be separated from Matrix or bundled with Ozma without a written vendor agreement. |
| **VB-CABLE** | A single virtual cable forwards audio sent to its playback side to its recording side. It can demonstrate a basic app-to-app path but is not a configurable multi-endpoint graph. | Vendor distribution conditions apply. VB-Audio says the A+B and C+D products cannot be redistributed or bundled; standard VB-CABLE has attribution/donationware requirements. | **Fallback for local experiments only.** Not Ozma's built-in graph provider. |
| **Scream 4.0** | Sysvad-derived virtual network sound card. The [4.0 release](https://github.com/duncanthrax/scream/releases/tag/4.0) labels its installer package x64/x86/arm64; the [README](https://github.com/duncanthrax/scream#download-and-install) says audio is published as network PCM multicast. The package files, hashes, INF decorations, and signatures have not been independently inspected. | The repository identifies the driver as MS-PL and says the build is based on Microsoft's MSVAD sample. The README calls its release builds signed, but its Windows 11 install section says the bundled DevCon path is incompatible and directs users to disable Secure Boot and enable test-signing. That documented path does not establish retail Code Integrity acceptance. | **Reject as the reusable Ozma endpoint.** It is designed for network audio, not a local Ozma render/capture transport, and its documented Windows 11 install path requires weakened security settings. Reconsider only if an exact package passes kernel-policy verification and clean retail-mode install, and a local transport integration is demonstrated. |
| **Microsoft Sysvad sample** | Microsoft sample code demonstrates virtual WDM audio endpoints and is an appropriate source for a custom driver. | Sample code is MS-PL. It is a development sample, not a ready-to-ship Ozma driver; the sample deployment guide uses test-signing, and its documented virtual loopback behavior simulates audio rather than implementing Ozma's routing graph. | **Custom-driver fallback only.** Requires implementation, validation, Microsoft signing, and an ongoing maintenance owner. |

### Sources

- Virtual Audio Driver [README and compatibility](https://github.com/VirtualDrivers/Virtual-Audio-Driver), [license](https://github.com/VirtualDrivers/Virtual-Audio-Driver/blob/main/LICENSE), [third-party notices](https://github.com/VirtualDrivers/Virtual-Audio-Driver/blob/main/THIRD_PARTY_NOTICES.md), and [releases](https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases).
- Virtual Driver Control's [driver lifecycle and audio notes](https://github.com/VirtualDrivers/Virtual-Driver-Control/blob/main/VirtualDriverControl/README.md) describe its own installer integration and claim support for one to four speaker/microphone pairs. This is useful evidence for a possible integration path, but does not establish that Ozma can redistribute the package or that its behavior is qualified for Ozma.
- Thesycon [TVirtAudio SDK](https://thesycon.de/eng/virtual_audiodriver.shtml) describes the virtual endpoints, internal mixer, installer utility, platform matrix, 90-day evaluation, and separate source/ASIO licensing. Signing and Ozma redistribution terms are not published on that page.
- Virtual Audio Streaming [SDK license page](https://www.virtualaudiostreaming.net/sdk-license.html) describes its vendor-claimed redistribution rights, device-control API, format/platform claims, and default-device changer. It does not establish how that changer works or whether its current packages pass retail kernel policy.
- VB-Audio [Matrix specifications](https://vb-audio.com/Matrix/index.htm), [VAIO manual](https://vb-audio.com/Matrix/VBMatrix_UserManual.pdf#page=19), [VB-CABLE overview](https://vb-audio.com/Cable/), and [licensing terms](https://vb-audio.com/Services/licensing.htm).
- Scream [README](https://github.com/duncanthrax/scream), [4.0 release page](https://github.com/duncanthrax/scream/releases/tag/4.0), and [MS-PL license](https://github.com/duncanthrax/scream/blob/master/LICENSE).
- Microsoft [SYSVAD sample overview](https://learn.microsoft.com/en-us/windows-hardware/drivers/audio/sample-audio-drivers) and [sample deployment guide](https://learn.microsoft.com/en-us/samples/microsoft/windows-driver-samples/sysvad-virtual-audio-device-driver-sample/).
- Microsoft [driver code-signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs), [attestation signing](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation), and [certificate deprecation notice](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/deprecation-of-software-publisher-certificates-and-commercial-release-certificates).

## Signing and distribution constraints

Windows driver signing must be assessed separately from an ordinary Authenticode
signature on a release archive or installer. Current Microsoft guidance says
kernel-mode drivers for supported retail Windows versions must meet the
Windows Hardware Dev Center signing policy; Hardware Dev Center submissions
require an EV certificate associated with the Hardware Developer Program.
Attestation signing and WHCP/HLK signing have different purposes and release
properties. Cross-signing is no longer an acceptable path for new drivers.

### Current Virtual Audio Driver evidence

The upstream [README](https://github.com/VirtualDrivers/Virtual-Audio-Driver#readme)
states that the software is in beta and requires test signing. Its installation
section describes test signing as optional for a test-signed driver and says a
production-signed driver can skip that step; this is general guidance, not
evidence that the current release is production signed. The [25.7.14 release
page](https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases/tag/25.7.14)
labels the release “Signed” and attributes signing to SignPath.io with a
SignPath Foundation certificate.

#### 25.7.14 published asset inspection — 2026-12-02

The [release page](https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases/tag/25.7.14)
points to [commit `191d307`](https://github.com/VirtualDrivers/Virtual-Audio-Driver/commit/191d307). Its [GitHub release API metadata](https://api.github.com/repos/VirtualDrivers/Virtual-Audio-Driver/releases/tags/25.7.14)
lists one uploaded binary asset (in addition to GitHub-generated source archives),
[`Virtual.Audio.Driver.Signed.-.25.7.14.zip`](https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases/download/25.7.14/Virtual.Audio.Driver.Signed.-.25.7.14.zip),
size 50,999 bytes, with GitHub's SHA-256 digest
`dd10560994de65a7e587fb8b93c0d7e9838292d9c3566a0976c2786d727292bd`. A local
download produced the same archive hash. The ZIP contains these three files
(SHA-256 hashes are of the extracted file bytes):

| Archive path | Size | SHA-256 | What inspection established |
|---|---:|---|---|
| `Virtual Audio Driver/VirtualAudioDriver.sys` | 74,552 bytes | `646317270884b1052219a1f97c9d455f07dc7ff92beaecf9b79bcbbb855dde7a` | PE32+ AMD64 (`Machine=0x8664`); the PE security directory is non-empty and contains a PKCS#7 Authenticode structure. The embedded certificate set names SignPath Foundation, GlobalSign GCC R45 CodeSigning CA 2020, and GlobalSign Code Signing Root R45. |
| `Virtual Audio Driver/virtualaudiodriver.cat` | 14,122 bytes | `f741cf334fadc0d3d6532b40500375d940dc39be3e0d7c4b9701818ed848f9dd` | DER-encoded PKCS#7 SignedData; its embedded certificate set names the same SignPath Foundation and GlobalSign certificates. |
| `Virtual Audio Driver/VirtualAudioDriver.inf` | 14,822 bytes | `6f6cc136628ce881de12156a96e70b3b27a991cc52561d79d2f6e7d13df8233e` | UTF-16LE INF declares `DriverVer = 05/16/2025,4.57.21.655`, `CatalogFile = VirtualAudioDriver.cat`, and `NTamd64.10.0...22000`. No ARM64-decorated model section was found in this INF. |

These are artifact inventory and hash observations, not signature-verification
results. A follow-up inspection on 2026-12-02 used only tools already installed
on the audit host (curl, unzip, sha256sum, Python's standard library, `file`,
and OpenSSL 4.1.0):

- `curl -L --fail --silent --show-error https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases/download/25.7.14/Virtual.Audio.Driver.Signed.-.25.7.14.zip -o /tmp/Virtual.Audio.Driver.Signed.-.25.7.14.zip`
  followed by `sha256sum` reproduced the published archive digest above.
- `sha256sum /tmp/Virtual.Audio.Driver.Signed.-.25.7.14.zip` returned
  `dd10560994de65a7e587fb8b93c0d7e9838292d9c3566a0976c2786d727292bd`.
  `unzip -l /tmp/Virtual.Audio.Driver.Signed.-.25.7.14.zip` confirmed the
  SYS/CAT/INF package contents. `file` identified the
  CAT as DER-encoded PKCS#7 SignedData and the SYS as PE32+ x86-64.
- A short Python standard-library PE-header reader extracted the SYS
  `WIN_CERTIFICATE` payload using the PE security directory. Its length is
  12,088 bytes, revision `0x0200`, type `0x0002`; `file` identifies the
  extracted payload as DER-encoded PKCS#7 SignedData.
- `openssl pkcs7 -inform DER -in '/tmp/vad-25.7.14/Virtual Audio Driver/virtualaudiodriver.cat' -print_certs`
  and the same command on the extracted SYS signature enumerated three
  embedded certificates: SignPath Foundation, GlobalSign GCC R45 CodeSigning
  CA 2020, and GlobalSign Code Signing Root R45. This lists certificate
  material; it does not verify the package signature or establish chain trust.
- `openssl cms -verify -inform DER -in '/tmp/vad-25.7.14/Virtual Audio Driver/virtualaudiodriver.cat' -noverify -out /tmp/verified-content.bin`
  and the same command with `/tmp/vad-25.7.14/sys-signature.der` as input
  failed with an ASN.1 parse error at
  `CMS_EncapsulatedContentInfo.eContent` (`wrong tag`). Thus no
  cryptographic signature-validity result was obtained, even without chain
  verification. `openssl asn1parse` can walk the catalog's ASN.1 structure,
  but that is not a signature check.

`signtool`, `inf2cat`, and `osslsigncode` were not installed. No available tool
on this host verified that the INF/SYS hashes are members of this catalog.
Catalog membership, certificate-chain trust, timestamp validity, revocation
status, and Windows Code Integrity acceptance therefore remain unresolved.
The INF's `CatalogFile` directive identifies a catalog filename but does not
prove that the catalog covers these exact files. A Windows host with the
Windows SDK signing tools is still required to verify the exact package and
its catalog relationship under kernel policy.

The inspected SYS is AMD64 and the INF selects an `NTamd64` Windows
build-22000 section. This package evidence does not substantiate the README's
Windows 10 1903+ or ARM64 compatibility claims. No driver was installed.

#### Hosted Windows kernel-policy audit — 2026-12-03

The manually dispatched [Windows audit run 46933498200](https://github.com/ozmalabs/ozma/actions/runs/46933498200)
downloaded the pinned 25.7.14 ZIP and verified its SHA-256 against the
published digest. Windows SDK SignTool found the catalog signature and
verified its timestamp, but `/kp` rejected the catalog because its signing
certificate chain does not reach a Microsoft Root Cert. The SignPath
Foundation / GlobalSign chain therefore fails Ozma's normal-security retail
kernel-policy gate. SignTool reported zero files successfully verified; the
INF/SYS catalog-membership checks did not run after catalog verification
failed. The uploaded `windows-audio-driver-package-audit-25714` JSON artifact
contains the failure output. This rejects 25.7.14 for normal-security retail
release and integration/packaging. It does not establish install behavior,
redistribution rights, WHQL status, revocation state, or OS compatibility.

### Scream 4.0 candidate review — 2026-12-03

The upstream [release page](https://github.com/duncanthrax/scream/releases/tag/4.0)
lists an installer package labeled for x64, x86, and ARM64. The upstream
[README](https://github.com/duncanthrax/scream#download-and-install) claims
signed builds for Windows 10 on those architectures, but this review did not
download or verify the 4.0 release assets. The release title and README are
claims, not package-signature or supported-Windows evidence. In particular,
the same README's Windows 11 instructions state that the bundled `devcon-x64`
installer is incompatible and direct users to disable Secure Boot and enable
test-signing before installing with `pnputil`. This does not satisfy Ozma's
normal-security retail installation gate. Microsoft's [kernel-mode signing
policy](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/kernel-mode-code-signing-policy--windows-vista-and-later-)
states that new kernel drivers on Windows 10 version 1607 and later need
Hardware Dev Center signing, subject to listed exceptions; exceptions such as
disabling Secure Boot are not an Ozma release path.

The repository describes Scream as a virtual sound card that sends playback
over network PCM multicast, with a separate receiver, and says it is derived
from Microsoft's MSVAD sample under MS-PL ([README](https://github.com/duncanthrax/scream),
[license](https://github.com/duncanthrax/scream/blob/master/LICENSE)). The
release page currently labels 4.0 as x64/x86/arm64, but exact package
architecture, INF decorations, catalog membership, signature trust, and
clean Windows 11 installation were not checked. Even if the package proves
retail-signed, the documented network transport does not provide Ozma's local
render-and-capture endpoint transport; using it would require replacing or
extending the driver/transport design. **Decision: reject Scream as the
reusable Ozma endpoint for now; do not integrate or redistribute it.**

### Separate bundled candidate: Virtual Driver Control 25.7.23

The [Virtual Display Driver 25.7.23 release](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/tag/25.7.23)
is a distinct package candidate from the `Virtual-Audio-Driver` 25.7.14
release above. Its release notes describe a portable Virtual Driver Control
application and say it includes a signed Virtual Audio Driver. The GitHub
[release API metadata](https://api.github.com/repos/VirtualDrivers/Virtual-Display-Driver/releases/tags/25.7.23)
lists these assets and SHA-256 digests:

| Asset | Size | Published SHA-256 | Audit result |
|---|---:|---|---|
| `VDD.Control.25.7.23.zip` | 71,225,903 bytes | `a701f2272e9fcf382849b24f913c6dd07597b3b1116525f2e90182f019609154` | Downloaded and matched the API digest. Contains the portable x64 `VDD Control.exe`, its PDB, dependencies, x64 VDD files, an ARM64 VDD package, and the x64 VAD package. |
| `VirtualAudioDriver-x86.Driver.Only.zip` | 51,004 bytes | `ad5c773deabe850fac89bafb4a62ded266fe6069aa07fc6f61c154e7fcb1a825` | Downloaded and matched the API digest. Contains only the VAD SYS/CAT/INF package; extracted files byte-match the copies in the full VDC ZIP. |
| `VirtualDisplayDriver-ARM64.Driver.Only.zip` | 129,547 bytes | `dcd487161469c726bab60f174a7e7f70ee02afd437cad0d5c0e6755953de5a25` | VDD package only; it does not supply an ARM64 VAD. |
| `VirtualDisplayDriver-x86.Driver.Only.zip` | 132,118 bytes | `e24210692b442b39af763536330ce78b423f19342b7a7792c26de3944e418b3a` | VDD package only. |

The VAD files in both downloaded assets have these extracted-byte hashes:

| File | Size | SHA-256 | Inspection |
|---|---:|---|---|
| `VirtualAudioDriver.inf` | 14,824 bytes | `6602076c5691a702e1ef0d11d44930282b9e9a5249b66f03a2e093a31e1c74cf` | UTF-16LE; `DriverVer = 07/14/2025,23.44.14.151`; catalog is `VirtualAudioDriver.cat`; model section is `NTamd64.10.0...22000`. |
| `VirtualAudioDriver.sys` | 75,120 bytes | `8f2dc680b0d218a18923f56d0b51d43729105072d4676436eb4b697fdfbb9af3` | PE32+ AMD64 (`Machine=0x8664`); has an embedded PKCS#7 signature structure. |
| `virtualaudiodriver.cat` | 14,356 bytes | `75366382f49cd744a717e6fac675495d6b634fe78f439f1fbbddcf716ed65199` | DER PKCS#7 SignedData; embedded certificate set names SignPath Foundation and GlobalSign GCC R45 CodeSigning CA 2020 / Root R45. |

The VDC executable is 64-bit AMD64 and hashes to
`cc6ff00c23e0e62a45efb7ed59fc83ab0e7f8b0feab3e4c76203f360e5de2f0f`. Its
embedded certificate set names the same SignPath Foundation and GlobalSign
certificates as the VAD package. This establishes that signature structures
and certificate material are present, not that the signatures or catalog
membership cryptographically verify. OpenSSL 4.1.0 could enumerate the embedded
certificates, but `openssl cms -verify -inform DER -noverify` failed with an
ASN.1 `eContent` parse error for the VAD SYS signature and catalog. `signtool`
is unavailable on this audit host; use the Windows SDK verifier added below
on Windows and retain its JSON report.

#### Installer and source boundary

The [25.7.23 release notes](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/tag/25.7.23)
call the VDC application officially signed and the bundled VAD signed. The
[current VDC README](https://github.com/VirtualDrivers/Virtual-Driver-Control/blob/main/VirtualDriverControl/README.md)
describes a later application generation that checksum-verifies downloaded
packages, installs via an elevated PowerShell script (`pnputil` and SetupAPI),
and removes devices and driver packages. Do not project that current README's
implementation details onto the archived 25.7.23 executable without matching
source or binary evidence.

The release-era [VDC source commit `23a0782`](https://github.com/VirtualDrivers/Virtual-Driver-Control/commit/23a0782a8a3c9e3d77633a052183919b0c5c651f)
has an MIT `LICENSE`; its contemporaneous [`MainWindow.cs`](https://github.com/VirtualDrivers/Virtual-Driver-Control/blob/23a0782a8a3c9e3d77633a052183919b0c5c651f/VDD%20Control/VDD%20Control/MainWindow.cs#L3976)
checks for the bundled INF/SYS/CAT and invokes bundled `devcon.exe` to install the x64 VAD as
`ROOT\VirtualAudioDriver`. Its uninstall path calls `devcon remove` for the
root hardware ID. The code does not hash-check those bundled driver files
before install, and this source commit does not prove a reproducible build or
exact provenance for the signed executable in the release ZIP. The
[Virtual Audio Driver source at commit `0c4baf9`](https://github.com/VirtualDrivers/Virtual-Audio-Driver/commit/0c4baf93d5da6dacff738d95da2100143101a8af)
also has an MIT `LICENSE`; the upstream repository identifies Microsoft
sample-derived components as MS-PL, so inspect applicable notices for the
specific source and binary before redistribution. The MIT license may permit
binary redistribution when its notice conditions are met, but exact release
binary-to-source provenance and all third-party notice obligations have not
been established. Neither source license transfers or authorizes reuse of the
SignPath-issued signatures.

#### Decision

This bundle improves the candidate evidence: it offers a newer VAD package,
exact matching release checksums, a separate VAD-only asset, and a visible
install/uninstall path in the contemporaneous control app. It does **not**
qualify the package. The inspected VAD remains
AMD64-only in this release, with an INF decorated for Windows build 22000;
the companion's ARM64 asset is for VDD, not VAD. Neither the release wording,
embedded certificate list, nor current README proves Microsoft Hardware Dev
Center submission/signing, retail-mode Code Integrity acceptance, valid
signatures/catalog membership, or clean installation with normal security
settings. **Decision: reject this exact VAD package for Ozma's normal-security
retail release path and do not integrate or package it.**

#### Hosted kernel-policy signature audit — 2026-12-02

The manual [Windows driver package audit workflow](https://github.com/ozmalabs/ozma/actions/runs/46933265018)
used Windows SDK SignTool on the pinned release 25.7.23 VAD-only archive. Its
archive SHA-256 matched the expected pinned digest. SignTool's `/kp` check
failed at the catalog signature with `SignTool Error: Signing Cert does not
chain to a Microsoft Root Cert.` The workflow uploaded the JSON report as the
`windows-audio-driver-package-audit` artifact. This is a negative result for
the tested package and supports rejecting it for Ozma's normal-security retail
path.

The run checked the pinned archive hash and SignTool signature, policy-chain,
and catalog scope only. It did not test installation, redistribution rights,
WHQL certification, or OS compatibility; it is not evidence about other VAD
releases. The 25.7.23 package remains out of integration and packaging.
Continue evaluating Thesycon and other commercial candidates against their
exact packages and terms, and keep the Sysvad-derived driver decision gate
open if no reusable candidate passes.

### Commercial OEM SDK review — 2026-12-03

#### Thesycon TVirtAudio SDK 2.10 — priority evaluation candidate

Thesycon's [vendor page](https://thesycon.de/eng/virtual_audiodriver.shtml)
describes a software-only OEM SDK that creates standard Windows render and
capture endpoints and exposes a private user-mode API for connecting them to an
internal mixer. The page claims arbitrary input-to-output channel routing,
multiple endpoint channels, peak meters, and a driver installer/uninstaller
that can be integrated into an enclosing application's installer. This is the
closest published architecture to Ozma's desired local virtual endpoints with
all route policy and UI in Ozma's user-mode service.

The same vendor page lists Windows 11 x64 and ARM64, Windows 10 x64 version
1803+, and Windows Server 2019+; its current version is 2.10. It offers a
90-day evaluation that can be renewed on request. The SDK page says the package
includes kernel driver binaries, API headers, documentation, sample C++ code,
and an installer utility. It says source for the driver is available on request
under a separate license, and ASIO support requires a separate license. Prices
and SDK license terms are not published there. These are current vendor-page
claims, not independent compatibility or packaging tests.

The [official demo request form](https://thesycon.de/eng/virtual_audiodriver_select.php)
is the only published route to request the evaluation or price/license
conditions; no direct package download is published. It asks for company and
business contact details, and states that licenses are only available to
hardware or software manufacturers. Ozma therefore needs an authorized company
owner to request and receive the package and written terms before the exact
driver can be audited. No request has been submitted as part of this review.

Two technical constraints need an explicit design decision: TVirtAudio does
not route between mixer instances/clock domains and does not perform sample
rate conversion. Ozma would need to use one mixer clock domain per connected
route set or do resampling/clock management in its own user-mode graph. The
vendor page does not say whether its API is directly consumable from Rust; plan
for a small C++ FFI bridge or helper process until the evaluation proves
otherwise.

The page does not identify the signing chain on the evaluation or production
driver packages, establish Microsoft Hardware Dev Center submission, or state
the exact OEM binary redistribution rights. **Decision: prioritize a paid or
evaluation SDK review, but keep integration/distribution on HOLD pending the
vendor-supplied package and written terms.** Before adopting it, obtain the
exact target-architecture package and license text,
verify the `.sys`/`.cat`/INF with Windows SDK SignTool under kernel policy, and
install/remove it on clean retail Windows 11 x64 and ARM64 systems with Secure
Boot and normal Code Integrity settings. Then prove endpoint creation,
multi-client routing, channel formats, hot-plug, sleep/resume, update,
rollback, and C++ API behavior through an Ozma bridge. Preserve the evaluation
and install reports with the release candidate.

#### Virtual Audio Streaming SDK — secondary candidate

The vendor's [SDK licensing page](https://www.virtualaudiostreaming.net/sdk-license.html)
claims that the SDK lets an application install and remove virtual sound-card
drivers, control them through a standard DLL, redistribute the SDK, and change
the system's default playback/recording device. It advertises Windows XP
through 11, 32- and 64-bit systems, up to 24-bit audio, and a one-time fee
without royalties. Its page writes the format limit as “192Kbps,” so the rate
unit is unclear. The page also claims that its driver can record separate
audio streams. None of those claims was independently tested.

The page does not document endpoint topology or limits, the underlying default
device change mechanism, current package architecture/INF decorations, signer
and catalog provenance, Windows retail Code Integrity acceptance, source
availability, or a complete license agreement. In particular, the advertised
default-device changer must not be treated as a supported public Windows API
or as an Ozma workaround until the vendor identifies its mechanism and it is
shown to work on supported Windows builds without weakened security settings.
**Decision: keep as priority 2 for comparison**; request exact packages and
written license/signing details only after or alongside the TVirtAudio
evaluation. Do not use its default changer in production without a documented
and supportable mechanism.

##### Public product and evaluation limitations — 2026-12-03

The vendor's [product page](https://www.virtualaudiostreaming.net/) lists the
current standalone application as version 4.2, updated 2023-03-06, and claims
Windows 11 support and a Microsoft-signed virtual sound-card driver. Its
[FAQ](https://www.virtualaudiostreaming.net/faq.html) says versions 1.5 and
later have a digitally signed driver, but does not identify the signer, catalog,
INF decoration, current package hash, or retail kernel-policy result. These
statements do not qualify the SDK's exact redistributable package.

The FAQ also says the trial inserts spoken trial notices and can accumulate
latency over time, so it cannot be used for meaningful latency or audio-quality
qualification. The vendor's [multiple-instance guide](https://www.virtualaudiostreaming.net/create-multiple-instances-of-virtual-sound-card.html)
says the default setup installs one virtual card/cable and mixes streams sent
to it; separate cards require an elevated `devsetup` invocation, and removing
the identical-name restriction requires a vendor-supplied file for paid users.
This raises additional installer elevation, per-app isolation, and stable
endpoint-identity questions for Ozma. **Updated decision: retain only as a
conditional comparison candidate.** Before any integration decision, obtain
the exact SDK package, verify its current driver under kernel policy, identify
the default-device API mechanism, and test independent app routing and
multi-instance lifecycle on retail Windows. The vendor's general Microsoft
signature claim is not a substitute for those checks.

##### Public standalone installer signature audit — 2026-12-03

The official [product page](https://www.virtualaudiostreaming.net/) links to a
public [standalone installer](https://www.virtualaudiostreaming.net/software/VASetup.exe)
and advertises application version 4.2 updated 2023-03-06. The retrieved
installer was 3,391,400 bytes with SHA-256
`bff4a6b99ac3dd60a2d0ed345c022726b17ec5f007f4d843a577fd216466daa3`. It was
opened without running setup, using pinned innoextract 1.9. The extracted setup
metadata reports version 4.0.0.0 and the INF has `DriverVer = 02/01/2011,
1.0.0.0`, so the public product version does not identify the bundled driver's
version.

The manual [Windows package audit run 46976494602](https://github.com/ozmalabs/ozma/actions/runs/46976494602)
used Windows SDK SignTool 10.0.26100 on a Windows Server 2022 runner. For the
AMD64 package, `signtool verify /kp /v` passed for `vasdevicex64.cat`, and
`/kp /v /c vasdevicex64.cat` passed for both the INF and SYS membership. The
catalog chain names Hefei GreenXin Technology Co. Ltd. → VeriSign Class 3 Code
Signing 2010 CA, with a Microsoft Code Verification Root cross-certificate;
its timestamp is 2011-02-01. The JSON artifact
`windows-audio-driver-package-audit-vas-public` records the exact INF, SYS,
and catalog hashes and command results. The first workflow job was marked
failed because it also tested the x86 catalog against the INF/SYS; those files
are absent from that catalog. The corrected x64-only job succeeded in
[run 46977033716](https://github.com/ozmalabs/ozma/actions/runs/46977033716/job/143807315837).
The overall workflow remains failed because the VAD 25.7.23 and 25.7.14 jobs
reject their respective packages under `/kp`, matching the existing audit
findings; the VAS x64 job itself passed.

This is a positive `/kp` result for these exact publicly downloadable x64
files, not proof of current Windows retail Code Integrity loading or
installation. The standalone trial is not the separate SDK package. The
vendor's [SDK license page](https://www.virtualaudiostreaming.net/sdk-license.html)
says the SDK is required to redistribute the virtual sound card; Ozma has no
reviewed license or redistribution permission. Its installer, current-OS
compatibility, clean installation, upgrade, rollback, removal, routing
behavior, and ARM64 support have not been qualified. Do not integrate this
package based on the catalog result alone.

#### Effect on the driver go/no-go

These OEM SDKs materially improve the candidate list: Ozma can test an existing
commercial virtual-endpoint/mixer stack before funding a custom Sysvad-derived
driver. They do not pass the release gates on published claims alone. The
recommended decision order is: (1) evaluate TVirtAudio against Ozma's local
endpoint and graph requirements; (2) compare Virtual Audio Streaming only if
its signing, default-change mechanism, and redistribution terms are made
verifiable; (3) proceed to the existing VB-Audio commercial inquiry or a
custom-driver estimate if neither SDK meets the requirements. Do not change
the Windows implementation-plan exit gates until exact package trust,
redistribution, clean install/update/removal, and end-to-end audio behavior
are evidenced.

#### Custom Sysvad-derived driver cost model — planning estimate

Use this fallback estimate only if no reusable candidate passes its technical,
signing, and redistribution gates. Scope assumed here is a Windows 11 endpoint-
only driver derived from Sysvad/PortCls, with one multi-client render endpoint
and one capture endpoint, x64 and ARM64 packages, no ASIO, and all routing,
mixing, and policy in Ozma's user-mode service. This is an internal planning
inference, not a vendor quote or a commitment to build.

**Known external requirements and published prices (checked 2026-12-03):**

- Microsoft requires an EV code-signing certificate to register the Windows
  Hardware Developer Program account used for attestation or WHCP submissions.
  Registration also requires an organization account, a legal contact with
  signing authority, and acceptance of program agreements. Microsoft's
  registration and signing pages reviewed here publish no fixed program
  enrollment or per-submission fee; treat those costs as **unknown**, not zero.
  The EV certificate is a prerequisite for account registration, not the key
  that must sign every driver package. See Microsoft's [Hardware Developer
  Program registration instructions](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/register-for-the-hardware-program)
  and [driver signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs).
- DigiCert's current public EV code-signing prices are **US$972/year** for an
  own-token or HSM option, **US$1,116/year** with a supplied USB token, and
  **US$1,272/year** with KeyLocker cloud signing. These are 12-month
  subscriptions, subject to change, before tax and currency conversion; this is
  a price reference, not a vendor recommendation or quote. See [DigiCert's
  certificate comparison](https://www.digicert.com/signing/compare-code-signing-certificates).
- Microsoft provides Windows HLK downloads and requires the appropriate kit
  and playlist for WHCP certification. The reviewed HLK documentation lists
  downloads but no toolkit/license price, so no cash amount is asserted here.
  Budget Windows 11 x64 and ARM64 test machines, target audio devices, storage,
  and engineering time separately. HLK is a qualification tool; it does not
  replace real audio-path and lifecycle testing. See the [Windows HLK
  overview](https://learn.microsoft.com/en-us/windows-hardware/test/hlk/).

| Stage | Effort estimate | Included work |
|---|---:|---|
| Technical proof | 12–24 engineer-weeks | Sysvad/PortCls bring-up, multi-client render and capture endpoints, minimal bounded user-mode transport, development signing loop, and basic format, latency, endpoint-removal, and reconnect checks. This is a development proof, not a retail package. |
| Retail-ready release after proof | 36–72 additional engineer-weeks | Production endpoint behavior, x64/ARM64 builds and INF/catalog packages, security review, installer elevation and recovery, clean install/update/rollback/removal, CI submission/signing workflow, applicable HLK runs, hardware/app matrix, diagnostics, release documentation, and defect-fix cycles. |
| Ongoing maintenance | 10–26 engineer-weeks/year | WDK/Windows updates, signing submissions, regression matrix, installer/security fixes, and support. Re-estimate once the supported Windows/device matrix is set. |

At one experienced Windows audio/kernel engineer, the first two stages are
about 48–96 engineer-weeks, or roughly 12–24 engineer-months using four-week
months. Two engineers may shorten elapsed time, but driver bring-up, hardware
qualification, and signing/submission waits are not fully parallelizable.
The range assumes a technically experienced owner and excludes engineering
labor rates, purchased test hardware, external certification-lab services,
consulting, paid signing automation, ASIO, and support for Windows versions
other than Windows 11. Route realization, arbitrary app-to-app graph policy,
DSP, resampling, and drift correction remain user-mode work and are not
included in the driver estimate.

HLK/WHCP qualification scope can increase the total beyond this range if the
selected product claim or distribution path requires broader certification
coverage. Microsoft distinguishes attestation signing from WHCP/HLK
certification; select the submission path before funding the release stage.
These ranges are a go/no-go funding envelope, not a delivery promise. Before
implementation, confirm the Hardware Developer Program fees/terms, current EV
quote, kit terms, test-hardware budget, signing path, and a named long-term
driver owner.

### Repeatable package verification

Ozma now has [`tools/verify-windows-audio-driver-package.ps1`](../../tools/verify-windows-audio-driver-package.ps1)
to collect repeatable Windows SDK `SignTool` evidence for one driver package.
Run it from an elevated or non-elevated PowerShell session on a Windows audit
host with the Windows SDK `signtool.exe` available:

```powershell
./tools/verify-windows-audio-driver-package.ps1 `
  -PackageDirectory 'C:\audit\Virtual Audio Driver' `
  -ReportPath 'C:\audit\vad-signature-report.json'
```

The script requires exactly one INF and one catalog name, verifies the catalog
under kernel-mode signing policy, checks that the INF and every discovered SYS
are members of that catalog under the same policy, and records SHA-256 hashes,
SignTool output, OS version, and process architecture in JSON. It fails closed
when the package contains multiple INF/catalog variants; audit each target
architecture/build package separately. The JSON report is evidence to review
and retain with the release candidate, not a trust decision by itself. It does
not prove Microsoft Hardware Dev Center provenance, redistribution rights,
catalog membership for non-INF/SYS payloads, successful installation, or
acceptance across Windows versions. `pnputil` install/remove exercises and a
clean retail-mode reboot remain separate gates.

### Installer rollback constraint

Treat rollback as a product-level recovery flow, not as the inverse of
`pnputil /add-driver`. Microsoft documents `/add-driver <inf> /install` as
staging a package and installing/updating matching devices, but says PnPUtil
does not force a package onto a device when it is not the highest-ranked
match. `/delete-driver <oem#.inf> /uninstall` removes a package from devices
and the Driver Store; `/force` can remove a package even while devices use it.
Those commands are useful test tools, but neither guarantees that an older
known-good audio driver is active again or that its endpoints return.

For each proposed Ozma installer candidate, retain the exact previous package
and its hash until an update has passed endpoint and reboot checks. Test the
installer's documented recovery path on a disposable clean Windows image:
install version A, record the Driver Store identity and endpoint IDs, update
to B, induce an update failure, restore A using the installer-supported
procedure, and verify the loaded driver version and endpoint behavior after a
reboot. Separately test full removal, including whether endpoint devices and
package-store entries are gone. Record the before/after `pnputil /enum-drivers`
and device inventory, installer logs, exit status, and reboot requirement.
Do not use `/force` as a normal rollback or uninstall step without a tested
recovery procedure. These are proposed qualification steps; no Ozma installer
or driver package is currently available to run them.

Microsoft references: [PnPUtil command syntax](https://learn.microsoft.com/en-us/windows-hardware/drivers/devtest/pnputil-command-syntax)
documents the package ranking and add/delete behavior; [Driver Store](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/driver-store)
explains that packages are staged before use; and [SetupAPI uninstall guidance](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/using-setupapi-to-uninstall-devices-and-driver-packages)
describes removal behavior. These tools do not qualify a particular vendor
installer or establish that Ozma can redistribute a package.

Those public statements do **not** establish Microsoft Hardware Dev Center
signing, retail Windows kernel trust, WHQL/WHCP certification, or successful
installation with Secure Boot and normal Code Integrity settings. The signing
certificate note alone does not identify which exact `.sys`, `.cat`, or `.inf`
files are covered, their signature chains, or whether the installed driver is
accepted on a clean retail system. These facts remain unverified for the exact
release package. Keep the candidate at evaluation status until the package is
inspected and installation succeeds without enabling test mode or changing
driver-signature enforcement.

Therefore, a GitHub release badge or a release note saying “signed” is not
enough to approve a driver. Verify the `.sys`, catalog (`.cat`), INF/catalog
relationship, package signature chain, and the install result on supported
Windows configurations. Record whether the final distributed package is
Microsoft Hardware Dev Center signed, which publisher appears to Windows, and
whether the signed package can be redistributed under the source and binary
terms.

Any bundled driver installer must clearly disclose the driver component,
request elevation only for installation/removal actions, verify package hashes
and signer identity, support clean upgrade/rollback/uninstall, and preserve
stable device identity across updates. It must not require test mode, Secure
Boot changes, or driver-signature enforcement changes.

## Windows validation checklist

### Package and legal review

- [ ] Download the source and release assets for the exact candidate version;
  record release tag, commit, hashes, and asset provenance.
- [ ] Inspect license files and third-party notices for every source file that
  would be modified, linked, or redistributed.
- [ ] Confirm the release license covers source modifications and binary
  redistribution in Ozma, including attribution and notice requirements.
- [x] Retrieved the official `25.7.14` release ZIP and confirmed its local
  SHA-256 matches the GitHub release API digest; inventoried and hashed the
  extracted SYS/CAT/INF files listed above.
- [x] Retrieved the VDC `25.7.23` bundle and VAD-only ZIP; both local archive
  SHA-256 values match GitHub release API metadata. The extracted VAD files
  byte-match between those assets and are inventoried above. Signature trust,
  installation, and redistribution gates remain open.
- [ ] Inspect Authenticode signatures on all driver binaries and the catalog.
  Record signer, certificate chain, timestamp, revocation state, and signature
  verification result.
- [x] On hosted Windows, run SignTool `/kp` against the pinned 25.7.23 VAD-only
  archive. Its archive SHA-256 passed; catalog signature verification failed
  because the signing certificate did not chain to a Microsoft Root Cert.
  The JSON report is retained in the `windows-audio-driver-package-audit`
  workflow artifact. Reject this package for normal-security retail release;
  the result does not establish installation, redistribution, WHQL, or OS
  compatibility.
- [x] On hosted Windows, run SignTool `/kp` against the exact 25.7.14 VAD ZIP
  in workflow run `46933498200`. Its archive SHA-256 passed, but catalog
  verification failed because the SignPath Foundation / GlobalSign chain did
  not reach a Microsoft Root Cert. SignTool verified the timestamp and zero
  files; catalog membership was not reached. Retain the
  `windows-audio-driver-package-audit-25714` artifact and reject this package
  for normal-security retail release and integration/packaging.
- [ ] On Windows, verify the exact `.sys` signature and catalog signature/chain
  with kernel policy, confirm the INF is covered by the signed catalog, and
  record signer, timestamp, revocation, and trust results. Do not substitute
  the SignPath release note or embedded certificate list for this check.
- [ ] Run `tools/verify-windows-audio-driver-package.ps1` for each exact
  architecture/build package and retain its JSON report beside the release
  candidate; review SignTool's signer/chain and timestamp output. This script
  does not replace install testing or Microsoft signing-provenance review.
- [ ] Confirm whether the package bears a Microsoft Hardware Dev Center
  signature suitable for current retail Windows and the intended deployment
  path; do not infer this from an installer signature or GitHub release text.
- [ ] Confirm whether the candidate's release cadence, issue response, and
  security update process are sufficient for Ozma to rely on it.
- [ ] For TVirtAudio, obtain the current evaluation/production package and
  written SDK/source/redistribution terms; record the signer and catalog
  evidence for each target architecture, API clock-domain limits, and ASIO
  license boundary. The package and terms are supplied through Thesycon's
  demo/pricing request process; no public package is available for audit.
- [ ] For Virtual Audio Streaming, obtain the exact SDK license and package,
  document its endpoint/channel topology and default-device changer mechanism,
  and verify that its install/default-change path works under normal retail
  Windows security without an undocumented policy interface.

### Clean Windows installation matrix

- [ ] Install and uninstall the exact candidate package on a clean retail
  Windows 11 x64 system with Secure Boot and Memory Integrity/VBS left at their
  normal user settings. Confirm the driver loads without test-signing mode or
  security-setting changes.
- [ ] Repeat on supported Windows 10 x64 builds and Windows 11 ARM64 if Ozma
  intends to support those targets.
- [ ] Verify install, update, rollback, and removal using the proposed Ozma
  installer flow; record elevation prompts and reboot requirements.
- [ ] Confirm the driver remains loaded after reboot, Windows update, sleep and
  resume, and device re-enumeration without test-signing or security changes.
- [ ] Verify Windows shows the expected publisher and does not display an
  untrusted-driver warning.

### Audio path and endpoint behavior

- [ ] Confirm which render and capture endpoints appear, their channel counts,
  channel masks/layouts, supported sample rates/bit depths, and shared/exclusive
  mode behavior.
- [ ] Route a source application to the virtual render endpoint and verify
  Ozma can receive that signal at its user-mode service.
- [ ] Route Ozma output to a virtual capture endpoint and verify a consumer
  application such as a conferencing client can select and receive it.
- [ ] Demonstrate app-to-app routing and app-to-physical-device monitoring at
  the same time, without duplicate source audio or feedback.
- [ ] Verify separate virtual endpoint pairs can operate concurrently, if
  multi-app buses require them; record per-instance channel and format limits.
- [ ] Measure end-to-end latency, underruns, CPU load, clock drift, and audio
  continuity for one route and multiple simultaneous routes.
- [ ] Test app restart, endpoint removal/reconnect, default-device changes,
  Bluetooth profile changes, HDMI hot-plug, and sleep/resume.
- [ ] Confirm that endpoint names and persistent identifiers remain stable
  across Ozma upgrades and driver updates.

### Decision gate

Do not integrate or distribute the Virtual Audio Driver candidate unless all
of the following are true:

1. The exact `.sys`/`.cat`/INF package and signature chain are inspected, and
   the driver installs on the supported clean Windows matrix with Secure Boot
   and normal code-integrity settings enabled, without test signing.
2. Microsoft Hardware Dev Center signing/retail trust is verified for the
   exact distributed package, and redistribution is legally allowed in the
   intended Ozma distribution model.
3. Render and capture endpoints implement a usable bidirectional user-mode
   audio path, including simultaneous endpoint pairs needed by the Ozma graph.
4. Routing is stable under app restart and device hot-plug, and latency,
   channel/layout, and reliability measurements meet Ozma's product targets.
5. Ozma can install, update, roll back, and remove the driver while reporting
   failures honestly and without changing Windows security settings.

If any requirement fails, decide between a written commercial agreement for a
vendor driver, a bounded redesign using fewer endpoints plus user-mode
per-process capture, or an Ozma-maintained Sysvad-derived driver. A custom
driver decision must include ownership for Windows compatibility, Microsoft
signing submissions, release security, and support before implementation
starts.
