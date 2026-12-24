// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#![cfg(unix)]

use ozma_media_parity::hls_jobs::{
    subtitles::{captioned_master, Error, Fixture, MAX_BUNDLE},
    Grant,
};
use std::{
    fs,
    os::unix::fs::{symlink, MetadataExt},
};

fn clean(fixture: &Fixture) {
    let files: Vec<_> = fs::read_dir(fixture.directory())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files, ["source.mkv"]);
}

#[tokio::test]
async fn master_binds_both_renditions_to_the_same_grant() {
    let (fixture, _) = Fixture::synthetic().await.unwrap();
    let grant = Grant::issue();
    let mut captions = Vec::new();
    for language in ["fra", "eng"] {
        captions.push(
            fixture
                .prepare(&grant, None, Some(language), MAX_BUNDLE)
                .await
                .unwrap()
                .publish()
                .unwrap(),
        );
    }
    let raw = b"#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-STREAM-INF:BANDWIDTH=3000000,CODECS=\"avc1.64001f,mp4a.40.2\"\n720p/index.m3u8\n";
    let master = String::from_utf8(captioned_master(raw, &captions, &grant).unwrap()).unwrap();
    assert_eq!(
        master
            .matches("#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\"")
            .count(),
        2
    );
    assert_eq!(master.matches("DEFAULT=YES").count(), 1);
    assert!(master.contains("NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,FORCED=NO,URI=\"subtitles/eng/index.m3u8\""));
    assert!(master.contains("NAME=\"French\",LANGUAGE=\"fr\",DEFAULT=NO,AUTOSELECT=YES,FORCED=NO,URI=\"subtitles/fra/index.m3u8\""));
    assert!(
        master.ends_with("CODECS=\"avc1.64001f,mp4a.40.2\",SUBTITLES=\"subs\"\n720p/index.m3u8\n")
    );
    assert!(captioned_master(master.as_bytes(), &captions, &grant).is_err());
    assert!(captioned_master(raw, &captions[..1], &grant).is_err());
    let unsafe_uri = std::str::from_utf8(raw).unwrap().replace("720p/", "../");
    assert!(captioned_master(unsafe_uri.as_bytes(), &captions, &grant).is_err());
    assert_eq!(
        captioned_master(raw, &captions, &Grant::issue()),
        Err(Error::Denied)
    );
    grant.revoke();
    assert_eq!(captioned_master(raw, &captions, &grant), Err(Error::Denied));
}

#[tokio::test]
async fn selected_streams_match_python_webvtt_and_playlist() {
    let (fixture, oracle) = Fixture::synthetic().await.unwrap();
    assert_eq!(oracle.selections.len(), 7);
    for case in oracle.selections {
        let actual = fixture
            .select(case.index, case.language.as_deref())
            .ok()
            .map(|t| t.index);
        assert_eq!(actual, case.selected);
    }
    let references = oracle.tracks;
    let root = fixture.directory().to_owned();
    assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fixture.tracks().len(), 3);
    assert_eq!(references.len(), 3);
    for (track, python) in fixture.tracks().iter().zip(&references) {
        let grant = Grant::issue();
        assert_eq!(track, &python.track);
        if track.index == 4 {
            assert_eq!(track.codec, "hdmv_pgs_subtitle");
            assert!(python.vtt.is_none() && python.playlist.is_none());
            assert!(matches!(
                fixture
                    .prepare(&grant, Some(4), Some("jpn"), MAX_BUNDLE)
                    .await,
                Err(Error::Unsupported)
            ));
            continue;
        }
        assert_eq!(fixture.select(Some(track.index), None).unwrap(), track);
        assert_eq!(fixture.select(None, Some(&track.language)).unwrap(), track);
        let (index, lang, expected) = match track.index {
            2 => (Some(2), Some("eng"), "Line one\nLine two"),
            3 => (None, Some("fra"), "Café à Paris"),
            _ => panic!("unexpected absolute index"),
        };
        let vtt = python.vtt.as_ref().unwrap().as_bytes();
        let playlist = python.playlist.as_ref().unwrap().as_bytes();
        let limit = vtt.len() + playlist.len();
        assert!(matches!(
            fixture.prepare(&grant, index, lang, limit - 1).await,
            Err(Error::TooLarge)
        ));
        clean(&fixture);
        let bundle = fixture
            .prepare(&grant, index, lang, limit)
            .await
            .unwrap()
            .publish()
            .unwrap();
        assert_eq!(&bundle.track, track);
        assert_eq!(bundle.read("index.m3u8").unwrap(), playlist);
        let actual = bundle.read("captions.vtt").unwrap();
        assert_eq!(actual, vtt);
        let text = std::str::from_utf8(&actual).unwrap();
        assert!(text.contains(expected));
        assert!(text.contains("00:00.250 --> 00:01.250"));
        assert!(text.contains("00:02.500 --> 00:03.750"));
        grant.revoke();
        assert_eq!(bundle.read("captions.vtt"), Err(Error::Denied));
        assert_eq!(bundle.read("index.m3u8"), Err(Error::Denied));
    }
    clean(&fixture);
    drop(fixture);
    assert!(!root.exists());
}

