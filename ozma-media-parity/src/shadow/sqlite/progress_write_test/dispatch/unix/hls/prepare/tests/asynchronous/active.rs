// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use super::super::crash::rows;
use super::*;
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::process::ExitStatusExt,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigkill_during_active_hls_encoding() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    python(&root, None);
    let db = ManuallyDrop::new(Scratch(root.join("index"))).open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let attempts = root.join(jobs::ATTEMPTS);
    fs::write(&attempts, []).unwrap();
    let listener = UnixListener::bind(root.join(ACTIVE)).unwrap();
    let hls = root.join("hls");
    let unrelated = hls.join(".eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.building");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("keep"), b"other").unwrap();
    let sibling = || {
        ASSETS.map(|name| {
            let path = hls.join(SESSION).join(name);
            (
                fs::metadata(&path).unwrap().ino(),
                Sha256::digest(fs::read(path).unwrap()),
            )
        })
    };
    let original = sibling();
    let mut first = Generation::start(&root, 1).await;
    let write = first.auth.issue("fixture-user-1", &[Scope::Write]);
    let read = first.auth.issue("fixture-user-1", &[Scope::Read]);
    let body = r#"{"subtitle_stream_index":3,"audio_stream_index":2}"#;
    let (code, accepted) = request(&first, "POST", POST, &write, body).await;
    assert_eq!(code, 202);
    let url = accepted["status_url"].as_str().unwrap();
    let (_gate, id, pid) = paused(&listener).await;
    let stage = hls.join(format!(".{id}.building"));
    let segment = stage.join(ASSETS[2]);
    let packet = fs::read(&segment).unwrap();
    assert_eq!(packet.len(), 188);
    assert_eq!(packet[0], 0x47);
    assert_eq!(rows(&db, &id), (1, 0, 0));
    assert_eq!(request(&first, "GET", url, &read, "").await.0, 202);
    // A pidfd observes this exact encoder even if init has yet to reap it.
    // SAFETY: pidfd_open returns a fresh owned descriptor on success.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    assert!(fd >= 0);
    let encoder = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    assert_eq!(
        fs::read_link(format!("/proc/{pid}/exe")).unwrap(),
        Path::new("/usr/bin/ffmpeg")
    );
    let exited = |ms| {
        let mut event = libc::pollfd {
            fd: encoder.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, borrowed for the duration of poll.
        assert!(unsafe { libc::poll(&mut event, 1, ms) } >= 0);
        event.revents & libc::POLLIN != 0
    };
    // Stop mid-encode so neither normal completion nor a broken pipe can
    // explain the exit. Address signals only to the verified pidfd.
    let signal = |sig: i32| unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            encoder.as_raw_fd(),
            sig,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    assert_eq!(signal(libc::SIGSTOP), 0);
    timeout(Duration::from_secs(2), async {
        while !fs::read_to_string(format!("/proc/{pid}/status"))
            .unwrap()
            .contains("State:\tT")
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!exited(0));
    first.child.start_kill().unwrap();
    assert_eq!(
        first.child.wait().await.unwrap().signal(),
        Some(libc::SIGKILL)
    );
    if !exited(3000) {
        signal(libc::SIGKILL);
        panic!("stopped encoder survived worker death");
    }
    first
        .host
        .fence_generation(&first.manifest.id, first.generation);
    first.listener.abort();
    fs::remove_file(root.join(ACTIVE)).unwrap();
    let intact = || {
        assert_eq!(rows(&db, &id), (1, 0, 0));
        assert!(stage.join(CAPTION).is_file());
        assert!(stage.join(ASSETS[0]).is_file());
        assert!(!hls.join(&id).exists());
        assert_eq!(fs::read(&attempts).unwrap(), b"P");
    };
    intact();
    assert_eq!(fs::read(&segment).unwrap(), packet);
    let epoch = hls.join(ozma_capability::leases::EPOCH_FILE);
    let saved = fs::read(&epoch).unwrap();
    fs::write(&epoch, "99").unwrap();
    assert!(Generation::activate(&root, 2).await.is_none());
    intact();
    fs::write(epoch, saved).unwrap();
    let extra = stage.join("240p/foreign");
    fs::write(&extra, b"keep").unwrap();
    assert!(Generation::activate(&root, 2).await.is_none());
    intact();
    assert_eq!(fs::read(&extra).unwrap(), b"keep");
    fs::remove_file(extra).unwrap();
    let saved = root.join("private/saved.ts");
    fs::rename(&segment, &saved).unwrap();
    fs::copy(&saved, &segment).unwrap();
    assert!(Generation::activate(&root, 3).await.is_none());
    intact();
    fs::rename(saved, &segment).unwrap();
    fs::write(&segment, [0; 188]).unwrap();
    assert!(Generation::activate(&root, 4).await.is_none());
    intact();
    fs::write(&segment, &packet).unwrap();
    let mut next = Generation::start(&root, 5).await;
    assert!(!stage.exists());
    assert_eq!(rows(&db, &id), (0, 0, 0));
    assert_eq!(request(&next, "GET", url, &read, "").await.0, 404);
    play(&next, &read, &id, 404).await;
    delivered(&next, &read).await;
    assert_eq!(sibling(), original);
    assert_eq!(fs::read(unrelated.join("keep")).unwrap(), b"other");
    assert_eq!(fs::read(&attempts).unwrap(), b"P");
    let (status, new) = request(&next, "POST", POST, &write, body).await;
    assert_eq!(status, 202);
    let fresh = new["status_url"].as_str().unwrap();
    assert_ne!(fresh, url);
    let (status, ready) = finish(&next, fresh, &read).await;
    assert_eq!(status, 200);
    let session = ready["session_id"].as_str().unwrap();
    assert_ne!(session, id);
    play(&next, &read, session, 200).await;
    assert_eq!(fs::read(&attempts).unwrap(), b"PP");
    next.retire(false).await;
}
