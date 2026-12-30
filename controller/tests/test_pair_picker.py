import json
import os
import select
import socket
import struct
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

try:
    from controller import pair_picker as picker
except ModuleNotFoundError:
    import pair_picker as picker


DATA = dict(windows=['Editor', 'Slides'], cameras=['Desk', 'Desk'],
            recipient='Alice', client='Laptop', target='Room', minutes=15)
LINE = json.dumps(DATA).encode() + b'\n'
ALICE = dict(recipient='Alice', client='Laptop', peer_sha256='a' * 64)
BOB = dict(recipient='Bob', client='Tablet', peer_sha256='b' * 64)
MULTI = dict(windows=DATA['windows'], cameras=DATA['cameras'], target='Room', minutes=15,
             recipients=[ALICE, BOB])


class InventoryTests(unittest.TestCase):
    def test_recipients(self):
        entries = [dict(ALICE, recipient=str(i), peer_sha256=f'{i:064x}') for i in range(33)]
        for count in (1, 32):
            data = dict(MULTI, recipients=entries[:count])
            self.assertEqual(picker._inventory(data), data)
        for recipients in ([], entries, ALICE, [None], [dict(ALICE, extra=True)],
                           [dict(ALICE, recipient=[])], [dict(ALICE, client=' ')],
                           [dict(ALICE, recipient='A\nB')], [dict(ALICE, client='A\u202eB')],
                           [ALICE, dict(BOB, recipient='Alice')],
                           [ALICE, dict(BOB, peer_sha256=ALICE['peer_sha256'])]):
            with self.subTest(recipients=recipients), self.assertRaises(ValueError):
                picker._inventory(dict(MULTI, recipients=recipients))
        for pin in (None, 'a' * 63, 'a' * 65, 'A' * 64, 'g' * 64, 'a' * 64 + '\n'):
            with self.subTest(pin=pin), self.assertRaises(ValueError):
                picker._inventory(dict(MULTI, recipients=[dict(ALICE, peer_sha256=pin)]))
        for key in ('recipient', 'client'):
            with self.assertRaises(ValueError):
                picker._inventory(dict(MULTI, **{key: DATA[key]}))


