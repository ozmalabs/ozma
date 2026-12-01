// SPDX-License-Identifier: AGPL-3.0-only
//! Opt-in live KMS scanout proof against a `vkms` virtual card.
//!
//! Nothing runs unless `OZMA_DRM_LIVE=1`. The test refuses any card that is not
//! a vkms/faux virtual card, even if `OZMA_DRM_CARD` names it. It creates one
//! dumb buffer, programs one connector/CRTC, verifies the result (optionally
//! cross-checking the CRTC through a second card fd), tears everything down,
//! and proves the same objects can be programmed again afterwards.

#![cfg(target_os = "linux")]

use std::fs::OpenOptions;
use std::num::NonZeroU32;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;

use drm::buffer::DrmFourcc;
use drm::control::{crtc, plane, property, Device as ControlDevice, RawResourceHandle};
use drm::ClientCapability;
use drm::Device as _;
use ozma_multiseat::{
    enumerate_drm_cards, DrmCardSelector, DrmLeaseBackend, DrmLeaseRequest, DrmScanoutBackend,
    DrmScanoutCommit, DrmScanoutRequest, DrmScanoutVerifyMode, RealDrmLeaseBackend,
    RealDrmScanoutBackend,
};

struct ReadCard(std::fs::File);

impl AsFd for ReadCard {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for ReadCard {}
impl ControlDevice for ReadCard {}

/// Independently re-read one CRTC from a second card fd: `(framebuffer, mode)`.
///
/// `modetest -M vkms` always opens the default vkms instance when more than one
/// is present (its `-D` is a libdrm busid, and configfs faux instances are not
/// listed by busid), so the test uses the same `GET_CRTC` ioctl directly.
type CrtcReadout = (Option<u32>, Option<String>, (u32, u32));

fn read_crtc(card: &Path, crtc_id: u32) -> Option<CrtcReadout> {
    let file = OpenOptions::new().read(true).write(true).open(card).ok()?;
    let card = ReadCard(file);
    let raw = NonZeroU32::new(crtc_id)?;
    let handle = crtc::Handle::from(RawResourceHandle::from(raw));
    let info = card.get_crtc(handle).ok()?;
    Some((
        info.framebuffer().map(u32::from),
        info.mode()
            .map(|mode| mode.name().to_string_lossy().into_owned()),
        info.position(),
    ))
}

/// Find a leaseable primary plane that can drive `crtc_id` and supports XRGB8888.
///
/// Uses the universal-plane client capability on a second card fd so the test
/// can name a plane explicitly in the lease request.
fn discover_primary_plane(card: &Path, crtc_id: u32) -> Option<u32> {
    let file = OpenOptions::new().read(true).write(true).open(card).ok()?;
    let card = ReadCard(file);
    let _ = card.set_client_capability(ClientCapability::UniversalPlanes, true);
    let raw = NonZeroU32::new(crtc_id)?;
    let crtc_handle = crtc::Handle::from(RawResourceHandle::from(raw));
    let resources = card.resource_handles().ok()?;
    let mut planes = card
        .plane_handles()
        .ok()?
        .into_iter()
        .filter_map(|handle| {
            let info = card.get_plane(handle).ok()?;
            if !info.formats().contains(&(DrmFourcc::Xrgb8888 as u32)) {
                return None;
            }
            if !resources
                .filter_crtcs(info.possible_crtcs())
                .contains(&crtc_handle)
            {
                return None;
            }
            Some(handle)
        })
        .collect::<Vec<_>>();
    planes.sort_by_key(|handle| u32::from(*handle));
    for handle in &planes {
        let Ok(properties) = card.get_properties(*handle) else {
            continue;
        };
        for (id, value) in properties.iter() {
            let Ok(info) = card.get_property(*id) else {
                continue;
            };
            if info.name().to_string_lossy() != "type" {
                continue;
            }
            if let property::Value::Enum(Some(name)) = info.value_type().convert_value(*value) {
                if name.name().to_string_lossy() == "Primary" {
                    return Some(u32::from(*handle));
                }
            }
        }
    }
    planes.first().map(|handle| u32::from(*handle))
}

/// Independently read a plane's `(crtc, framebuffer)` through a second card fd.
fn read_plane(card: &Path, plane_id: u32) -> Option<(Option<u32>, Option<u32>)> {
    let file = OpenOptions::new().read(true).write(true).open(card).ok()?;
    let card = ReadCard(file);
    let _ = card.set_client_capability(ClientCapability::UniversalPlanes, true);
    let raw = NonZeroU32::new(plane_id)?;
    let handle = plane::Handle::from(RawResourceHandle::from(raw));
    let info = card.get_plane(handle).ok()?;
    Some((
        info.crtc().map(u32::from),
        info.framebuffer().map(u32::from),
    ))
}

#[test]
#[ignore = "opt-in live vkms KMS scanout: set OZMA_DRM_LIVE=1 and load vkms"]
fn vkms_scanout_pattern_verify_teardown() {
    if std::env::var("OZMA_DRM_LIVE").as_deref() != Ok("1") {
        eprintln!("skipping: set OZMA_DRM_LIVE=1 to run the live vkms scanout test");
        return;
    }

    let cards = enumerate_drm_cards().expect("enumerate DRM cards");
    let requested_card = std::env::var("OZMA_DRM_CARD").ok();
    let vkms = cards
        .into_iter()
        .find(|card| match requested_card.as_deref() {
            Some(path) => card.path == Path::new(path),
            None => card.is_vkms(),
        })
        .expect(
            "no vkms card found; run `sudo modprobe vkms` (or create a configfs instance) and \
             check /sys/class/drm/card*/device/driver",
        );
    assert!(
        vkms.is_vkms() || matches!(vkms.driver.as_str(), "vkms" | "faux_driver"),
        "live test refuses non-vkms card {} ({})",
        vkms.path.display(),
        vkms.driver
    );
    eprintln!(
        "vkms card: {} path={} driver={}",
        vkms.name,
        vkms.path.display(),
        vkms.driver
    );

    let lease_backend = RealDrmLeaseBackend::new();
    let inspected = lease_backend
        .inspect(&vkms)
        .expect("open/inspect the vkms card");
    eprintln!(
        "connectors: {:?}",
        inspected
            .connectors
            .iter()
            .map(|connector| (
                connector.name.as_str(),
                connector.object_id,
                connector.crtc_id,
                connector.status.clone(),
                connector.modes.clone()
            ))
            .collect::<Vec<_>>()
    );
    eprintln!("crtcs: {:?}", inspected.crtcs);
    let connector = inspected
        .connectors
        .iter()
        .find(|connector| {
            connector.object_id.is_some()
                && !matches!(connector.status, ozma_multiseat::DrmStatus::Disconnected)
        })
        .expect("vkms connector with object id");
    assert!(!inspected.crtcs.is_empty(), "vkms has no CRTC");

    let crtc_id = connector
        .crtc_id
        .unwrap_or_else(|| *inspected.crtcs.first().expect("vkms CRTC"));
    let plane_id = discover_primary_plane(&vkms.path, crtc_id);
    eprintln!("requested crtc: {crtc_id} discovered plane: {plane_id:?}");
    let lease = DrmLeaseRequest::new(
        DrmCardSelector::Explicit(vkms.path.clone()),
        connector.name.clone(),
    )
    .with_crtc(crtc_id);
    let mut expected_commit = DrmScanoutCommit::Atomic;
    let mut request = DrmScanoutRequest::new(lease.clone());
    if let Some(plane) = plane_id {
        request = request.with_plane(plane);
        eprintln!("using explicit lease plane {plane}");
    } else {
        eprintln!(
            "blocker: vkms exposed no XRGB8888 primary plane for CRTC {crtc_id}; running the \
             legacy set_crtc/page_flip baseline"
        );
        request = request.with_legacy_commit();
        expected_commit = DrmScanoutCommit::Legacy;
    }
    let backend = RealDrmScanoutBackend::new();

    let mut handle = match backend.start(&request) {
        Ok(handle) => handle,
        Err(error) if plane_id.is_some() => {
            eprintln!(
                "blocker: explicit plane/atomic proof failed ({error}); retrying the legacy \
                 set_crtc/page_flip baseline"
            );
            request = DrmScanoutRequest::new(lease.with_crtc(crtc_id)).with_legacy_commit();
            expected_commit = DrmScanoutCommit::Legacy;
            backend.start(&request).unwrap_or_else(|error| {
                panic!(
                    "legacy scanout on {}:{} also failed: {error} (run as root or with DRM \
                     master/CAP_SYS_ADMIN; a default vkms card is often mastered by \
                     systemd-logind)",
                    vkms.path.display(),
                    connector.name
                )
            })
        }
        Err(error) => panic!(
            "scanout on {}:{} failed: {error} (run as root or with DRM master/CAP_SYS_ADMIN; a \
             default vkms card is often mastered by systemd-logind)",
            vkms.path.display(),
            connector.name
        ),
    };
    let status = handle.status().clone();
    eprintln!("scanout status: {status:#?}");
    assert!(status.applied, "scanout must be applied");
    assert_eq!(
        status.commit, expected_commit,
        "status must report the commit path that ran"
    );
    if plane_id.is_some() && expected_commit == DrmScanoutCommit::Atomic {
        assert_eq!(
            status.plane_id, plane_id,
            "the explicit lease plane must be reported"
        );
    }
    assert!(status.framebuffer_id.is_some());
    assert!(status.buffer_handle.is_some());
    assert_eq!(status.connector, connector.name);
    assert_eq!(status.connector_id, connector.object_id);
    assert_eq!(status.crtc_id, Some(crtc_id));
    assert_eq!(status.pattern, ozma_multiseat::SCANOUT_PATTERN);
    assert!(status.pattern_checksum.is_some());
    assert!(status.page_flipped, "vkms should accept a page flip");
    let lessee_fd = status.lessee_fd.expect("lessee fd recorded");
    assert!(
        Path::new(&format!("/proc/self/fd/{lessee_fd}")).exists(),
        "lessee fd {lessee_fd} must be open while scanning out"
    );

    let verification = handle.verify().expect("verify live scanout");
    eprintln!("verification: {verification:#?}");
    assert!(
        verification.ok,
        "verification mismatch: {:?}",
        verification.mismatch
    );
    assert_eq!(
        verification.crtc_framebuffer, status.framebuffer_id,
        "CRTC must report our framebuffer"
    );
    assert_eq!(
        verification.crtc_mode.as_deref(),
        Some(status.mode.as_str())
    );
    assert_eq!(verification.connector_crtc, status.crtc_id);
    if let Some(plane_id) = status.plane_id {
        assert_eq!(verification.plane_id, Some(plane_id));
        assert_eq!(verification.plane_crtc, status.crtc_id);
        assert_eq!(verification.plane_framebuffer, status.framebuffer_id);
    }
    assert!(
        verification.framebuffer_buffer_handle.is_some(),
        "GETFB must report a backing buffer handle"
    );
    assert_eq!(verification.framebuffer_size, (status.width, status.height));
    assert_eq!(verification.buffer_size, (status.width, status.height));
    assert_eq!(
        verification.pattern_checksum,
        status.pattern_checksum.unwrap()
    );

    if let Some(crtc_id) = status.crtc_id {
        if let Some((framebuffer, mode, position)) = read_crtc(&vkms.path, crtc_id) {
            eprintln!(
                "independent GET_CRTC: crtc {crtc_id} framebuffer={framebuffer:?} \
                 mode={mode:?} position={position:?}"
            );
            assert_eq!(
                framebuffer, status.framebuffer_id,
                "a second card fd must see the proof framebuffer on the CRTC"
            );
            assert_eq!(mode.as_deref(), Some(status.mode.as_str()));
        } else {
            eprintln!("independent GET_CRTC evidence unavailable");
        }
    }

    let framebuffer_id = status.framebuffer_id;
    let crtc_id = status.crtc_id;
    handle.teardown().expect("teardown live scanout");
    let released = handle.status().clone();
    eprintln!("released status: {released:#?}");
    assert!(!released.applied);
    assert!(released.released);
    assert_eq!(released.lessee_fd, None);
    assert_eq!(released.framebuffer_id, framebuffer_id);
    assert!(
        !Path::new(&format!("/proc/self/fd/{lessee_fd}")).exists(),
        "lessee fd {lessee_fd} must be closed after teardown"
    );

    if let Some(crtc_id) = crtc_id {
        if let Some((framebuffer, mode, _)) = read_crtc(&vkms.path, crtc_id) {
            eprintln!(
                "post-teardown GET_CRTC: crtc {crtc_id} framebuffer={framebuffer:?} mode={mode:?}"
            );
            match framebuffer {
                None => {}
                Some(id) => assert_ne!(
                    Some(id),
                    framebuffer_id,
                    "the proof framebuffer must not remain on the CRTC after teardown"
                ),
            }
        }
    }
    if let Some(plane_id) = status.plane_id {
        if let Some((plane_crtc, plane_framebuffer)) = read_plane(&vkms.path, plane_id) {
            eprintln!(
                "post-teardown GET_PLANE: plane {plane_id} crtc={plane_crtc:?} \
                 framebuffer={plane_framebuffer:?}"
            );
            assert_ne!(
                plane_framebuffer, framebuffer_id,
                "the proof framebuffer must not remain attached to the plane"
            );
        }
    }

    // A second full cycle on the same objects proves teardown released the
    // lease, framebuffer, and dumb buffer rather than leaking them.
    let mut replacement = backend
        .start(&request)
        .expect("the same vkms connector/CRTC must be usable again");
    replacement
        .verify()
        .expect("replacement scanout verification");
    replacement.teardown().expect("replacement teardown");
    assert!(replacement.status().released);
    eprintln!("second scanout cycle completed and released");
}

#[test]
#[ignore = "opt-in live vkms frame loop: set OZMA_DRM_LIVE=1 and load vkms"]
fn vkms_scanout_frame_loop_has_real_flip_completions_and_clean_teardown() {
    if std::env::var("OZMA_DRM_LIVE").as_deref() != Ok("1") {
        eprintln!("skipping: set OZMA_DRM_LIVE=1 to run the live vkms frame-loop test");
        return;
    }

    let cards = enumerate_drm_cards().expect("enumerate DRM cards");
    let requested_card = std::env::var("OZMA_DRM_CARD").ok();
    let vkms = cards
        .into_iter()
        .find(|card| match requested_card.as_deref() {
            Some(path) => card.path == Path::new(path),
            None => card.is_vkms(),
        })
        .expect("no vkms card found");
    assert!(
        vkms.is_vkms() || matches!(vkms.driver.as_str(), "vkms" | "faux_driver"),
        "live test refuses non-vkms card {} ({})",
        vkms.path.display(),
        vkms.driver
    );

    let lease_backend = RealDrmLeaseBackend::new();
    let inspected = lease_backend
        .inspect(&vkms)
        .expect("open/inspect the vkms card");
    let connector = inspected
        .connectors
        .iter()
        .find(|connector| {
            connector.object_id.is_some()
                && !matches!(connector.status, ozma_multiseat::DrmStatus::Disconnected)
        })
        .expect("vkms connector with object id");
    let crtc_id = connector
        .crtc_id
        .unwrap_or_else(|| *inspected.crtcs.first().expect("vkms CRTC"));
    let plane_id = discover_primary_plane(&vkms.path, crtc_id);
    let frames = std::env::var("OZMA_DRM_FRAMES")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|frames| (10..=30).contains(frames))
        .unwrap_or(12);
    eprintln!(
        "vkms frame loop: card={} connector={} crtc={crtc_id} plane={plane_id:?} frames={frames}",
        vkms.path.display(),
        connector.name
    );

