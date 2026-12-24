#![cfg(unix)]
use mesh_vault_transport_trial::{process_snapshot_trial, snapshot_trial, Case};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

const HELPER: &str = env!("CARGO_BIN_EXE_snapshot-peer");

fn scratch() -> File {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "target/snapshot-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    fs::remove_file(path).unwrap();
    file
}

#[test]
fn both_transports_enforce_snapshot_policy() {
    let bytes: Vec<_> = (0..=255u8).cycle().take(131_089).collect();
    let mut source = scratch();
    source.write_all(&bytes).unwrap();
    for process in [false, true] {
        for case in [
            Case::Allowed,
            Case::NoGrant,
            Case::Revoked,
            Case::RevokedBeforeDispatch,
            Case::WrongPeer,
            Case::WrongAuthority,
            Case::WrongName,
        ] {
            source.rewind().unwrap();
            let mut output = scratch();
            let src = source.try_clone().unwrap();
            let dst = output.try_clone().unwrap();
            let result = if process {
                process_snapshot_trial(case, src, dst, Path::new(HELPER))
            } else {
                snapshot_trial(case, src, dst)
            };
            if case == Case::Allowed {
                assert_eq!(result.unwrap(), bytes.len() as u64);
                output.rewind().unwrap();
                let mut received = Vec::new();
                output.read_to_end(&mut received).unwrap();
                assert_eq!(received, bytes);
            } else {
                let error = result.unwrap_err();
                if matches!(
                    case,
                    Case::NoGrant | Case::Revoked | Case::RevokedBeforeDispatch
                ) {
                    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                }
                assert_eq!(output.metadata().unwrap().len(), 0);
            }
        }
    }
}

#[test]
fn process_rejects_invalid_sizes_and_used_staging() {
    for size in [0, 4 * 1024 * 1024 + 1] {
        let source = scratch();
        source.set_len(size).unwrap();
        let target = scratch();
        let err = process_snapshot_trial(
            Case::Allowed,
            source,
            target.try_clone().unwrap(),
            Path::new(HELPER),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(target.metadata().unwrap().len(), 0);
    }
    let target = scratch();
    target.set_len(1).unwrap();
    assert_eq!(
        process_snapshot_trial(Case::Allowed, scratch(), target, Path::new(HELPER))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
}
