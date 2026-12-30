"""Local Linux source chooser. Run with python3 controller/pair_picker.py."""

import json
import os
import queue
import socket
import stat
import struct
import threading
import time


MAX_LINE = 65536
TIMEOUT = 5.0
LIFETIME = 90.0
FAILURE = 'Could not complete the request. Check Setup and discover again.'
EXPIRED = 'Selection expired. Discover sources again.'


def _connect(stream):
    path = os.environ.get('OZMA_PAIR_PICKER_SOCKET', '')
    if not os.path.isabs(path):
        raise ValueError
    uid = os.getuid()
    parent = os.lstat(os.path.dirname(path))
    if (not stat.S_ISDIR(parent.st_mode) or parent.st_uid != uid
            or stat.S_IMODE(parent.st_mode) != 0o700):
        raise PermissionError
    endpoint = os.lstat(path)
    if not stat.S_ISSOCK(endpoint.st_mode) or endpoint.st_uid != uid:
        raise PermissionError
    stream.settimeout(TIMEOUT)
    stream.connect(path)
    creds = struct.Struct('iII')
    _, peer, _ = creds.unpack(stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, creds.size))
    if peer != uid:
        raise PermissionError


def _unique(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError
    return obj


def _read(stream):
    deadline = time.monotonic() + TIMEOUT
    data = bytearray()
    while len(data) <= MAX_LINE:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError
        stream.settimeout(remaining)
        chunk = stream.recv(min(8192, MAX_LINE + 1 - len(data)))
        if not chunk:
            raise ConnectionError
        data.extend(chunk)
        if b'\n' in chunk:
            if data.index(b'\n') != len(data) - 1:
                raise ValueError
            return json.loads(data.decode('utf-8'), object_pairs_hook=_unique)
    raise ValueError


def _inventory(data):
    fields = {'recipient', 'client', 'target'}
    if not isinstance(data, dict) or data.keys() != fields | {'windows', 'cameras', 'minutes'}:
        raise ValueError
    if type(data['minutes']) is not int or not 1 <= data['minutes'] <= 30:
        raise ValueError
    labels = [data[key] for key in fields]
    for key in ('windows', 'cameras'):
        if not isinstance(data[key], list):
            raise ValueError
        # Some window titles contain invisible Unicode formatting characters.
        # Keep other candidates usable and retain every index and XID suffix.
        if key == 'windows':
            data[key] = [''.join(c if c.isprintable() else ' ' for c in s)
                         if isinstance(s, str) else s for s in data[key]]
        labels.extend(data[key])
    if any(not isinstance(s, str) or not s.strip() or not s.isprintable() for s in labels):
        raise ValueError
    return data


class Selection:
    """One worker owns the stream from discovery through confirmation."""

    def __init__(self):
        self.results = queue.Queue()
        self.choice = queue.Queue()
        self.stream = None
        self.cancelled = threading.Event()

    def cancel(self):
        self.cancelled.set()
        self.choice.put(None)
        if self.stream is not None:
            try:
                self.stream.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass  # Already closed or still connecting.

    def run(self):
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
                self.stream = stream
                _connect(stream)
                if self.cancelled.is_set():
                    return
                stream.sendall(b'list\n')
                data = _inventory(_read(stream))
                expires = time.monotonic() + LIFETIME
                self.results.put((data, expires))
                selection = self.choice.get(timeout=LIFETIME)
                if selection is None or self.cancelled.is_set():
                    return
                if time.monotonic() >= expires:
                    raise queue.Empty
                window, camera = selection
                request = {'window': window, 'camera': camera}
                stream.settimeout(TIMEOUT)
                stream.sendall(json.dumps(request).encode('ascii') + b'\n')
                reply = _read(stream)
                if not isinstance(reply, dict) or list(reply) != ['prepared'] or reply['prepared'] is not True:
                    raise ValueError
            self.results.put('Offer prepared. Review and send it separately in Setup.')
        except queue.Empty:
            self.results.put(EXPIRED)
        except (OSError, ValueError, RecursionError, OverflowError):
            self.results.put(FAILURE)


class Picker:
    def __init__(self, root):
        import tkinter as tk
        from tkinter import ttk
        from tkinter.scrolledtext import ScrolledText

        self.root = root
        self.session = self.data = self.reviewed = None
        root.title('Ozma • Prepare a view-only offer')
        root.protocol('WM_DELETE_WINDOW', self.close)
        panel = ttk.Frame(root, padding=16)
        panel.pack(fill='both', expand=True)
        ttk.Label(panel, text='Choose a window and camera. Review and send separately in Setup.').pack(anchor='w')
        self.discover = ttk.Button(panel, text='Discover sources', command=self.start)
        self.discover.pack(anchor='w', pady=10)
        self.boxes = []
        for title in ('Window', 'Camera'):
            ttk.Label(panel, text=title).pack(anchor='w')
            box = ttk.Combobox(panel, state='disabled', exportselection=False)
            box.pack(fill='x', pady=(2, 10))
            box.bind('<<ComboboxSelected>>', self.review)
            self.boxes.append(box)
        self.summary = ScrolledText(panel, width=62, height=10, wrap='char', state='disabled',
                                    font='TkDefaultFont', padx=8, pady=8, exportselection=False)
        self.summary.pack(fill='both', expand=True)
        buttons = ttk.Frame(panel)
        buttons.pack(fill='x', pady=(12, 0))
        self.prepare = ttk.Button(buttons, text='Prepare offer', command=self.submit, state='disabled')
        self.prepare.pack(side='right')
        ttk.Button(buttons, text='Cancel', command=self.close).pack(side='right', padx=8)
        self.display('Discover sources to begin. You will have 90 seconds to choose.')

    def display(self, text):
        self.summary.configure(state='normal')
        self.summary.delete('1.0', 'end')
        self.summary.insert('1.0', text)
        self.summary.configure(state='disabled')

    def reset(self, message):
        if self.session:
            self.session.cancel()
        self.session = self.data = self.reviewed = None
        for box in self.boxes:
            box.set('')
            box.configure(values=(), state='disabled')
        self.discover.configure(state='normal')
        self.prepare.configure(state='disabled')
        self.display(message)

    def close(self):
        if self.session:
            self.session.cancel()
        self.root.destroy()

    def start(self):
        self.reset('Discovering sources…')
        self.discover.configure(text='Refresh sources')
        self.session = Selection()
        threading.Thread(target=self.session.run, daemon=True).start()
        self.poll(self.session)

    def poll(self, session):
        if session is not self.session:
            return
        try:
            result = session.results.get_nowait()
        except queue.Empty:
            pass
        else:
            if isinstance(result, str):
                self.reset(result)
                return
            self.data, self.expires = result
            for box, key in zip(self.boxes, ('windows', 'cameras')):
                values = [f'{i}. {s}' for i, s in enumerate(self.data[key], 1)]
                box.configure(values=values, state='readonly')
            self.review()
        if self.data and time.monotonic() >= self.expires:
            self.reset(EXPIRED)
            return
        self.root.after(50, self.poll, session)

    def review(self, event=None):
        if not self.data:
            return
        d = self.data
        w, c = (box.current() for box in self.boxes)
        self.reviewed = (w, c) if min(w, c) >= 0 else None
        self.prepare.configure(state='normal' if self.reviewed else 'disabled')
        sources = ('Choose both sources within 90 seconds.' if d['windows'] and d['cameras']
                   else 'A window and camera are required. Refresh to try again.')
        if self.reviewed:
            sources = f"Window: {w + 1}. {d['windows'][w]}\nCamera: {c + 1}. {d['cameras'][c]}"
        self.display(f"View only • Expires in {d['minutes']} min\n"
                     f"Recipient: {d['recipient']}\nClient: {d['client']}\nTarget: {d['target']}\n\n{sources}")

    def submit(self):
        if not self.reviewed or self.reviewed != tuple(box.current() for box in self.boxes):
            return
        if time.monotonic() >= self.expires:
            self.reset(EXPIRED)
            return
        self.session.choice.put(self.reviewed)
        self.reviewed = self.data = None
        for widget in (*self.boxes, self.prepare, self.discover):
            widget.configure(state='disabled')
        self.display('Preparing offer…')


if __name__ == '__main__':
    import tkinter as tk

    root = tk.Tk()
    Picker(root)
    root.mainloop()