    let mut request = DrmScanoutRequest::new(
        DrmLeaseRequest::new(
            DrmCardSelector::Explicit(vkms.path.clone()),
            connector.name.clone(),
        )
        .with_crtc(crtc_id),
    )
    .with_frames(frames)
    .with_interval_ms(16);
    if let Some(plane) = plane_id {
        request = request.with_plane(plane);
    } else {
        eprintln!(
            "blocker: no XRGB8888 primary plane for CRTC {crtc_id}; running the legacy \
             page-flip loop baseline"
        );
        request = request.with_legacy_commit();
    }
    let backend = RealDrmScanoutBackend::new();

    let mut handle = match backend.start(&request) {
        Ok(handle) => handle,
        Err(error) if plane_id.is_some() => {
            eprintln!("atomic frame loop start failed ({error}); retrying legacy baseline");
            request = DrmScanoutRequest::new(
                DrmLeaseRequest::new(
                    DrmCardSelector::Explicit(vkms.path.clone()),
                    connector.name.clone(),
                )
                .with_crtc(crtc_id),
            )
            .with_legacy_commit()
            .with_frames(frames)
            .with_interval_ms(16);
            backend
                .start(&request)
                .unwrap_or_else(|error| panic!("legacy frame loop start failed: {error}"))
        }
        Err(error) => panic!("frame loop start failed: {error}"),
    };

