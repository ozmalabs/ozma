# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
from contextlib import closing
import sqlite3
import subprocess
from unittest.mock import Mock

import pytest

from scripts import qualify_media_cross_owner as drill


def test_disposable_root_is_private_and_removed_on_failure():
    with pytest.raises(RuntimeError, match='injected'):
        with drill.disposable() as (root, nonce):
            assert str(root) == f'/tmp/ozma-cross-owner-{nonce}'
            assert len(bytes.fromhex(nonce)) == 16
            assert root.stat().st_mode & 0o777 == 0o700
            raise RuntimeError('injected')
    assert not root.exists()


@pytest.mark.parametrize('rust,code,output,accepted', [
    (True, 75, b'', True), (True, 1, b'fixture refused', False),
    (False, 1, b'single-owner lock is held', True),
    (False, 0, b'single-owner lock is held', False),
    (False, -9, b'single-owner lock is held', False), (False, 1, b'credentials', False),
])
def test_only_specific_contention_counts(monkeypatch, rust, code, output, accepted):
    run = Mock(return_value=subprocess.CompletedProcess([], code, b'', output))
    monkeypatch.setattr(drill.subprocess, 'run', run)
    if accepted:
        drill.refusal([], {}, rust=rust)
    else:
        with pytest.raises(drill.RehearsalError) as error:
            drill.refusal([], {}, rust=rust)
        assert 'credentials' not in str(error.value)
    assert run.call_args.kwargs['timeout'] == 6


@pytest.mark.parametrize('committed,signal', [(True, b''), (True, b'updated-uncommitted\n'),
                                               (False, b'committed\n'), (False, b'')])
def test_wrong_phase_reaps_rust_without_starting_python(monkeypatch, committed, signal):
    child = Mock()
    child.stdout.read1.return_value = signal
    child.poll.return_value = None
    monkeypatch.setattr(drill.subprocess, 'Popen', Mock(return_value=child))
    monkeypatch.setattr(drill.select, 'select', Mock(return_value=([child.stdout], [], [])))
    refusal = Mock()
    monkeypatch.setattr(drill, 'refusal', refusal)
    with pytest.raises(drill.RehearsalError, match='transaction phase'):
        drill.rust_turn([], [], {}, committed=committed)
    refusal.assert_not_called()
    child.kill.assert_called_once()
    child.wait.assert_called_once_with(timeout=5)


@pytest.mark.parametrize('confined', [False, True])
def test_runs_both_once(monkeypatch, confined):
    cases = Mock(side_effect=[{'rust_commits': 1}, {'rust_commits': 0}])
    monkeypatch.setattr(drill, 'run_case', cases)
    result = drill.run_rehearsal(confined=confined)
    assert all(call.kwargs['confined'] is confined for call in cases.call_args_list)
    assert [call.kwargs['committed'] for call in cases.call_args_list] == [True, False]
    assert result['after_commit']['rust_commits'] == 1
    assert result['before_commit']['rust_commits'] == 0


@pytest.mark.parametrize('committed', [True, False])
@pytest.mark.parametrize('proof', [b'', b'landlock-denied:control ', b'landlock-denied:control+foreign ',
                                   b'landlock-denied:control+foreign+compat+keys ',
                                   b'landlock-denied:control+foreign+compat+hls ',
                                   b'landlock-denied:control+foreign+keys+hls ',
                                   b'landlock-denied:control+foreign+compat+keys+hls ',
                                   b'landlock-denied:control+foreign+compat+keys+ticket+hls ',
                                   b'landlock-denied:control+foreign+compat+keys+ticket+hls+registry '])
