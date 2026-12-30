"""Two isolated Ozma sharing managers, a private owner channel and a loopback peer."""

import json
from contextlib import contextmanager
import multiprocessing as mp
from pathlib import Path
import socket
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from publisher import Publisher
from receiver import Receiver


def send(stream, value):
    stream.write(json.dumps(value, allow_nan=False).encode() + b'\n')
    stream.flush()


def receive(stream):
    line = stream.readline(8193)
    if not line.endswith(b'\n') or len(line) > 8192:
        raise ConnectionError('Missing or oversized controller reply')
    return json.loads(line)


def alice(root, commands, peer):
    elapsed = 0

    def clock():
        return time.monotonic() + elapsed

    publisher = Publisher(root, monotonic=clock)
    with peer, commands, peer.makefile('rwb') as stream:
        while True:
            command = commands.recv()
            if command == 'stop':
                publisher.withdraw()
                return
            if command == 'request':
                send(stream, publisher.request(receive(stream)))
            elif command == 'offer':
                send(stream, publisher.offer())
            elif command == 'restart':
                publisher = Publisher(root, monotonic=clock)
            elif command == 'expire':
                elapsed += 1801
            else:
                # Only Alice's private control channel can authorize changes.
                {'approve': publisher.approve, 'withdraw': publisher.withdraw,
                 'replace': publisher.replace_camera}[command]()
            commands.send('ok')


@contextmanager
def paired(root):
    context = mp.get_context('spawn')
    owner, child = context.Pipe()
    # Pair before spawning; close the listener before exchanging any messages.
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen(1)
        client = socket.create_connection(listener.getsockname(), timeout=10)
        server, address = listener.accept()
        if address != client.getsockname():
            raise ConnectionError('Unexpected peer')
    server.settimeout(10)
    process = context.Process(target=alice, args=(root / 'alice', child, server))
    process.start()
    child.close()
    server.close()

    def command(name):
        owner.send(name)
        if not owner.poll(10) or owner.recv() != 'ok':
            raise RuntimeError(f'Alice did not confirm {name}')

    try:
        with client, client.makefile('rwb') as stream:
            yield command, stream
    finally:
        if process.is_alive():
            try:
                owner.send('stop')
            except BrokenPipeError:
                pass
        owner.close()
        process.join(5)
        if process.is_alive():
            process.terminate()
            process.join()
        if process.exitcode:
            raise RuntimeError('Publisher exited abnormally')


def exercise(root):
    with paired(root) as (command, stream):
        return scenario(root / 'bob', command, stream)


def scenario(root, command, stream):
    elapsed = 0
    bob = Receiver(root, monotonic=lambda: time.monotonic() + elapsed)
    trace = []

    def record(label, expected):
        tiles = bob.views()
        if tiles != expected:
            raise RuntimeError(f'Unexpected projection after {label}')
        trace.append({'step': label, 'tiles': tiles})

    def exchange(request):
        send(stream, request)
        command('request')
        reply = receive(stream)
        bob.apply(reply)
        return reply

    both = ['window', 'camera']
    for action in ('withdraw', 'replace', 'restart', 'partition', 'disconnect'):
        command('offer')
        offer = receive(stream)
        request = bob.review(offer)
        if exchange(request)['state'] != 'pending':
            raise RuntimeError('Expected pending consent')
        record('pending', [])
        command('approve')
        active = exchange(request)
        if exchange(request) != active:
            raise RuntimeError('Retry changed the admission')
        record('approved and retried', both)
        if action == 'partition':
            # Withhold any withdrawal message. Only Bob's monotonic clock advances.
            command('withdraw')
            elapsed += 1801
        elif action == 'disconnect':
            bob.disconnect()
        else:
            command(action)
            exchange(request)
        record(action, [])
        bob.apply(active)
        record('delayed success', [])
        bob = Receiver(root, monotonic=lambda: time.monotonic() + elapsed)
        bob.apply(active)
        record('receiver restart', [])
    return trace


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        print(json.dumps(exercise(Path(tmp)), indent=2))