    let stats = handle
        .run_frames(request.frame_plan())
        .expect("live frame loop must complete every flip");
    eprintln!("live frame stats: {stats:#?}");
    assert_eq!(stats.requested, frames);
    assert_eq!(stats.completed, frames, "every frame needs a flip event");
    assert_eq!(stats.submitted, frames);
    assert_eq!(stats.dropped, 0);
    assert_eq!(stats.missed, 0);
    assert_eq!(stats.damage_updates, frames - 1);
    assert_eq!(stats.page_flip_events, frames);
    assert!(stats.buffer_count >= 2);
    assert!(stats.final_checksum.is_some());
    assert!(
        stats.average_interval_us.is_some(),
        "flip completions must produce an average interval"
    );
    let status = handle.status().clone();
    assert_eq!(
        status.frames.as_ref().map(|stats| stats.completed),
        Some(frames)
    );
    assert!(status
        .frames
        .as_ref()
        .is_some_and(|stats| stats.missed == 0));

    let verification = handle.verify().expect("verify frame-loop scanout");
    assert!(
        verification.ok,
        "verification mismatch: {:?}",
        verification.mismatch
    );
    assert_eq!(verification.framebuffer_id, status.framebuffer_id.unwrap());
    assert_eq!(verification.crtc_framebuffer, status.framebuffer_id);
    assert_eq!(
        verification.pattern_checksum,
        status.pattern_checksum.unwrap()
    );
    eprintln!("verification after frame loop: {verification:#?}");

