# Windows Virtual Audio Driver Evaluation

**Status:** Evaluation required
**Related:** [Audio Routing](audio.md) · [Windows Audio Implementation Plan](windows-audio-implementation-plan.md)

## Decision summary

Keep [VirtualDrivers/Virtual-Audio-Driver](https://github.com/VirtualDrivers/Virtual-Audio-Driver)
as an evaluation candidate, but do not integrate or distribute its current
release yet. The repository [README](https://github.com/VirtualDrivers/Virtual-Audio-Driver#readme)
warns that the beta requires test signing. The [25.7.14 release page](https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases/tag/25.7.14)
labels the package signed and names SignPath.io and the SignPath Foundation,
but that note does not establish Microsoft Hardware Dev Center signing,
retail Windows trust, Windows certification, or a successful clean install with
normal security settings. Inspect the exact `.sys`, `.cat`, and `.inf` package
and complete a clean retail-mode install before changing this recommendation.
The separate [Virtual Driver Control 25.7.23 bundle](#separate-bundled-candidate-virtual-driver-control-25723)
contains a newer VAD package with release-checksum evidence, but it remains on
the same integration/distribution HOLD pending Windows verification and binary
redistribution review.

If it fails those checks, evaluate a commercial arrangement for VB-Audio
Matrix's VAIO endpoints or scope an Ozma-maintained Sysvad-derived driver.
Keep audio routing and mixing in Ozma's user-mode service whichever endpoint
provider is selected.

## Candidate comparison

| Candidate | Relevant capabilities | License and distribution | Assessment |
|---|---|---|---|
| **VirtualDrivers/Virtual-Audio-Driver** | Exposes a virtual speaker and microphone endpoint. Its README claims Windows 10 build 1903+ and Windows 11, x64 tested and ARM64, with formats up to 192 kHz / 32-bit. The inspected `25.7.14` package contains an AMD64 SYS and an INF decorated for `NTamd64.10.0...22000`; it does not substantiate the broader README platform claims. The [release](https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases/tag/25.7.14) is labeled “Signed” and names SignPath.io and the SignPath Foundation, while the README warns that the beta requires test signing. | Repository says its original code is MIT and Microsoft sample-derived code is MS-PL. Inspect notices for source changes and the exact release package before redistribution. Neither the release label nor the certificate note proves Microsoft Hardware Dev Center signing, retail-mode Code Integrity acceptance, Windows certification, or a clean install with normal security settings. | **Evaluation only; hold integration/distribution.** Reconsider only after exact package signature inspection and clean retail-mode installation. |
| **Virtual Driver Control bundle 25.7.23** | Portable VDC control application bundles a newer signed-claimed VAD. The packaged VAD is AMD64-only, `DriverVer 07/14/2025,23.44.14.151`, and INF-decorated for Windows build 22000. The companion ARM64 package is VDD, not VAD. See the separate asset/hash audit below. | Release-era VDC source has an MIT license and VAD source has MIT plus Microsoft sample-derived MS-PL components. The signed release binary and signed VAD package need separate provenance and redistribution review; the old app source uses bundled DevCon install/remove and does not hash-check the VAD files. | **Higher-priority Windows verification candidate; still hold integration/distribution.** A release digest and embedded certificate list do not establish Code Integrity acceptance or redistribution rights. |
| **VB-Audio Matrix / VAIO** | Matrix documents a real-time routing matrix and virtual I/O with up to eight playback and eight recording endpoints, each up to eight channels. VAIO is documented for MME, WASAPI, DirectX, and KS applications. | Proprietary product with vendor licensing. VB-Audio's licensing page requires a license for redistribution/resale and gives conditions for donationware distribution; Matrix is included in its list of products requiring a purchased license. | **Feature benchmark or commercial inquiry.** Do not assume the driver can be separated from Matrix or bundled with Ozma without a written vendor agreement. |
| **VB-CABLE** | A single virtual cable forwards audio sent to its playback side to its recording side. It can demonstrate a basic app-to-app path but is not a configurable multi-endpoint graph. | Vendor distribution conditions apply. VB-Audio says the A+B and C+D products cannot be redistributed or bundled; standard VB-CABLE has attribution/donationware requirements. | **Fallback for local experiments only.** Not Ozma's built-in graph provider. |
| **Scream 4.0** | Sysvad-derived virtual network sound card. The [4.0 release](https://github.com/duncanthrax/scream/releases/tag/4.0) labels its installer package x64/x86/arm64; the [README](https://github.com/duncanthrax/scream#download-and-install) says audio is published as network PCM multicast. The package files, hashes, INF decorations, and signatures have not been independently inspected. | The repository identifies the driver as MS-PL and says the build is based on Microsoft's MSVAD sample. The README calls its release builds signed, but its Windows 11 install section says the bundled DevCon path is incompatible and directs users to disable Secure Boot and enable test-signing. That documented path does not establish retail Code Integrity acceptance. | **Reject as the reusable Ozma endpoint.** It is designed for network audio, not a local Ozma render/capture transport, and its documented Windows 11 install path requires weakened security settings. Reconsider only if an exact package passes kernel-policy verification and clean retail-mode install, and a local transport integration is demonstrated. |
| **Microsoft Sysvad sample** | Microsoft sample code demonstrates virtual WDM audio endpoints and is an appropriate source for a custom driver. | Sample code is MS-PL. It is a development sample, not a ready-to-ship Ozma driver; the sample deployment guide uses test-signing, and its documented virtual loopback behavior simulates audio rather than implementing Ozma's routing graph. | **Custom-driver fallback only.** Requires implementation, validation, Microsoft signing, and an ongoing maintenance owner. |

### Sources

- Virtual Audio Driver [README and compatibility](https://github.com/VirtualDrivers/Virtual-Audio-Driver), [license](https://github.com/VirtualDrivers/Virtual-Audio-Driver/blob/main/LICENSE), [third-party notices](https://github.com/VirtualDrivers/Virtual-Audio-Driver/blob/main/THIRD_PARTY_NOTICES.md), and [releases](https://github.com/VirtualDrivers/Virtual-Audio-Driver/releases).
- Virtual Driver Control's [driver lifecycle and audio notes](https://github.com/VirtualDrivers/Virtual-Driver-Control/blob/main/VirtualDriverControl/README.md) describe its own installer integration and claim support for one to four speaker/microphone pairs. This is useful evidence for a possible integration path, but does not establish that Ozma can redistribute the package or that its behavior is qualified for Ozma.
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
Windows 10 1903+ or ARM64 compatibility claims. No driver was installed and no
Windows host was available, so retail-mode trust, actual catalog membership,
supported OS matrix, and clean installation remain open validation items.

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
change the integration/distribution **HOLD**. The inspected VAD remains
AMD64-only in this release, with an INF decorated for Windows build 22000;
the companion's ARM64 asset is for VDD, not VAD. Neither the release wording,
embedded certificate list, nor current README proves Microsoft Hardware Dev
Center submission/signing, retail-mode Code Integrity acceptance, valid
signatures/catalog membership, or clean installation with normal security
settings. No Windows install test, upgrade/rollback test, or binary
redistribution grant was obtained. Treat VDC as a useful lifecycle reference
and a higher-priority candidate for Windows verification, not as a qualified
Ozma driver dependency.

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
