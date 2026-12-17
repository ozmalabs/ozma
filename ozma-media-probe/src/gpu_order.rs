// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Stable CUDA ordinal selection for FFmpeg processes that use NVENC.
//!
//! The controller's configured GPU index must match the device order reported
//! by `nvidia-smi`. CUDA's default enumeration can differ on multi-GPU hosts,
//! so NVENC children receive `CUDA_DEVICE_ORDER=PCI_BUS_ID` without changing
//! the parent process environment.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};

const ENCODER_OPTIONS: [&str; 3] = ["-c:v", "-codec:v", "-vcodec"];

/// Return whether an FFmpeg video encoder name selects NVIDIA NVENC.
///
/// FFmpeg encoder names are ASCII identifiers, so this ASCII case-insensitive
/// suffix check matches Python's `str.casefold().endswith("_nvenc")` for the
/// names accepted by the controller.
pub fn uses_nvenc(encoder: Option<&str>) -> bool {
    encoder.is_some_and(|name| {
        name.get(name.len().saturating_sub("_nvenc".len())..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("_nvenc"))
    })
}

/// Return whether an FFmpeg argv explicitly selects an NVENC video encoder.
pub fn ffmpeg_command_uses_nvenc<S: AsRef<OsStr>>(command: &[S]) -> bool {
    command.windows(2).any(|pair| {
        ENCODER_OPTIONS
            .iter()
            .any(|option| pair[0].as_ref() == OsStr::new(option))
            && pair[1]
                .as_ref()
                .to_str()
                .is_some_and(|encoder| uses_nvenc(Some(encoder)))
    })
}

/// Return whether the selected encoder or FFmpeg argv needs PCI device order.
///
/// This predicate does not inspect or copy the process environment. It lets a
/// process runner decide whether to set `CUDA_DEVICE_ORDER=PCI_BUS_ID` while
/// constructing its own child environment.
pub fn needs_pci_order(encoder: Option<&str>, command: Option<&[String]>) -> bool {
    uses_nvenc(encoder) || command.is_some_and(ffmpeg_command_uses_nvenc)
}

/// Return a full child environment for NVENC, ordered by the physical PCI bus.
///
/// The current process environment is copied, then only `CUDA_DEVICE_ORDER` is
/// overridden. `None` means the selected encoder/command does not use NVENC;
/// callers should then inherit their normal environment unchanged.
pub fn nvenc_child_environment(
    encoder: Option<&str>,
    command: Option<&[String]>,
    environ: Option<&BTreeMap<OsString, OsString>>,
) -> Option<BTreeMap<OsString, OsString>> {
    if !needs_pci_order(encoder, command) {
        return None;
    }

    let mut child_environment = environ
        .cloned()
        .unwrap_or_else(|| std::env::vars_os().collect());
    child_environment.insert("CUDA_DEVICE_ORDER".into(), "PCI_BUS_ID".into());
    Some(child_environment)
}

#[cfg(test)]
mod tests {
    use super::{ffmpeg_command_uses_nvenc, needs_pci_order, nvenc_child_environment, uses_nvenc};
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString};

    #[test]
    fn identifies_nvenc_names_case_insensitively() {
        assert!(uses_nvenc(Some("h264_nvenc")));
        assert!(uses_nvenc(Some("hevc_NVENC")));
        assert!(uses_nvenc(Some("av1_nvenc")));
        assert!(!uses_nvenc(None));
        assert!(!uses_nvenc(Some("libx264")));
        assert!(!uses_nvenc(Some("h264_nvenc_extra")));
    }

    #[test]
    fn detects_nvenc_in_supported_ffmpeg_codec_options() {
        for option in ["-c:v", "-codec:v", "-vcodec"] {
            let command = vec![option, "hevc_nvenc"];
            assert!(ffmpeg_command_uses_nvenc(&command));
        }

        assert!(!ffmpeg_command_uses_nvenc(&["-c:v", "libx264"]));
        assert!(!ffmpeg_command_uses_nvenc(&["-c:a", "aac"]));
        assert!(!ffmpeg_command_uses_nvenc(&["-c:v"]));
        assert!(!ffmpeg_command_uses_nvenc(&["-vcodec=h264_nvenc"]));
    }

    #[test]
    fn pci_order_predicate_does_not_require_an_environment_map() {
        let nvenc_command = vec!["-c:v".to_owned(), "hevc_nvenc".to_owned()];
        let cpu_command = vec!["-c:v".to_owned(), "libx264".to_owned()];

        assert!(needs_pci_order(Some("h264_nvenc"), None));
        assert!(needs_pci_order(Some("hevc_nvenc"), None));
        assert!(needs_pci_order(None, Some(&["-c:v".into(), "av1_nvenc".into()])));
        assert!(needs_pci_order(None, Some(&nvenc_command)));
        assert!(!needs_pci_order(Some("libx264"), None));
        assert!(!needs_pci_order(None, Some(&cpu_command)));
        assert!(!needs_pci_order(None, None));
    }

    #[test]
    fn sets_pci_order_only_for_nvenc_and_preserves_other_environment() {
        let before: std::collections::BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        let parent_cuda_order = std::env::var_os("CUDA_DEVICE_ORDER");
        assert!(nvenc_child_environment(Some("libx264"), None, None).is_none());
        let cpu_command = vec!["-c:v".to_owned(), "libx264".to_owned()];
        assert!(nvenc_child_environment(None, Some(&cpu_command), None).is_none());

        let result = nvenc_child_environment(Some("h264_nvenc"), None, None).unwrap();
        assert_eq!(
            result.get(OsStr::new("CUDA_DEVICE_ORDER")),
            Some(&OsString::from("PCI_BUS_ID"))
        );
        for (key, value) in before {
            if key != OsStr::new("CUDA_DEVICE_ORDER") {
                assert_eq!(result.get(&key), Some(&value));
            }
        }
        assert_eq!(std::env::var_os("CUDA_DEVICE_ORDER"), parent_cuda_order);

        let nvenc_command = vec!["-c:v".to_owned(), "hevc_nvenc".to_owned()];
        let result = nvenc_child_environment(None, Some(&nvenc_command), None).unwrap();
        assert_eq!(
            result.get(OsStr::new("CUDA_DEVICE_ORDER")),
            Some(&OsString::from("PCI_BUS_ID"))
        );

        let supplied = BTreeMap::from([
            (
                OsString::from("CUDA_DEVICE_ORDER"),
                OsString::from("FASTEST_FIRST"),
            ),
            (
                OsString::from("CUDA_VISIBLE_DEVICES"),
                OsString::from("GPU-x"),
            ),
        ]);
        let result = nvenc_child_environment(None, Some(&nvenc_command), Some(&supplied)).unwrap();
        assert_eq!(
            result,
            BTreeMap::from([
                (
                    OsString::from("CUDA_DEVICE_ORDER"),
                    OsString::from("PCI_BUS_ID")
                ),
                (
                    OsString::from("CUDA_VISIBLE_DEVICES"),
                    OsString::from("GPU-x")
                ),
            ])
        );
        assert_eq!(
            supplied.get(OsStr::new("CUDA_DEVICE_ORDER")),
            Some(&OsString::from("FASTEST_FIRST"))
        );
    }

    #[test]
    fn detects_nvenc_in_non_utf8_argument_vectors_without_panicking() {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let command = vec![OsString::from("-c:v"), OsString::from_vec(vec![0xff])];
            assert!(!ffmpeg_command_uses_nvenc(&command));
        }
    }
}