    let lessee_fd = status.lessee_fd.expect("lessee fd recorded");
    handle.teardown().expect("teardown frame-loop scanout");
    let released = handle.status().clone();
    assert!(!released.applied);
    assert!(released.released);
    assert_eq!(released.lessee_fd, None);
    assert!(
        !Path::new(&format!("/proc/self/fd/{lessee_fd}")).exists(),
        "lessee fd {lessee_fd} must be closed after teardown"
    );

    // A second run on the same connector/CRTC proves buffers, framebuffers,
    // and the lease were released cleanly.
    let mut replacement = backend
        .start(&request)
        .expect("the same vkms objects must be usable for a second frame loop");
    let second = replacement
        .run_frames(request.frame_plan())
        .expect("second frame loop");
    assert_eq!(second.completed, frames);
    assert_eq!(second.dropped, 0);
    replacement
        .verify()
        .expect("second frame-loop verification");
    replacement.teardown().expect("second frame-loop teardown");
    assert!(replacement.status().released);
    eprintln!("second frame loop completed and released");
}

fn live_vkms_card() -> ozma_multiseat::DrmCard {
    let cards = enumerate_drm_cards().expect("enumerate DRM cards");
    let requested_card = std::env::var("OZMA_DRM_CARD").ok();
    let vkms = cards
        .into_iter()
        .find(|card| match requested_card.as_deref() {
            Some(path) => card.path == Path::new(path),
            None => card.is_vkms(),
        })
        .expect(
            "no vkms card found; run `sudo modprobe vkms` (or create a configfs instance) and \
             check /sys/class/drm/card*/device/driver",
        );
    assert!(
        vkms.is_vkms() || matches!(vkms.driver.as_str(), "vkms" | "faux_driver"),
        "live test refuses non-vkms card {} ({})",
        vkms.path.display(),
        vkms.driver
    );
    vkms
}

