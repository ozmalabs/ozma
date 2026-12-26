# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Picker and transport regression without a display, subprocess or server."""
import tkinter as tk
from tkinter import ttk
import unittest
from unittest.mock import MagicMock, Mock, patch

from ozma_media_desktop.app import MediaDesktopApp
from ozma_media_desktop.declarations import load_declarations
from ozma_media_desktop.native_process import PlaybackStatus


class Results:
    """Tk keeps ACTIVE=0 even when no list row has been chosen."""
    def __init__(self, *args, **kwargs):
        self.rows = []
        self.active = 0
        self.selected = ()
        self.keys = {}

    def bind(self, key, callback, **kwargs): self.keys[key] = callback
    def configure(self, **kwargs): pass
    def grid(self, **kwargs): pass
    def yview(self, *args): pass
    def see(self, index): pass
    def focus_set(self): pass
    def size(self): return len(self.rows)
    def index(self, index): return self.active
    def activate(self, index): self.active = index
    def curselection(self): return self.selected
    def selection_set(self, index): self.selected = (index,)
    def selection_clear(self, *args): self.selected = ()
    def delete(self, *args): self.rows.clear()
    def insert(self, where, label): self.rows.append(label)


class PickerRecovery(unittest.TestCase):
    def setUp(self):
        root = tk.Tcl()  # Real variable traces, no Tk window system.
        self.shortcuts = {}
        root.bind_all = self.shortcuts.__setitem__
        for method in ('title', 'geometry', 'minsize', 'rowconfigure', 'columnconfigure', 'protocol', 'after'):
            setattr(root, method, Mock())
        with patch.multiple(ttk, **{name: (lambda *args, **kwargs: MagicMock()) for name in (
                'Style', 'Frame', 'LabelFrame', 'Button', 'Label', 'Entry', 'Combobox',
                'Scrollbar', 'Progressbar', 'Checkbutton')}), patch.object(tk, 'Listbox', Results):
            self.app = MediaDesktopApp(root, load_declarations(), [], Mock())
        app = self.app
        app.connected = True
        app.status = PlaybackStatus(connected=True, state='paused')
        self.rows = app.results_list
        self.items = [dict(title='Same title', provider='Library', work_id='work',
                           edition_id=edition, position_ms=62000, duration_ms=180000)
                      for edition in ('original', 'extended')]
        app._on_catalog_result(dict(action='continue-watching', ok=True, data={'items':self.items}))

    def press(self, key):
        self.assertEqual(self.rows.keys[key](None), 'break')

    def test_enter_needs_an_explicit_choice_among_duplicates(self):
        self.press('<Return>')
        self.app.backend.submit_catalog.assert_not_called()
        self.assertFalse(self.app._control_available('media.play'))
        self.assertIn('Up/Down', self.app.error_var.get())
        self.press('<End>')
        self.press('<KP_Enter>')
        self.app.backend.submit_catalog.assert_called_once_with(
            'select', 'catalog-1', work_id='work', edition_id='extended')

    def test_same_title_and_time_show_distinct_edition_before_long_title(self):
        for item in self.items:
            item['title'] = 'Long title ' * 30
        self.app._on_catalog_result(dict(action='continue-watching', ok=True, data={'items':self.items}))
        for row, edition in zip(self.rows.rows, ('original', 'extended')):
            self.assertIn(edition, row[:55])
            self.assertIn('Resume at 01:02 / 03:00', row)

    def test_manual_edit_retires_row_and_its_feedback(self):
        app = self.app
        self.press('<Home>')
        app.edition_var.set('manual')
        self.assertEqual(self.rows.curselection(), ())
        self.assertNotIn('original', app.offer_var.get())
        self.press('<Return>')
        app.backend.submit_catalog.assert_not_called()
        self.assertEqual(app.edition_var.get(), 'manual')
        self.assertTrue(app._control_available('media.play'))

    def test_failed_old_lookup_does_not_discredit_new_row(self):
        app = self.app
        self.press('<Home>')
        self.press('<Return>')
        self.press('<Down>')
        app._on_catalog_result(dict(action='select', ok=False, message='old lookup failed',
                                    request=dict(work_id='work', edition_id='original')))
        self.assertIn('extended', app.offer_var.get())
        self.assertNotIn('unavailable', app.offer_var.get())
        self.assertNotIn('old lookup failed', app.error_var.get())
        self.assertTrue(app._control_available('media.play'))
        app.backend.submit_tracks.assert_not_called()
        app.backend.submit_control.assert_not_called()

    def test_late_success_cannot_unlock_a_failed_edition(self):
        app = self.app
        self.press('<End>')
        self.press('<Return>')
        app._on_catalog_result(dict(action='select', ok=False, message='unavailable',
                                    request=dict(work_id='work', edition_id='extended')))
        self.press('<Home>')
        self.press('<Return>')
        self.press('<End>')
        self.shortcuts['<Alt-Key-1>'](None)
        self.assertIn('Wait', app.error_var.get())
        original = dict(work_id='work', edition_id='original')
        app._on_catalog_result(dict(action='select', ok=True, request=original,
                                    data={'offer':dict(original, offer_id='old')}))
        self.assertFalse(app._control_available('media.play'))
        self.assertIn('Stale', app.error_var.get())
        self.assertIn('extended', app.offer_var.get())
        app.backend.submit_tracks.assert_not_called()
        app.backend.submit_control.assert_not_called()

    def test_single_result_enter_preserves_explicit_manual_target(self):
        app = self.app
        app._on_catalog_result(dict(action='continue-watching', ok=True, data={'items':self.items[:1]}))
        app.work_var.set('manual')
        app.edition_var.set('other')
        self.press('<Return>')
        app.backend.submit_catalog.assert_not_called()
        self.assertEqual(app.work_var.get(), 'manual')
        app._on_catalog_result(dict(action='continue-watching', ok=True, data={'items':self.items[:1]}))
        self.press('<Return>')
        app.backend.submit_catalog.assert_called_once_with(
            'select', 'catalog-1', work_id='work', edition_id='original')

    def test_manual_lookup_change_does_not_leave_resolving_or_hide_stop_error(self):
        app = self.app
        app.work_var.set('manual')
        app.edition_var.set('first')
        app._do_select()
        app.edition_var.set('second')
        app.error_var.set('media.stop failed: owner disconnected')
        app._on_catalog_result(dict(action='select', ok=False, message='offline',
                                    request=dict(work_id='manual', edition_id='first')))
        self.assertNotIn('Resolving', app.offer_var.get())
        self.assertNotIn('unavailable', app.offer_var.get())
        self.assertNotIn('first', app.tracks_status_var.get())
        self.assertIn('media.stop failed', app.error_var.get())
        self.assertFalse(app.catalog_busy)

    def test_long_common_edition_prefix_keeps_distinct_suffix(self):
        for item in self.items:
            item['edition_id'] = 'catalog:' + 'x' * 80 + ':' + item['edition_id']
        self.app._on_catalog_result(dict(action='continue-watching', ok=True, data={'items':self.items}))
        self.assertIn('original', self.rows.rows[0][:55])
        self.assertIn('extended', self.rows.rows[1][:55])
        self.press('<End>')
        self.assertEqual(self.app.edition_var.get(), self.items[1]['edition_id'])

    def test_selection_change_retires_only_lookup_errors(self):
        app = self.app
        self.press('<Home>')
        self.press('<Return>')
        app._on_catalog_result(dict(action='select', ok=False, message='unavailable',
                                    request=dict(work_id='work', edition_id='original')))
        self.press('<Down>')
        self.assertNotIn('unavailable', app.error_var.get())
        app.error_var.set('Playback owner disconnected')
        self.press('<Home>')
        self.assertEqual(app.error_var.get(), 'Playback owner disconnected')

    def test_failed_lookup_blocks_play_until_retry_and_stop_remains_direct(self):
        app = self.app
        self.press('<End>')
        self.press('<Return>')
        request = dict(work_id='work', edition_id='extended')
        app._on_catalog_result(dict(action='select', ok=False, message='offline', request=request))
        self.assertFalse(app._control_available('media.play'))
        self.assertIn('offline', app.error_var.get())
        self.assertIn('Retry', app.offer_var.get())
        self.assertEqual(self.rows.curselection(), (1,))
        self.press('<Return>')
        self.assertFalse(app._control_available('media.play'))
        self.assertIn(app.task_buttons['media.stop'], app.focus_order)
        self.assertEqual(self.shortcuts['<Alt-Key-5>'](None), 'break')
        app.backend.submit_control.assert_called_once_with('media.stop','stop','stop')
        self.shortcuts['<Alt-Key-5>'](None)
        self.assertEqual(app.backend.submit_control.call_count, 1)
        app._on_command_result(dict(task_id='media.stop', ok=True))
        app._on_catalog_result(dict(action='select', ok=True, request=request,
                                    data={'offer':dict(request, offer_id='offer')}))
        self.assertTrue(app._control_available('media.play'))
        self.assertEqual(app.backend.submit_control.call_count, 1)
        app.backend.submit_tracks.assert_called_once_with('offer', 'tracks-3')

    def test_failed_shelf_keeps_target_and_stop(self):
        app = self.app
        self.press('<End>')
        app._do_continue_watching()
        app._on_catalog_result(dict(action='continue-watching', ok=False, message='offline'))
        self.assertEqual(self.rows.curselection(), (1,))
        self.assertEqual(app.edition_var.get(), 'extended')
        self.assertTrue(app._control_available('media.stop'))
        self.assertIn('offline',app.error_var.get())
        app.backend.submit_control.assert_not_called()


if __name__ == '__main__':
    unittest.main()