#[tokio::test]
async fn selection_refusal_revocation_and_cleanup() {
    let (fixture, _) = Fixture::synthetic().await.unwrap();
    let grant = Grant::issue();
    for (index, language) in [
        (None, None),
        (Some(0), None),
        (Some(1), None),
        (Some(2), Some("fra")),
        (Some(u32::MAX), None),
        (None, Some("../eng")),
        (None, Some("deu")),
    ] {
        assert_eq!(fixture.select(index, language), Err(Error::Missing));
    }
    for limit in [0, MAX_BUNDLE + 1] {
        assert!(matches!(
            fixture.prepare(&grant, Some(2), None, limit).await,
            Err(Error::TooLarge)
        ));
    }
    clean(&fixture);
    let pending = fixture
        .prepare(&grant, Some(2), None, MAX_BUNDLE)
        .await
        .unwrap();
    grant.revoke();
    assert!(matches!(pending.publish(), Err(Error::Denied)));
    assert!(matches!(
        fixture.prepare(&grant, Some(2), None, MAX_BUNDLE).await,
        Err(Error::Denied)
    ));
    clean(&fixture);
    let grant = Grant::issue();
    let bundle = fixture
        .prepare(&grant, Some(3), None, MAX_BUNDLE)
        .await
        .unwrap()
        .publish()
        .unwrap();
    for path in [
        "../source.mkv",
        "/captions.vtt",
        "./captions.vtt",
        "%2e%2e/source.mkv",
        "..\\source.mkv",
        "source.mkv",
        "captions.vtt\0",
    ] {
        assert_eq!(bundle.read(path), Err(Error::Invalid));
    }
    let root = fs::read_dir(fixture.directory())
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    let captions = root.join("captions.vtt");
    assert_eq!(fs::metadata(&captions).unwrap().mode() & 0o777, 0o600);
    fs::write(&captions, b"WEBVTT\n\nreplaced").unwrap();
    assert_eq!(bundle.read("captions.vtt"), Err(Error::Invalid));
    fs::remove_file(&captions).unwrap();
    symlink("../source.mkv", &captions).unwrap();
    assert!(bundle.read("captions.vtt").is_err());
    grant.revoke();
    for asset in ["captions.vtt", "index.m3u8"] {
        assert_eq!(bundle.read(asset), Err(Error::Denied));
    }
    drop(bundle);
    clean(&fixture);
    let grant = Grant::issue();
    let pending = fixture
        .prepare(&grant, Some(2), None, MAX_BUNDLE)
        .await
        .unwrap();
    fs::write(fixture.directory().join("source.mkv"), b"changed").unwrap();
    assert!(matches!(pending.publish(), Err(Error::Invalid)));
    clean(&fixture);
}