#[test]
#[ignore = "opt-in live vkms writeback capture: set OZMA_DRM_LIVE=1 and load vkms"]
fn vkms_scanout_writeback_capture_matches_pattern_and_tears_down() {
    if std::env::var("OZMA_DRM_LIVE").as_deref() != Ok("1") {
        eprintln!("skipping: set OZMA_DRM_LIVE=1 to run the live vkms writeback test");
        return;
    }
    let vkms = live_vkms_card();
    let lease_backend = RealDrmLeaseBackend::new();
    let inspected = lease_backend
        .inspect(&vkms)
        .expect("open/inspect the vkms card");
    let connector = inspected
        .connectors
        .iter()
        .find(|connector| {
            connector.object_id.is_some()
                && !matches!(connector.status, ozma_multiseat::DrmStatus::Disconnected)
        })
        .expect("vkms connector with object id");
    let crtc_id = connector
        .crtc_id
        .unwrap_or_else(|| *inspected.crtcs.first().expect("vkms CRTC"));
    let plane_id = discover_primary_plane(&vkms.path, crtc_id);
    let writeback = lease_backend
        .writeback_connectors(&DrmCardSelector::Explicit(vkms.path.clone()))
        .expect("discover writeback connectors");
    eprintln!(
        "vkms writeback evidence: card={} driver={} connector={} crtc={crtc_id} plane={plane_id:?} \
         writeback={writeback:?}",
        vkms.path.display(),
        vkms.driver,
        connector.name
    );

    let mut request = DrmScanoutRequest::new(
        DrmLeaseRequest::new(
            DrmCardSelector::Explicit(vkms.path.clone()),
            connector.name.clone(),
        )
        .with_crtc(crtc_id),
    )
    .with_frames(3)
    .with_interval_ms(16)
    .with_verify(DrmScanoutVerifyMode::Writeback)
    .with_writeback_timeout_ms(2000);
    if let Some(plane) = plane_id {
        request = request.with_plane(plane);
    }
    let backend = RealDrmScanoutBackend::new();

    if writeback.is_empty() {
        let mut handle = backend
            .start(&request)
            .expect("scanout must still start without a writeback connector");
        let status = handle.status().clone();
        let blocker = status
            .verification_blocker
            .clone()
            .expect("typed kms-verification-unavailable blocker");
        eprintln!("writeback blocker evidence: {blocker:#?}");
        assert_eq!(blocker.kind, "kms-verification-unavailable");
        assert_eq!(blocker.mechanism, "writeback");
        assert!(status.capture.is_none(), "no capture may be invented");
        let error = handle.verify().expect_err("verify must report the blocker");
        assert_eq!(error.code(), "kms-verification-unavailable");
        handle.teardown().expect("teardown");
        return;
    }

    let mut handle = backend.start(&request).expect("live writeback scanout");
    let status = handle.status().clone();
    eprintln!("live writeback status: {status:#?}");
    assert_eq!(status.verification_mode, DrmScanoutVerifyMode::Writeback);
    assert!(status.verification_blocker.is_none());
    assert!(status.writeback_connector_id.is_some());
    let capture = status.capture.clone().expect("capture accounting");
    assert_eq!(
        (capture.width, capture.height),
        (status.width, status.height)
    );
    assert_eq!(capture.format, "XR24");

    let stats = handle
        .run_frames(request.frame_plan())
        .expect("live writeback frame loop");
    assert_eq!(stats.completed, 3);
    let capture = handle.status().capture.clone().expect("capture accounting");
    eprintln!("live writeback capture: {capture:#?}");
    assert!(capture.captured_frames >= 3);
    assert_eq!(capture.mismatches, 0);
    assert_eq!(capture.timeouts, 0);
    assert!(capture.checksums.len() >= 3);
    assert_eq!(capture.checksums, capture.expected_checksums);

    let verification = handle.verify().expect("live writeback verification");
    eprintln!("live writeback verification: {verification:#?}");
    assert!(verification.ok);
    let verified_capture = verification.capture.expect("verification capture");
    assert_eq!(verified_capture.mismatches, 0);
    assert!(verified_capture.checksums.len() >= 3);

    let lessee_fd = status.lessee_fd.expect("lessee fd recorded");
    handle.teardown().expect("live writeback teardown");
    let released = handle.status().clone();
    assert!(released.released);
    assert!(!released.applied);
    assert_eq!(released.lessee_fd, None);
    assert!(
        !Path::new(&format!("/proc/self/fd/{lessee_fd}")).exists(),
        "lessee fd {lessee_fd} must be closed after teardown"
    );

    // Reuse the same objects to prove writeback state, capture buffers, and the
    // lease were released cleanly.
    let mut replacement = backend
        .start(&request)
        .expect("the same vkms objects must be usable for a second writeback cycle");
    replacement.verify().expect("second writeback verification");
    replacement.teardown().expect("second writeback teardown");
    assert!(replacement.status().released);
}

