"""Drive the Linux chooser against the node's isolated fixture socket."""

from pathlib import Path
import sys
import tkinter as tk

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / 'controller'))
from pair_picker import Picker  # noqa: E402


def exercise():
    if ui.session is None:
        root.quit()
        return
    if ui.data and not ui.reviewed:
        for box, index in zip(ui.boxes, (0, 1)):
            box.current(index)
            box.event_generate('<<ComboboxSelected>>')
        identity = ('bob', 'viewer')
        if 'recipients' in ui.data:
            assert ui.recipient.current() == -1 and ui.prepare.instate(['disabled'])
            ui.recipient.current(1)
            ui.recipient.event_generate('<<ComboboxSelected>>')
            identity = ('eve', 'tablet', 'b' * 64)
        summary = ui.summary.get('1.0', 'end')
        assert all(label in summary for label in ('private title', 'live', *identity))
        ui.prepare.invoke()
    root.after(50, exercise)


root = tk.Tk()
ui = Picker(root)
ui.discover.invoke()
root.after(50, exercise)
root.after(10000, root.quit)
root.mainloop()
assert 'Offer prepared.' in ui.summary.get('1.0', 'end')
ui.close()