def test_confined_requires_all_denials_with_phase(monkeypatch, committed, proof):
    child = Mock()
    child.stdout.read1.return_value = proof + (b'committed\n' if committed else b'updated-uncommitted\n')
    child.poll.side_effect = [None, -9]
    child.wait.return_value = -9
    launch = Mock(return_value=child)
    monkeypatch.setattr(drill.subprocess, 'Popen', launch)
    monkeypatch.setattr(drill.select, 'select', Mock(return_value=([child.stdout], [], [])))
    contender = Mock()
    monkeypatch.setattr(drill, 'refusal', contender)
    if proof == b'landlock-denied:control+foreign+compat+keys+ticket+hls+registry ':
        drill.rust_turn([], [], {}, committed=committed, confined=True)
        contender.assert_called_once()
    else:
        with pytest.raises(drill.RehearsalError, match='Landlock'):
            drill.rust_turn([], [], {}, committed=committed, confined=True)
        contender.assert_not_called()
    assert launch.call_args.kwargs['close_fds'] is True
    assert launch.call_args.kwargs['stdin'] == subprocess.DEVNULL
    child.kill.assert_called_once()
    child.wait.assert_called_once_with(timeout=5)


@pytest.mark.parametrize('changed', ['state/jellyfin-compat.sqlite', 'state/media-playback.sqlite', 'state/controller-master.key',
                                     'state/controller-jwt.key', 'state/media-ticket.key', 'hls/package/master.m3u8',
                                     'hls/package/360p/index.m3u8', 'hls/package/360p/segment_00000.ts'])
def test_confined_snapshot_detects_even_identical_replacement(tmp_path, changed):
    (tmp_path / 'state').mkdir()
    (tmp_path / 'hls/package/360p').mkdir(parents=True)
    for name in ('jellyfin-compat.sqlite', 'controller-master.key', 'controller-jwt.key', 'media-ticket.key',
                 'media-playback.sqlite'):
        (tmp_path / 'state' / name).touch()
    target = tmp_path / changed
    target.touch()
    before = drill.protected_snapshot(tmp_path)
    replacement = tmp_path / 'replacement'
    replacement.touch()
    replacement.replace(target)
    assert drill.protected_snapshot(tmp_path) != before


@pytest.mark.parametrize('anonymous,status,data', [(401, 200, b'clip'), (200, 200, b'clip'),
                                                  (401, 401, b'clip'), (401, 200, b'wrong')])
def test_original_cookie_alone_must_return_exact_clip(anonymous, status, data):
    client = Mock()
    client.get.side_effect = [Mock(status_code=anonymous), Mock(status_code=status, content=data)]
    digest = drill.hashlib.sha256(b'clip').hexdigest()
    if (anonymous, status, data) == (401, 200, b'clip'):
        drill.verify_content_cookie(client, '/content', 'original', digest)
        client.get.assert_called_with('/content', headers={'Cookie': 'ozma_media_content=original'})
        assert client.get.call_args_list[0].kwargs == {}
    else:
        with pytest.raises(drill.RehearsalError):
            drill.verify_content_cookie(client, '/content', 'original', digest)


@pytest.mark.parametrize('failure', ['fd', 'overwrite', 'create'])
def test_confined_checks_descriptor_refusal_and_sentinels(tmp_path, monkeypatch, failure):
    base = Mock()
    base._write_private_new_file.side_effect = lambda path, data: path.write_bytes(data)
    base._require_private_file.side_effect = lambda path, label: path.stat()
    run = Mock(return_value=subprocess.CompletedProcess([], 1 if failure == 'fd' else 76, b'', b''))
    monkeypatch.setattr(drill.subprocess, 'run', run)
    with pytest.raises(drill.RehearsalError, match='descriptor' if failure == 'fd' else 'Outside-state'):
        with drill.canaries(tmp_path, [], {}, base):
            fd, = run.call_args.kwargs['pass_fds']
            assert drill.os.get_inheritable(fd)
            if failure == 'overwrite':
                (tmp_path / 'foreign/sentinel').write_bytes(b'changed')
            elif failure == 'create':
                (tmp_path / 'forbidden').touch()
            else:
                pytest.fail('descriptor leak accepted')


