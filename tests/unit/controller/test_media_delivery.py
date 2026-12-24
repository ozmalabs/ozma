from __future__ import annotations

import hashlib
import json
import os

import pytest

from controller.media_delivery import (
    InvalidByteRange, configured_source_roots, media_precondition_status, open_verified_media_file,
    parse_single_byte_range,
)


@pytest.mark.parametrize(
    ("matches", "excludes", "status"),
    [
        ([], [], None),
        ([' \t* '], ['"other"'], None),
        (['W/"a,b"'], ['*'], 412),
        (['"other"', ', \t"a,b",'], ['W/"a,b"'], 304),
        (['"a,b"'], ['"a", "b"'], None),
        (['"A,b"'], [], 412),
        ([], ['"other"', '"a,b"'], 304),
        (['*, "other"'], [], 412),
        ([], ['"a,b"garbage'], None),
        ([], ['w/"a,b"'], None),
    ],
)
def test_media_precondition_status(matches, excludes, status):
    assert media_precondition_status(
        '"a,b"', if_match=matches, if_none_match=excludes,
    ) == status


@pytest.mark.parametrize(
    ("header", "size", "expected"),
    [
        ("bytes=0-2", 10, (0, 2)),
        ("bytes=4-", 10, (4, 9)),
        ("bytes=-3", 10, (7, 9)),
        ("bytes=-30", 10, (0, 9)),
        ("bytes=8-50", 10, (8, 9)),
    ],
)
def test_single_byte_range(header, size, expected):
    actual = parse_single_byte_range(header, size)
    assert (actual.start, actual.end) == expected


@pytest.mark.parametrize(
    ("header", "size"),
    [
        ("items=0-1", 10),
        ("bytes=-0", 10),
        ("bytes=10-", 10),
        ("bytes=5-4", 10),
        ("bytes=0-1,4-5", 10),
        (f"bytes={'9' * 21}-", 10),
        ("bytes=-1", 0),
    ],
)
def test_unsatisfiable_or_multiple_byte_ranges_are_rejected(header, size):
    with pytest.raises(InvalidByteRange):
        parse_single_byte_range(header, size)


def test_configured_source_roots_require_json_absolute_real_directories(tmp_path):
    assert configured_source_roots({}) == ()
    assert configured_source_roots({
        "OZMA_MEDIA_SOURCE_ROOTS": json.dumps([str(tmp_path)]),
    }) == (tmp_path.resolve(),)
    with pytest.raises(ValueError, match="JSON array"):
        configured_source_roots({"OZMA_MEDIA_SOURCE_ROOTS": str(tmp_path)})
    with pytest.raises(ValueError, match="absolute"):
        configured_source_roots({"OZMA_MEDIA_SOURCE_ROOTS": '["relative"]'})
    link = tmp_path / "linked-root"
    link.symlink_to(tmp_path, target_is_directory=True)
    with pytest.raises(ValueError, match="real directories"):
        configured_source_roots({"OZMA_MEDIA_SOURCE_ROOTS": json.dumps([str(link)])})


def test_open_verified_media_file_pins_hash_and_rejects_changed_bytes_and_symlink(tmp_path):
    path = tmp_path / "asset.mp4"
    content = b"a playable media payload"
    path.write_bytes(content)
    expected_hash = hashlib.sha256(content).hexdigest()
    expected_path_hash = hashlib.sha256(str(path.resolve()).encode()).hexdigest()
    fd, size, digest, identity = open_verified_media_file(
        path, expected_sha256=expected_hash, expected_path_sha256=expected_path_hash,
    )
    try:
        assert size == len(content)
        assert digest == expected_hash
        assert os.pread(fd, size, 0) == content
        assert identity[2] == len(content)
    finally:
        os.close(fd)

    path.write_bytes(b"changed media payload")
    with pytest.raises(ValueError, match="bytes no longer match"):
        open_verified_media_file(
            path, expected_sha256=expected_hash, expected_path_sha256=expected_path_hash,
        )

    path.unlink()
    target = tmp_path / "target.mp4"
    target.write_bytes(content)
    path.symlink_to(target)
    with pytest.raises(ValueError, match="unavailable"):
        open_verified_media_file(
            path, expected_sha256=expected_hash,
            expected_path_sha256=hashlib.sha256(str(target.resolve()).encode()).hexdigest(),
        )
