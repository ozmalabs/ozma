# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""OZMA_PICKER_XVFB=1 xvfb-run -a python3 -m unittest tests.test_picker_xvfb -v"""
import os
from queue import Queue
import tkinter as tk
import tkinter.font as font
import unittest
from unittest.mock import Mock

from ozma_media_desktop.app import MediaDesktopApp
from ozma_media_desktop.declarations import load_declarations
from ozma_media_desktop.native_process import PlaybackStatus


@unittest.skipUnless(os.environ.get('OZMA_PICKER_XVFB') == '1', 'requires a private Xvfb display')
class PickerGui(unittest.TestCase):
    def setUp(self):
        self.root = tk.Tk()
        self.addCleanup(self.root.destroy)
        self.errors = []
        self.root.report_callback_exception = lambda *exc: self.errors.append(exc[1])
        self.backend = Mock(events=Queue())
        self.app = MediaDesktopApp(self.root, load_declarations(), [], self.backend)
        self.root.geometry('900x660')
        self.root.update()
        self.root.focus_force()
        self.app.connected = True
        self.app._apply_status(PlaybackStatus(connected=True, state='paused'))
        self.rows = self.app.results_list
        self.stop = self.app.task_buttons['media.stop']
        self.items = [dict(title='Synthetic title', work_id='work', edition_id=edition,
                           position_ms=62000, duration_ms=180000, provider='library')
                      for edition in ('original', 'extended')]
        self.deliver()

    def tearDown(self):
        self.root.after_cancel(self.app._after_id)
        self.assertEqual(self.errors, [])

    def deliver(self):
        self.app._on_catalog_result(dict(action='continue-watching', ok=True, data={'items':self.items}))
        self.root.update()

    def key(self, sequence):
        self.root.focus_get().event_generate(sequence)
        self.root.update()

    def visible(self, widget):
        self.assertTrue(widget.winfo_ismapped())
        x = widget.winfo_rootx() - self.root.winfo_rootx()
        y = widget.winfo_rooty() - self.root.winfo_rooty()
        w, h = widget.winfo_width(), widget.winfo_height()
        print(widget.winfo_class(), x, y, w, h, flush=True)
        self.assertGreaterEqual(min(x,y), 0)
        self.assertLessEqual(x+w, self.root.winfo_width())
        self.assertLessEqual(y+h, self.root.winfo_height())
        self.assertIs(self.root.winfo_containing(widget.winfo_rootx()+w-2,widget.winfo_rooty()+h-2),widget)

    def test_keyboard_explicit_selection_and_edit(self):
        self.assertIs(self.root.focus_get(), self.rows)
        self.key('<Return>')
        self.backend.submit_catalog.assert_not_called()
        self.key('<Down>')
        self.assertEqual(self.rows.curselection(), (0,))
        self.key('<Down>')
        self.assertEqual(self.rows.curselection(), (1,))
        self.assertEqual(self.app.edition_var.get(), 'extended')
        self.app.edition_entry.focus_force()
        self.root.update()
        self.app.edition_entry.insert(tk.END, '-edited')
        self.root.update()
        self.assertEqual(self.rows.curselection(), ())
        self.rows.focus_force()
        self.root.update()
        self.key('<Return>')
        self.backend.submit_catalog.assert_not_called()
        self.key('<End>')
        self.key('<KP_Enter>')
        self.backend.submit_catalog.assert_called_once_with('select','catalog-1',work_id='work',edition_id='extended')

    def test_stale_failure_and_stop_from_list(self):
        self.key('<Home>')
        self.key('<Return>')
        self.key('<End>')
        self.key('<Alt-Key-5>')
        self.key('<Alt-Key-5>')
        self.backend.submit_control.assert_called_once_with('media.stop','stop','stop')
        self.app._on_catalog_result(dict(action='select',ok=False,message='offline',
                                         request=dict(work_id='work',edition_id='original')))
        self.root.update()
        self.assertEqual(self.rows.curselection(),(1,))
        self.assertIn('extended',self.app.offer_var.get())
        self.assertNotIn('offline',self.app.error_var.get())
        self.backend.submit_tracks.assert_not_called()

    def test_tab_and_space_stop(self):
        for _ in self.app.focus_order:
            if self.root.focus_get() is self.stop:
                break
            self.key('<Tab>')
        self.assertIs(self.root.focus_get(), self.stop)
        self.key('<space>')
        self.backend.submit_control.assert_called_once_with('media.stop','stop','stop')

    def test_duplicate_long_titles_at_minimum_size(self):
        for item in self.items:
            item['title'] = 'A very long synthetic title ' * 12
        self.deliver()
        self.key('<Down>')
        self.key('<Down>')
        self.assertEqual(self.app.edition_var.get(), 'extended')
        self.assertEqual(self.rows.curselection(), (1,))
        for index, edition in enumerate(('original','extended')):
            label = self.rows.get(index)
            prefix = label[:label.index(edition)+len(edition)]
            self.assertLess(font.Font(font=self.rows.cget('font')).measure(prefix), self.rows.winfo_width())
        self.visible(self.stop)
        self.visible(self.rows)
        print('selected bbox',self.rows.bbox(1),'row range',self.rows.yview(),flush=True)
        self.assertIsNotNone(self.rows.bbox(1))
        _,y,_,height = self.rows.bbox(1)
        self.assertLessEqual(y+height, self.rows.winfo_height())
        self.visible(self.app.subtitle_picker)

    def test_selected_duplicate_stays_visible_after_failed_lookup(self):
        for item in self.items:
            item['title'] = 'A long synthetic title ' * 15
        self.deliver()
        self.key('<End>')
        self.key('<Return>')
        self.app._on_catalog_result(dict(action='select', ok=False, message='offline',
                                         request=dict(work_id='work', edition_id='extended')))
        self.root.update()
        self.assertEqual(self.rows.curselection(), (1,))
        self.assertFalse(self.stop.instate(['disabled']))
        self.visible(self.stop)
        self.visible(self.rows)
        self.assertIsNotNone(self.rows.bbox(1))
        self.visible(self.app.error_label)
        self.key('<Return>')
        self.assertEqual(self.backend.submit_catalog.call_count,2)

    def test_long_observed_identifiers_leave_stop_visible(self):
        self.app._apply_status(PlaybackStatus(connected=True,state='paused',
            offer_id='offer:'+'x'*96,work_id='work:'+'y'*96,edition_id='edition:'+'z'*96))
        self.key('<End>')
        self.root.update()
        self.visible(self.stop)
        self.visible(self.rows)
        self.visible(self.app.select_button)
        self.visible(self.app.subtitle_picker)
        self.visible(self.app.activity_label)
        self.assertIsNotNone(self.rows.bbox(1))
        _,y,_,height = self.rows.bbox(1)
        self.assertLessEqual(y+height,self.rows.winfo_height())

    def test_minimum_size_action_area(self):
        self.key('<Down>')
        for widget in (self.rows,self.app.continue_button,self.app.offer_label,self.app.start_over_check,
                       self.app.tracks_refresh_button,self.stop):
            with self.subTest(widget=str(widget)):
                self.visible(widget)

    def test_long_title_and_observed_identifiers_together(self):
        for item in self.items:
            item['title'] = 'Repeated title ' * 30
            item['edition_id'] = 'edition:' + 'e'*80 + item['edition_id']
        self.deliver()
        self.app._apply_status(PlaybackStatus(connected=True, state='playing',
            offer_id='offer:'+'x'*96,work_id='work:'+'y'*96,edition_id='edition:'+'z'*96,
            duration_ms=10000000,position_ms=900000))
        self.key('<End>')
        self.visible(self.stop)
        self.visible(self.rows)
        self.assertIsNotNone(self.rows.bbox(1))
        _,y,_,height = self.rows.bbox(1)
        self.assertLessEqual(y+height,self.rows.winfo_height())
        self.visible(self.app.activity_label)
        self.key('<Alt-Key-5>')
        self.backend.submit_control.assert_called_once_with('media.stop','stop','stop')

    def test_mouse_selection(self):
        bbox = self.rows.bbox(1)
        self.assertIsNotNone(bbox)
        x,y,w,h = bbox
        for event in ('<ButtonPress-1>','<ButtonRelease-1>'):
            self.rows.event_generate(event, x=x+3,y=y+h//2)
            self.root.update()
        self.assertEqual(self.rows.curselection(), (1,))
        self.assertEqual(self.app.edition_var.get(),'extended')
        self.backend.submit_catalog.assert_not_called()

    def test_successful_selection_and_pending_tracks_keep_choice_visible(self):
        self.key('<Down>')
        self.key('<Down>')
        self.key('<Return>')
        request = dict(work_id='work',edition_id='extended')
        offer = dict(request,offer_id='offer:'+'a'*64, provider='library',provider_item_id='b'*64)
        self.app._on_catalog_result(dict(action='select',ok=True,request=request,data={'offer':offer}))
        self.root.update()
        self.assertIs(self.root.focus_get(),self.app.task_buttons['media.play'])
        self.visible(self.rows)
        self.visible(self.stop)
        self.assertEqual(self.rows.curselection(),(1,))
        self.assertIsNotNone(self.rows.bbox(1))
        _,y,_,height = self.rows.bbox(1)
        self.assertLessEqual(y+height,self.rows.winfo_height())
        self.key('<Alt-Key-5>')
        self.backend.submit_control.assert_called_once_with('media.stop','stop','stop')

    def test_list_scrolls_to_selected_row_and_resizes(self):
        self.root.geometry('1080x800')
        self.items = [dict(self.items[0],edition_id=f'edition-{n}') for n in range(16)]
        self.deliver()
        self.key('<End>')
        self.root.geometry('900x660')
        self.root.update()
        self.assertEqual(self.rows.curselection(), (15,))
        self.visible(self.rows)
        self.assertIsNotNone(self.rows.bbox(15))
        _,y,_,height = self.rows.bbox(15)
        self.assertLessEqual(y+height,self.rows.winfo_height())
        self.visible(self.app.start_over_check)
        self.visible(self.app.continue_button)
        self.visible(self.stop)

    def test_stop_shortcut_from_editable_fields(self):
        self.key('<Home>')
        self.app.hls_var.set(True)
        self.root.update()
        for widget in (self.app.work_entry,self.app.edition_entry,self.app.audio_picker,self.app.subtitle_picker):
            widget.focus_force()
            self.root.update()
            self.key('<Alt-Key-5>')
            self.backend.submit_control.assert_called_once_with('media.stop','stop','stop')
            self.app._on_command_result(dict(task_id='media.stop',ok=True))
            self.backend.submit_control.reset_mock()
        self.assertEqual(self.app.edition_var.get(),'original')


if __name__ == '__main__':
    unittest.main()