def test_rollback_requires_original_timestamp_and_unchanged_other_tables(tmp_path):
    index = tmp_path / 'index.sqlite'
    seed = drill.progress('item', timestamp='original')
    with closing(sqlite3.connect(index)) as db:
        db.execute('''CREATE TABLE media_playback_progress(principal_scope,work_id,edition_id,
                      position_ms,duration_ms,watched,updated_at)''')
        db.execute('CREATE TABLE other(value)')
        db.execute('INSERT INTO media_playback_progress VALUES (?,?,?,?,?,?,?)', tuple(seed.values()))
        db.commit()
        before = drill.inspect(index, seed)
        db.execute('UPDATE media_playback_progress SET position_ms=1750')
        db.rollback()
        assert drill.inspect(index, seed) == before
        db.execute('INSERT INTO other VALUES (1)')
        db.commit()
        assert drill.inspect(index, seed) != before
        db.execute("UPDATE media_playback_progress SET updated_at='changed'")
        db.commit()
        with pytest.raises(drill.RehearsalError, match='stored progress'):
            drill.inspect(index, seed)


def test_seed_snapshot_does_not_create_or_ignore_wal(tmp_path):
    index = tmp_path / 'index.sqlite'
    seed = drill.progress('item', timestamp='original')
    with closing(sqlite3.connect(index)) as db:
        db.execute('PRAGMA journal_mode=WAL')
        db.execute('''CREATE TABLE media_playback_progress(principal_scope,work_id,edition_id,
                      position_ms,duration_ms,watched,updated_at)''')
        db.execute('INSERT INTO media_playback_progress VALUES (?,?,?,?,?,?,?)', tuple(seed.values()))
        db.commit()
    drill.inspect(index, seed, clean_seed=True)
    assert not list(tmp_path.glob('index.sqlite-*'))
    with closing(sqlite3.connect(index)) as db:
        db.execute('UPDATE media_playback_progress SET position_ms=1750')
        db.commit()
        with pytest.raises(drill.RehearsalError, match='sidecars'):
            drill.inspect(index, seed, clean_seed=True)
        with pytest.raises(drill.RehearsalError, match='stored progress'):
            drill.inspect(index, seed)


def test_loaded_gets_reject_even_one_wrong_response():
    expected = drill.progress('item', committed=True)
    assert drill.loaded_reads(lambda: expected, expected) == 20
    for key, value in [('position_ms', 500), ('watched', 0), ('updated_at', 'old'),
                       ('edition_id', 'other'), ('principal_scope', 'other')]:
        replies = iter([expected] * 19 + [{**expected, key: value}])
        with pytest.raises(drill.RehearsalError, match='mismatch'):
            drill.loaded_reads(lambda: next(replies), expected)


@pytest.mark.parametrize('column', ['session_id', 'generation', 'token_digest', 'state', 'last_sequence',
                                    'position_ms', 'active', 'expired', 'invalidated'])
def test_registry_requires_exact_surviving_lease(tmp_path, column):
    path = tmp_path / 'registry.sqlite'
    lease = dict(session_id='session', generation=1, lease_token='private')
    session = (lease, 'playing', 1, 650, False)
    with closing(sqlite3.connect(path)) as db:
        db.execute('''CREATE TABLE playback_owner_sessions(session_id,generation,token_digest,state,
                      last_sequence,position_ms,active,expired,invalidated)''')
        db.execute("INSERT INTO playback_owner_sessions VALUES ('session',1,?,'playing',1,650,1,0,0)",
                   (drill.hashlib.sha256(b'private').digest(),))
        db.commit()
        before = drill.registry_snapshot(path, session)
        db.execute('CREATE TABLE other(value)')
        assert drill.registry_snapshot(path, session) != before
        db.execute(f'UPDATE playback_owner_sessions SET {column}=NULL')
        db.commit()
        with pytest.raises(drill.RehearsalError, match='Registry lease drift'):
            drill.registry_snapshot(path, session)


