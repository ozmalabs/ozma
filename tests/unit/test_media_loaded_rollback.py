# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
import shutil
import sys
import threading
from pathlib import Path
from unittest.mock import Mock

import httpx
import pytest

from scripts import qualify_media_loaded_rollback as drill


@pytest.mark.parametrize('committed', [[1, 2, 3], [1, 2, 3, 4]])
def test_interrupted_last_write_can_commit_or_abort(committed):
    drill.reconcile([1, 2, 3], [1, 2, 3, 4], committed)


@pytest.mark.parametrize('committed', [[1, 3], [1, 2], [2, 1, 3], [1, 2, 2, 3], [1, 2, 3, 4, 4]])
def test_reject_missing_reordered_or_replayed_mutation(committed):
    with pytest.raises(drill.RehearsalError, match='Lost, reordered or replayed'):
        drill.reconcile([1, 2, 3], [1, 2, 3, 4], committed)


def test_reject_retry_even_when_only_one_attempt_committed():
    with pytest.raises(drill.RehearsalError, match='Invalid load history'):
        drill.reconcile([1, 2, 3], [1, 2, 3, 3], [1, 2, 3])


def test_unexpected_transport_failure_propagates(monkeypatch):
    def fail(*args, **kwargs):
        raise httpx.ReadError('unexpected read failure')

    monkeypatch.setattr(drill.base, '_request', fail)
    with pytest.raises(httpx.ReadError, match='unexpected read failure'):
        drill.loaded_kill(Mock(), Mock(), 'token', 'offer', [], {})


def test_transport_failure_inside_kill_before_stop(monkeypatch):
    killing = threading.Event()
    futures = []

    class Pool(drill.ThreadPoolExecutor):
        def submit(self, *args):
            future = super().submit(*args)
            futures.append(future)
            return future

    def request(client, method, path, **kwargs):
        if killing.is_set():
            raise httpx.ReadError('connection reset during kill')
        return httpx.Response(200, json={'items': [{}], 'progress': kwargs.get('json_body')})

    def kill():
        killing.set()
        for future in futures:
            future.result(timeout=2)

    def refuse(*args, **kwargs):
        assert not killing.wait(.1)
        return Mock(returncode=1, stdout=b'', stderr=b'single-owner lock is held')

    monkeypatch.setattr(drill, 'ThreadPoolExecutor', Pool)
    monkeypatch.setattr(drill.base, '_request', request)
    monkeypatch.setattr(drill.subprocess, 'run', refuse)
    process = Mock(kill=kill)
    process.poll.return_value = None
    process.wait.return_value = -drill.signal.SIGKILL
    drill.loaded_kill(process, Mock(), 'token', 'offer', [], {})
    assert killing.is_set()


requires_service = pytest.mark.skipif(
    sys.platform != 'linux' or not all(map(shutil.which, ('ffmpeg', 'ffprobe'))),
    reason='Packaged owner drill requires Linux and FFmpeg',
)


@requires_service
def test_loaded_reopen(monkeypatch):
    monkeypatch.setenv('OZMA_JELLYFIN_URL', 'https://invalid.invalid')
    report = drill.run_rehearsal()
    assert report['ok'] and report['contender_refused'] and report['healthy_successor']
    assert report['sqlite_integrity'] and not report['replay_detected']
    assert not report['rust_writer_qualified']
    assert report['reads'] >= 4
    assert 4 <= report['acknowledged'] <= report['committed_before_reopen'] <= report['attempted']
    assert report['responses_dropped'] == 0


@requires_service
def test_lost_success_resolved_by_successor_without_retry():
    report = drill.run_rehearsal(response_loss=True)
    assert report['responses_dropped'] == 1
    assert report['lost_response_resolved_by_get'] and not report['replay_detected']
    assert report['acknowledged'] + 1 == report['attempted'] == report['committed_before_reopen']
    assert report['successor_get_position_ms'] == 500 + report['attempted'] - 1


@requires_service
def test_reap_and_remove_on_failure_under_load(monkeypatch):
    owners = []
    original = drill.loaded_kill
    run = drill.subprocess.run

    def inject(command, **kwargs):
        if 'run' in command and str(drill.base.SERVICE_SCRIPT) in command:
            raise RuntimeError('injected contender failure')
        return run(command, **kwargs)

    def capture(process, *args):
        owners.append((process, Path(process.args[-1]).parent))
        monkeypatch.setattr(drill.subprocess, 'run', inject)
        return original(process, *args)

    monkeypatch.setattr(drill, 'loaded_kill', capture)
    with pytest.raises(RuntimeError, match='injected contender failure'):
        drill.run_rehearsal()
    [(owner, directory)] = owners
    assert owner.returncode is not None
    assert not directory.exists()