#[test]
#[ignore = "opt-in live vkms CRC blocker: set OZMA_DRM_LIVE=1 and load vkms"]
fn vkms_scanout_crc_records_precise_typed_blocker() {
    if std::env::var("OZMA_DRM_LIVE").as_deref() != Ok("1") {
        eprintln!("skipping: set OZMA_DRM_LIVE=1 to run the live vkms CRC blocker test");
        return;
    }
    let vkms = live_vkms_card();
    let lease_backend = RealDrmLeaseBackend::new();
    let inspected = lease_backend
        .inspect(&vkms)
        .expect("open/inspect the vkms card");
    let connector = inspected
        .connectors
        .iter()
        .find(|connector| connector.object_id.is_some())
        .expect("vkms connector");
    let crtc_id = connector
        .crtc_id
        .unwrap_or_else(|| *inspected.crtcs.first().expect("vkms CRTC"));
    let plane_id = discover_primary_plane(&vkms.path, crtc_id);
    let mut request = DrmScanoutRequest::new(
        DrmLeaseRequest::new(
            DrmCardSelector::Explicit(vkms.path.clone()),
            connector.name.clone(),
        )
        .with_crtc(crtc_id),
    )
    .with_verify(DrmScanoutVerifyMode::Crc);
    if let Some(plane) = plane_id {
        request = request.with_plane(plane);
    }
    let backend = RealDrmScanoutBackend::new();
    let mut handle = backend.start(&request).expect("crc scanout start");
    let status = handle.status().clone();
    let blocker = status
        .verification_blocker
        .clone()
        .expect("typed kms-verification-unavailable blocker");
    eprintln!("crc blocker evidence: {blocker:#?}");
    assert_eq!(blocker.kind, "kms-verification-unavailable");
    assert_eq!(blocker.mechanism, "crc");
    assert!(status.capture.is_none(), "no CRC capture may be invented");
    assert!(blocker
        .kernel_evidence
        .iter()
        .any(|line| line.contains("CRC")));
    let error = handle.verify().expect_err("crc verify blocker");
    assert_eq!(error.code(), "kms-verification-unavailable");
    handle.teardown().expect("crc teardown");
}