class SocketFixture(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = os.path.join(directory.name, 'picker.sock')
        env = patch.dict(os.environ, OZMA_PAIR_PICKER_SOCKET=self.path)
        env.start()
        self.addCleanup(env.stop)
        self.server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(self.server.close)
        self.server.bind(self.path)
        self.server.listen()
        self.server.settimeout(2)

    def accept(self):
        conn, _ = self.server.accept()
        self.addCleanup(conn.close)
        conn.settimeout(2)
        stream = conn.makefile('rb', buffering=0)
        self.addCleanup(stream.close)
        self.assertEqual(stream.readline(), b'list\n')
        return conn, stream

    def start(self):
        session = picker.Selection()
        worker = threading.Thread(target=session.run, daemon=True)
        worker.start()
        self.addCleanup(worker.join, 2)
        self.addCleanup(session.cancel)
        return session

    def test_private_endpoint(self):
        stream = Mock()
        stream.getsockopt.return_value = struct.pack('iII', 1, os.getuid() + 1, 1)
        with self.assertRaises(PermissionError):
            picker._connect(stream)
        stream.getsockopt.assert_called_once_with(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
        os.chmod(os.path.dirname(self.path), 0o750)
        self.assertEqual(self.start().results.get(timeout=2), picker.FAILURE)
        os.environ['OZMA_PAIR_PICKER_SOCKET'] = 'relative.sock'
        self.assertEqual(self.start().results.get(timeout=2), picker.FAILURE)
        self.assertFalse(select.select([self.server], [], [], 0)[0])

    def test_bad_inventory(self):
        for line in (b'{}\n', b'\xff\n', LINE + b'{}\n', b'x' * 65537,
                     LINE.replace(b'15', b'true'), LINE.replace(b'"Desk"', b'null'),
                     LINE.replace(b'Alice', b'Alice\\nBob')):
            session = self.start()
            conn, _ = self.accept()
            conn.sendall(line)
            self.assertEqual(session.results.get(timeout=2), picker.FAILURE)

    def test_ack_requires_true_only(self):
        for reply in (b'{"prepared":1}', b'{"prepared":true,"extra":0}',
                      b'{"prepared":false,"prepared":true}', b'private error'):
            session = self.start()
            conn, stream = self.accept()
            conn.sendall(LINE)
            self.assertEqual(session.results.get(timeout=2)[0], DATA)
            session.choice.put((0, 1))
            self.assertEqual(json.loads(stream.readline()), {'window': 0, 'camera': 1})
            conn.sendall(reply + b'\n')
            self.assertEqual(session.results.get(timeout=2), picker.FAILURE)
            self.assertEqual(stream.read(1), b'')

    def test_timeout_and_expiry(self):
        with patch.object(picker, 'TIMEOUT', 0.1):
            session = self.start()
            _, stream = self.accept()
            self.assertEqual(session.results.get(timeout=2), picker.FAILURE)
            self.assertEqual(stream.read(1), b'')
        with patch.object(picker, 'LIFETIME', 0.1):
            session = self.start()
            conn, stream = self.accept()
            conn.sendall(LINE)
            session.results.get(timeout=2)
            self.assertEqual(session.results.get(timeout=2), picker.EXPIRED)
            self.assertEqual(stream.read(1), b'')

    def open_picker(self):
        import tkinter as tk

        root = tk.Tk()
        ui = picker.Picker(root)
        self.addCleanup(lambda: ui.close() if root.children else None)

        def wait_for(predicate):
            deadline = time.monotonic() + 2
            while not predicate():
                self.assertLess(time.monotonic(), deadline)
                root.update()
                time.sleep(0.005)

        root.update()
        return root, ui, wait_for

    @unittest.skipUnless(os.getenv('DISPLAY'), 'requires a display or xvfb-run')
    def test_multi_picker(self):
        root, ui, wait_for = self.open_picker()
        for recipients in ([ALICE], [ALICE, BOB]):
            ui.discover.invoke()
            self.assertIsNone(ui.reviewed)
            self.assertNotIn(ALICE['peer_sha256'], ui.summary.get('1.0', 'end'))
            conn, stream = self.accept()
            conn.sendall(json.dumps(dict(MULTI, recipients=recipients)).encode() + b'\n')
            wait_for(lambda: ui.data is not None)
            self.assertTrue(ui.recipient.winfo_ismapped())
            self.assertEqual(ui.recipient.current(), -1)
            for box in ui.boxes:
                self.assertEqual(box.current(), -1)
                box.current(0)
                box.event_generate('<<ComboboxSelected>>')
            self.assertTrue(ui.prepare.instate(['disabled']))
            for index, entry in enumerate(recipients):
                ui.recipient.current(index)
                ui.recipient.event_generate('<<ComboboxSelected>>')
                self.assertFalse(ui.prepare.instate(['disabled']))
                for label in entry.values():
                    self.assertIn(label, ui.summary.get('1.0', 'end'))
        self.assertNotIn(ALICE['peer_sha256'], ui.summary.get('1.0', 'end'))
        ui.recipient.current(0)  # Changed without a review event.
        ui.prepare.invoke()
        self.assertFalse(select.select([conn], [], [], 0)[0])
        ui.recipient.current(1)
        ui.prepare.invoke()
        self.assertEqual(json.loads(stream.readline()), {'window': 0, 'camera': 0, 'recipient': 'Bob'})
        conn.sendall(b'{"prepared":true}\n')
        wait_for(lambda: ui.session is None)
        self.assertFalse(ui.recipient.winfo_ismapped())

    @unittest.skipUnless(os.getenv('DISPLAY'), 'requires a display or xvfb-run')
    def test_picker(self):
        root, ui, wait_for = self.open_picker()
        self.assertFalse(select.select([self.server], [], [], 0)[0])
        ui.discover.invoke()
        _, previous = self.accept()
        ui.discover.invoke()  # Refresh while the first discovery is stalled.
        self.assertEqual(previous.read(1), b'')
        conn, stream = self.accept()
        conn.sendall(LINE)
        wait_for(lambda: ui.data is not None)
        self.assertEqual([box.current() for box in ui.boxes], [-1, -1])
        for box in ui.boxes:
            self.assertTrue(ui.prepare.instate(['disabled']))
            box.current(1)
            box.event_generate('<<ComboboxSelected>>')
            root.update()
        review = ui.summary.get('1.0', 'end')
        for label in ('Alice', 'Laptop', 'Room', '15 min', 'View only', 'Slides', '2. Desk'):
            self.assertIn(label, review)
        self.assertFalse(select.select([conn], [], [], 0)[0])
        ui.prepare.invoke()
        self.assertEqual(json.loads(stream.readline()), {'window': 1, 'camera': 1})
        conn.sendall(b'{"prepared":true}\n')
        wait_for(lambda: ui.session is None)
        self.assertIn('send it separately in Setup', ui.summary.get('1.0', 'end'))
        self.assertEqual(stream.read(1), b'')
        ui.discover.invoke()
        conn, stream = self.accept()
        conn.sendall(LINE)
        wait_for(lambda: ui.data is not None)
        ui.close()
        self.assertEqual(stream.read(1), b'')