@pytest.mark.parametrize('status,text', [(200, ''), (401, ''), (422, ''), (409, 'private')])
def test_stale_command_requires_conflict_without_token(status, text):
    client = Mock()
    client.post.return_value = Mock(status_code=status, text=text)
    lease = dict(session_id='session', generation=1, lease_token='private')
    with pytest.raises(drill.RehearsalError) as error:
        drill.lease_event(client, lease, 4, 'playing', 0, stale=True)
    assert 'private' not in str(error.value)
    client.post.assert_called_once_with('/api/v1/media/playback/event',
                                        json=dict(lease, sequence=4, event='playing', position_ms=0))


def test_index_requires_exactly_one_expected_row(tmp_path):
    index = tmp_path / 'index.sqlite'
    expected = drill.progress('item', committed=True)
    with closing(sqlite3.connect(index)) as db:
        db.execute('''CREATE TABLE media_playback_progress(principal_scope,work_id,edition_id,
                      position_ms,duration_ms,watched,updated_at)''')
        for count in range(3):
            if count == 1:
                drill.inspect(index, expected)
            else:
                with pytest.raises(drill.RehearsalError, match='stored progress'):
                    drill.inspect(index, expected)
            db.execute('INSERT INTO media_playback_progress VALUES (?,?,?,?,?,?,?)', tuple(expected.values()))
            db.commit()

def test_progress_change_cannot_mask_hls_row_changes(tmp_path):
    index = tmp_path / 'index.sqlite'
    package = tmp_path / 'package'
    seed = drill.progress('item', timestamp='original')
    with closing(sqlite3.connect(index)) as db:
        db.execute('''CREATE TABLE media_playback_progress(principal_scope,work_id,edition_id,
                      position_ms,duration_ms,watched,updated_at)''')
        db.execute('INSERT INTO media_playback_progress VALUES (?,?,?,?,?,?,?)', tuple(seed.values()))
        db.execute('CREATE TABLE media_hls_sessions(session_id,package_root,state,grant_id)')
        db.execute("INSERT INTO media_hls_sessions VALUES ('package',?,'ready','original')", (str(package),))
        db.commit()
        before = drill.inspect(index, seed, package=package)
        db.execute('UPDATE media_playback_progress SET position_ms=1750')
        db.commit()
        changed = dict(seed, position_ms=1750)
        after = drill.inspect(index, changed, package=package)
        assert before[0] == after[0] and before[1] != after[1]
        db.execute("UPDATE media_hls_sessions SET grant_id='other'")
        db.commit()
        assert drill.inspect(index, changed, package=package)[0] != before[0]
        with pytest.raises(drill.RehearsalError, match='HLS index drift'):
            drill.inspect(index, changed, package=package, stopped=True)

@pytest.mark.parametrize('accepted', range(4))
def test_invalid_access_requires_each_denial(accepted):
    client = Mock()
    responses = [Mock(status_code=200 if i == accepted else 401) for i in range(4)]
    client.get.side_effect = [responses[0], responses[1], responses[3]]
    client.post.return_value = responses[2]
    with pytest.raises(drill.RehearsalError, match='Invalid compatibility'):
        drill.invalid_access(client, {'PlaySessionId': 'session'}, '/master.m3u8?api_key=secret')

def test_audit_detects_repeated_same_value_updates(tmp_path):
    path = tmp_path / 'compat.sqlite'
    with closing(sqlite3.connect(path)) as db:
        for table in ('compat_sessions', 'compat_session_hls', 'compat_tokens', 'compat_stream_tickets'):
            db.execute(f'CREATE TABLE {table}(value)')
        db.execute('INSERT INTO compat_sessions VALUES (1)')
        db.commit()
        drill.audit_compat(path)
        for _ in range(2):
            db.execute('UPDATE compat_sessions SET value=1')
        db.execute('INSERT INTO compat_session_hls VALUES (1)')
        db.execute('DELETE FROM compat_session_hls')
        db.commit()
        assert db.execute('SELECT action FROM rehearsal_events ORDER BY rowid').fetchall() == [
            ('compat_sessions:UPDATE',), ('compat_sessions:UPDATE',),
            ('compat_session_hls:INSERT',), ('compat_session_hls:DELETE',)]
