# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Tk graphical presentation for Ozma media (M4).

The Tk main loop only renders state and dispatches requests. Every subprocess
call happens on a worker thread in :mod:`native_process`; events come back
through a queue polled with ``after``. Transport buttons are generated from
the bindings loaded by :mod:`declarations` (not hard-coded widgets), and the
visible playback status is always the status observed from the native owner.
"""
from __future__ import annotations

from collections import Counter
import math
import queue
import time
import tkinter as tk
from tkinter import ttk
from typing import Any, NamedTuple

from .declarations import (
    EXPECTED_OBSERVATION,
    TRANSPORT_DISPLAY_ORDER,
    ControlDecl,
    Declarations,
)
from .native_process import (
    AudioTrack,
    NativeBackend,
    PlaybackStatus,
    SubtitleTrack,
    Tracks,
    parse_tracks_payload,
)

STATUS_POLL_INTERVAL = 0.30
CLOSE_WATCHDOG_MS = 12_000
SEEK_STEP_SECONDS = 10
AUDIO_DEFAULT_LABEL = "Default audio (automatic)"
SUBTITLE_OFF_LABEL = "Off (no burned-in subtitles)"


class _TrackRestore(NamedTuple):
    offer_id: str
    source_revision: str | None
    audio: AudioTrack | None
    subtitle: SubtitleTrack | None


def parse_position_ms(text: str) -> int:
    """Parse seconds (``42``, ``12.5``) or ``mm:ss``/``hh:mm:ss`` to ms."""
    raw = text.strip()
    if not raw:
        raise ValueError("Enter a seek position in seconds (for example 42 or 1:30).")
    parts = raw.split(":")
    try:
        if len(parts) == 1:
            seconds = float(parts[0])
        elif len(parts) == 2:
            minutes = int(parts[0])
            secs = float(parts[1])
            if minutes < 0 or secs < 0 or secs >= 60:
                raise ValueError
            seconds = minutes * 60 + secs
        elif len(parts) == 3:
            hours = int(parts[0])
            minutes = int(parts[1])
            secs = float(parts[2])
            if hours < 0 or minutes < 0 or minutes >= 60 or secs < 0 or secs >= 60:
                raise ValueError
            seconds = hours * 3600 + minutes * 60 + secs
        else:
            raise ValueError
    except ValueError as exc:
        raise ValueError(
            "Seek position must be seconds (e.g. 42 or 12.5) or mm:ss / hh:mm:ss."
        ) from exc
    if not math.isfinite(seconds) or seconds < 0:
        raise ValueError("Seek position must be a non-negative number.")
    if seconds > 1_000_000:
        raise ValueError("Seek position is too large.")
    return int(round(seconds * 1000))


def format_time(ms: int) -> str:
    if ms < 0:
        return "--:--"
    total_seconds = ms // 1000
    hours, rem = divmod(total_seconds, 3600)
    minutes, seconds = divmod(rem, 60)
    if hours:
        return f"{hours:d}:{minutes:02d}:{seconds:02d}"
    return f"{minutes:02d}:{seconds:02d}"


def parse_stream_index(text: str, label: str = "Stream index") -> int | None:
    """Parse an optional non-negative HLS stream index (empty means default)."""
    raw = text.strip()
    if raw == "":
        return None
    if not (raw.isascii() and raw.isdigit()):
        raise ValueError(f"{label} must be a non-negative integer stream index.")
    value = int(raw)
    if value > 100_000:
        raise ValueError(f"{label} must be between 0 and 100000.")
    return value


def validate_repl_token(value: str, label: str, allow_leading_dash: bool = True) -> str:
    """Reject values that cannot be safely framed as one REPL token."""
    if not value:
        raise ValueError(f"{label} is required.")
    if any(ch.isspace() or ord(ch) < 32 or ord(ch) == 127 for ch in value):
        raise ValueError(f"{label} must not contain whitespace or control characters.")
    if not allow_leading_dash and value.startswith("-"):
        raise ValueError(f"{label} must not start with '-'.")
    return value


class MediaDesktopApp:
    """Tk presentation bound to one :class:`NativeBackend`."""

    def __init__(
        self,
        root: tk.Tk,
        declarations: Declarations,
        widgets: list[dict[str, Any]],
        backend: NativeBackend,
        controller_label: str = "",
    ):
        self.root = root
        self.declarations = declarations
        self.widgets = widgets
        self.backend = backend
        self.events = backend.events
        self.controller_label = controller_label

        self.status = PlaybackStatus(connected=False, state="unknown")
        self.connected = False
        self.closing = False
        self.closed = False
        self.closed_cleanly = False
        self.command_busy: str | None = None
        self.catalog_busy = False
        self.resolving_edition = False
        self.failed_edition: tuple[str, str] | None = None
        self.pending_task_id: str | None = None
        self.pending_expected: str | None = None
        self.pending_since: float = 0.0
        self._pending_seek_target_ms: int | None = None
        self._last_status_request = 0.0
        self._after_id: str | None = None
        self._watchdog_id: str | None = None
        self._request_counter = 0

        self.catalog_items: list[dict[str, Any]] = []
        self._row_target: tuple[str, str] | None = None
        self._selection_error = ""
        self.selected_offer: dict[str, Any] | None = None
        self.owner_disconnected = False
        self.reconnecting = False
        self.tracks_busy = False
        self.tracks: Tracks | None = None
        self.audio_tracks: tuple[AudioTrack, ...] = ()
        self.subtitle_tracks: tuple[SubtitleTrack, ...] = ()
        self._audio_label_to_index: dict[str, int] = {}
        self._subtitle_label_to_index: dict[str, int] = {}
        self._track_request_id: str | None = None
        self._track_request_offer_id: str | None = None
        self._track_request_work_id: str | None = None
        self._track_request_edition_id: str | None = None
        self._track_restore: _TrackRestore | None = None

        self.search_var = tk.StringVar(master=root)
        self.work_var = tk.StringVar(master=root)
        self.edition_var = tk.StringVar(master=root)
        self.seek_var = tk.StringVar(master=root, value="0")
        self.start_over_var = tk.BooleanVar(master=root, value=False)
        self.hls_var = tk.BooleanVar(master=root, value=False)
        self.audio_var = tk.StringVar(master=root, value="")
        self.subtitle_var = tk.StringVar(master=root, value="")
        self.connection_var = tk.StringVar(master=root, value="Playback owner: starting…")
        self.catalog_busy_var = tk.StringVar(master=root, value="")
        self.tracks_status_var = tk.StringVar(
            master=root,
            value="Tracks: select an exact edition to load audio and subtitle tracks.",
        )
        self.offer_var = tk.StringVar(master=root, value="No edition selected yet.")
        self.playback_state_var = tk.StringVar(master=root, value="Playback status: starting…")
        self.position_var = tk.StringVar(master=root, value="Observed position: --:-- / --:--")
        self.detail_var = tk.StringVar(master=root, value="Waiting for observed status from the playback owner.")
        self.activity_var = tk.StringVar(master=root, value="Ready.")
        self.error_var = tk.StringVar(master=root, value="")

        self.transport_controls: tuple[ControlDecl, ...] = declarations.transport_controls()
        self.control_by_task: dict[str, ControlDecl] = declarations.by_task()
        self.task_buttons: dict[str, ttk.Button] = {}
        self.focus_order: list[tk.Widget] = []

        self._build_ui()
        self._bind_keys()
        self._update_connection_label()
        self._update_controls()

        self.work_var.trace_add("write", self._on_selection_text_changed)
        self.edition_var.trace_add("write", self._on_selection_text_changed)
        self.hls_var.trace_add("write", self._on_hls_changed)

        self.root.protocol("WM_DELETE_WINDOW", self.request_close)
        self._after_id = self.root.after(40, self._poll)

    # -- construction ------------------------------------------------------
    def _build_ui(self) -> None:
        self.root.title("Ozma Media Desktop")
        self.root.geometry("1080x800")
        self.root.minsize(900, 660)
        try:
            style = ttk.Style(self.root)
            if "clam" in style.theme_names():
                style.theme_use("clam")
            style.configure("TButton", padding=(8, 4))
            style.configure("Accent.TButton", padding=(8, 4))
            style.configure("Title.TLabel", font=("TkDefaultFont", 13, "bold"))
            style.configure("Status.TLabel", font=("TkDefaultFont", 12, "bold"))
            style.configure("Error.TLabel", foreground="#a40000")
            style.configure("Muted.TLabel", foreground="#444444")
        except tk.TclError:
            pass

        outer = ttk.Frame(self.root, padding=4)
        outer.grid(row=0, column=0, sticky="nsew")
        self.root.rowconfigure(0, weight=1)
        self.root.columnconfigure(0, weight=1)
        outer.columnconfigure(0, weight=1)
        outer.rowconfigure(1, weight=2)
        outer.rowconfigure(3, weight=1)

        # Connection bar
        top = ttk.Frame(outer)
        top.grid(row=0, column=0, sticky="ew", pady=(0, 4))
        top.columnconfigure(1, weight=1)
        ttk.Label(top, textvariable=self.connection_var, style="Title.TLabel").grid(
            row=0, column=0, sticky="w"
        )
        controller_text = f"Controller: {self.controller_label}" if self.controller_label else ""
        ttk.Label(top, text=controller_text, style="Muted.TLabel").grid(
            row=0, column=1, sticky="e", padx=(0, 8)
        )
        self.refresh_button = ttk.Button(
            top,
            text="Refresh (Alt+R)",
            command=self._manual_refresh,
            takefocus=True,
        )
        self.refresh_button.grid(row=0, column=2, padx=(0, 6))
        self.reconnect_button = ttk.Button(
            top,
            text="Reconnect (Alt+C)",
            command=self._do_reconnect,
            takefocus=True,
        )
        self.reconnect_button.grid(row=0, column=3)
        ttk.Label(
            top,
            text="Credentials: private token file (never shown, logged or persisted by this UI)",
            style="Muted.TLabel",
        ).grid(row=1, column=0, columnspan=4, sticky="w")

        # Catalog
        catalog = ttk.LabelFrame(outer, text="Library, search and exact edition", padding=8)
        catalog.grid(row=1, column=0, sticky="nsew", pady=(0, 4))
        catalog.columnconfigure(1, weight=1)
        catalog.rowconfigure(1, weight=1)

        search_row = ttk.Frame(catalog)
        search_row.grid(row=0, column=0, columnspan=4, sticky="ew", pady=(0, 6))
        search_row.columnconfigure(1, weight=1)
        ttk.Label(search_row, text="Search").grid(row=0, column=0, padx=(0, 6))
        self.search_entry = ttk.Entry(search_row, textvariable=self.search_var, takefocus=True)
        self.search_entry.grid(row=0, column=1, sticky="ew", padx=(0, 6))
        search_control = self.control_by_task.get("media.search")
        browse_control = self.control_by_task.get("media.browse")
        self.search_button = ttk.Button(
            search_row,
            text=self._button_text(search_control, "Search", "Ctrl+F"),
            command=self._do_search,
            takefocus=True,
        )
        self.search_button.grid(row=0, column=2, padx=(0, 6))
        self.browse_button = ttk.Button(
            search_row,
            text=self._button_text(browse_control, "Browse library", "Alt+B"),
            command=self._do_browse,
            takefocus=True,
        )
        self.browse_button.grid(row=0, column=3)
        self.continue_button = ttk.Button(
            search_row, text="Continue Watching", command=self._do_continue_watching, takefocus=True
        )
        self.continue_button.grid(row=0, column=4, padx=(6, 0))

        results_frame = ttk.Frame(catalog)
        results_frame.grid(row=1, column=0, columnspan=4, sticky="nsew", pady=(0, 6))
        results_frame.columnconfigure(0, weight=1)
        results_frame.rowconfigure(0, weight=1)
        self.results_list = tk.Listbox(
            results_frame,
            height=6,
            activestyle="dotbox",
            exportselection=False,
            takefocus=True,
            selectmode=tk.BROWSE,
        )
        self.results_list.grid(row=0, column=0, sticky="nsew")
        results_scroll = ttk.Scrollbar(results_frame, orient="vertical", command=self.results_list.yview)
        results_scroll.grid(row=0, column=1, sticky="ns")
        self.results_list.configure(yscrollcommand=results_scroll.set)
        self.results_list.bind("<<ListboxSelect>>", self._on_result_selected)
        self.results_list.bind("<Configure>", self._reveal_selected_result)
        self.results_list.bind("<Return>", self._on_result_activate)
        self.results_list.bind("<KP_Enter>", self._on_result_activate)
        self.results_list.bind("<Double-Button-1>", self._on_result_activate)
        self.results_list.bind("<Up>", lambda _e: self._move_result(-1))
        self.results_list.bind("<Down>", lambda _e: self._move_result(1))
        self.results_list.bind("<Home>", lambda _e: self._jump_result(0))
        self.results_list.bind("<End>", lambda _e: self._jump_result(self.results_list.size() - 1))

        select_row = ttk.Frame(catalog)
        select_row.grid(row=2, column=0, columnspan=4, sticky="ew", pady=(0, 4))
        select_row.columnconfigure(1, weight=1)
        select_row.columnconfigure(3, weight=1)
        ttk.Label(select_row, text="Work ID").grid(row=0, column=0, padx=(0, 4))
        self.work_entry = ttk.Entry(select_row, textvariable=self.work_var, takefocus=True)
        self.work_entry.grid(row=0, column=1, sticky="ew", padx=(0, 8))
        ttk.Label(select_row, text="Exact edition ID").grid(row=0, column=2, padx=(0, 4))
        self.edition_entry = ttk.Entry(select_row, textvariable=self.edition_var, takefocus=True)
        self.edition_entry.grid(row=0, column=3, sticky="ew", padx=(0, 8))
        details_control = self.control_by_task.get("media.details")
        self.select_button = ttk.Button(
            select_row,
            text=self._button_text(details_control, "Select exact edition", "Alt+E"),
            command=self._do_select,
            takefocus=True,
        )
        self.select_button.grid(row=0, column=4)
        self.work_entry.bind("<Return>", lambda _e: self._do_select())
        self.edition_entry.bind("<Return>", lambda _e: self._do_select())

        self.offer_label = ttk.Label(
            catalog,
            textvariable=self.offer_var,
            wraplength=1000,
            justify="left",
            style="Muted.TLabel",
        )
        self.offer_label.grid(row=3, column=0, columnspan=4, sticky="w")

        # Transport
        transport = ttk.LabelFrame(outer, text="Observed playback and transport", padding=8)
        transport.grid(row=2, column=0, sticky="ew", pady=(0, 4))
        transport.columnconfigure(0, weight=1)
        status_row = ttk.Frame(transport)
        status_row.grid(row=0, column=0, sticky="ew")
        status_row.columnconfigure(0, weight=1)
        self.playback_state_label = ttk.Label(
            status_row, textvariable=self.playback_state_var, style="Status.TLabel"
        )
        self.playback_state_label.grid(row=0, column=0, sticky="w")
        ttk.Label(status_row, textvariable=self.position_var).grid(row=0, column=1, sticky="e")
        self.progress = ttk.Progressbar(transport, orient="horizontal", mode="determinate", maximum=1000)
        self.progress.grid(row=1, column=0, sticky="ew", pady=(4, 2))
        self.detail_label = ttk.Label(
            transport, textvariable=self.detail_var, justify="left", wraplength=1000
        )
        self.detail_label.grid(row=3, column=0, sticky="w", pady=(2, 3))

        # Transport buttons are generated from the loaded declarations.
        buttons = ttk.Frame(transport)
        buttons.grid(row=4, column=0, sticky="w", pady=(0, 1))
        for column, control in enumerate(self.transport_controls):
            text = f"{control.label} ({control.shortcut})" if control.shortcut else control.label
            button = ttk.Button(
                buttons,
                text=text,
                takefocus=True,
                command=lambda task_id=control.task_id: self._activate_task(task_id),
            )
            button.grid(row=0, column=column, padx=(0, 8))
            self.task_buttons[control.task_id] = button
        # Stop must remain immediately reachable beside the observed status.
        if "media.stop" in self.task_buttons:
            self.task_buttons["media.stop"].grid_configure(padx=(8, 0))

        seek_row = ttk.Frame(transport)
        seek_row.grid(row=5, column=0, sticky="ew", pady=(2, 0))
        seek_row.columnconfigure(1, weight=0)
        ttk.Label(seek_row, text="Seek to (seconds, mm:ss or hh:mm:ss)").grid(
            row=0, column=0, padx=(0, 6), sticky="w"
        )
        self.seek_entry = ttk.Entry(seek_row, textvariable=self.seek_var, width=14, takefocus=True)
        self.seek_entry.grid(row=0, column=1, padx=(0, 6))
        self.seek_entry.bind("<Return>", lambda _e: self._apply_seek_from_entry())
        self.seek_entry.bind("<KP_Enter>", lambda _e: self._apply_seek_from_entry())
        self.seek_apply_button = ttk.Button(
            seek_row,
            text="Apply seek (Enter)",
            command=self._apply_seek_from_entry,
            takefocus=True,
        )
        self.seek_apply_button.grid(row=0, column=2, padx=(0, 12))
        self.start_over_check = ttk.Checkbutton(
            seek_row,
            text="Start from beginning (ignore saved progress)",
            variable=self.start_over_var,
            takefocus=True,
        )
        self.start_over_check.grid(row=0, column=3)

        hls_row = ttk.Frame(transport)
        hls_row.grid(row=6, column=0, sticky="ew", pady=(2, 0))
        hls_row.columnconfigure(2, weight=1)
        hls_row.columnconfigure(4, weight=1)
        self.hls_check = ttk.Checkbutton(
            hls_row,
            text="Use HLS (Alt+H)",
            variable=self.hls_var,
            takefocus=True,
        )
        self.hls_check.grid(row=0, column=0, padx=(0, 12), sticky="w")
        ttk.Label(hls_row, text="Audio track (Alt+A)").grid(row=0, column=1, padx=(0, 4))
        self.audio_picker = ttk.Combobox(
            hls_row,
            textvariable=self.audio_var,
            values=[AUDIO_DEFAULT_LABEL],
            width=26,
            takefocus=True,
        )
        self.audio_combo = self.audio_picker
        self.audio_entry = self.audio_picker  # compatibility alias for stream-index input
        self.audio_picker.grid(row=0, column=2, sticky="ew", padx=(0, 12))
        ttk.Label(hls_row, text="Subtitle burn-in (Alt+S)").grid(row=0, column=3, padx=(0, 4))
        self.subtitle_picker = ttk.Combobox(
            hls_row,
            textvariable=self.subtitle_var,
            values=[SUBTITLE_OFF_LABEL],
            width=30,
            takefocus=True,
        )
        self.subtitle_combo = self.subtitle_picker
        self.subtitle_entry = self.subtitle_picker  # compatibility alias for stream-index input
        self.subtitle_picker.grid(row=0, column=4, sticky="ew")
        tracks_row = ttk.Frame(transport)
        tracks_row.grid(row=7, column=0, sticky="ew", pady=(0, 0))
        tracks_row.columnconfigure(0, weight=1)
        self.tracks_status_label = ttk.Label(
            tracks_row,
            textvariable=self.tracks_status_var,
            wraplength=820,
            justify="left",
            style="Muted.TLabel",
        )
        self.tracks_status_label.grid(row=0, column=0, sticky="w")
        self.tracks_refresh_button = ttk.Button(
            tracks_row,
            text="Refresh tracks (Alt+T)",
            command=self._refresh_tracks_explicit,
            takefocus=True,
        )
        self.tracks_refresh_button.grid(row=0, column=1, sticky="e", padx=(8, 0))

        # Messages and help
        messages = ttk.Frame(outer)
        messages.grid(row=3, column=0, sticky="ew")
        messages.columnconfigure(0, weight=1)
        self.activity_label = ttk.Label(messages, textvariable=self.activity_var, wraplength=1000, justify="left")
        self.activity_label.grid(row=0, column=0, sticky="w")
        self.error_label = ttk.Label(
            messages,
            textvariable=self.error_var,
            wraplength=1000,
            justify="left",
            style="Error.TLabel",
        )
        self.error_label.grid(row=1, column=0, sticky="w", pady=(2, 0))
        self.catalog_busy_label = ttk.Label(
            messages, textvariable=self.catalog_busy_var, style="Muted.TLabel"
        )
        self.catalog_busy_label.grid(row=2, column=0, sticky="w")
        help_text = (
            "Keyboard/remote: Tab/Shift+Tab focus · Enter/Space activate · Up/Down choose tracks · "
            "Alt+Left/Right seek ±10s · Ctrl+Q close safely."
        )
        ttk.Label(
            messages,
            text=help_text,
            wraplength=1040,
            justify="left",
            style="Muted.TLabel",
        ).grid(row=3, column=0, sticky="w")

        # Deterministic keyboard focus order (all interactive controls).
        self.focus_order = [
            self.search_entry,
            self.search_button,
            self.browse_button,
            self.continue_button,
            self.results_list,
            self.work_entry,
            self.edition_entry,
            self.select_button,
        ]
        for task_id in TRANSPORT_DISPLAY_ORDER:
            button = self.task_buttons.get(task_id)
            if button is not None:
                self.focus_order.append(button)
        self.focus_order += [
            self.seek_entry,
            self.seek_apply_button,
            self.start_over_check,
            self.hls_check,
            self.audio_picker,
            self.subtitle_picker,
            self.tracks_refresh_button,
            self.refresh_button,
            self.reconnect_button,
        ]
        for widget in self.focus_order:
            widget.bind("<Tab>", lambda _e: self._move_focus(1), add="+")
            widget.bind("<Shift-Tab>", lambda _e: self._move_focus(-1), add="+")
            widget.bind("<ISO_Left_Tab>", lambda _e: self._move_focus(-1), add="+")
        for picker, kind in ((self.audio_picker, "audio"), (self.subtitle_picker, "subtitle")):
            picker.bind("<Up>", lambda _e, k=kind: self._cycle_picker(k, -1))
            picker.bind("<Down>", lambda _e, k=kind: self._cycle_picker(k, 1))
            picker.bind("<Home>", lambda _e, k=kind: self._jump_picker(k, 0))
            picker.bind("<End>", lambda _e, k=kind: self._jump_picker(k, "end"))
            picker.bind("<<ComboboxSelected>>", lambda _e, k=kind: self._on_picker_selected(k))

    @staticmethod
    def _button_text(control: ControlDecl | None, fallback_label: str, fallback_shortcut: str) -> str:
        if control is None:
            return f"{fallback_label} ({fallback_shortcut})" if fallback_shortcut else fallback_label
        if control.shortcut:
            return f"{control.label} ({control.shortcut})"
        return control.label

    def _bind_keys(self) -> None:
        for control in self.transport_controls:
            if control.tk_binding:
                self.root.bind_all(
                    control.tk_binding,
                    lambda _e, task_id=control.task_id: self._shortcut_control(task_id),
                )
        search = self.control_by_task.get("media.search")
        browse = self.control_by_task.get("media.browse")
        details = self.control_by_task.get("media.details")
        if search and search.tk_binding:
            self.root.bind_all(search.tk_binding, lambda _e: self._focus_search())
        if browse and browse.tk_binding:
            self.root.bind_all(browse.tk_binding, lambda _e: self._shortcut_catalog("browse"))
        if details and details.tk_binding:
            self.root.bind_all(details.tk_binding, lambda _e: self._shortcut_select())
        self.root.bind_all("<Alt-Left>", lambda _e: self._nudge_seek(-SEEK_STEP_SECONDS))
        self.root.bind_all("<Alt-Right>", lambda _e: self._nudge_seek(SEEK_STEP_SECONDS))
        self.root.bind_all("<Alt-Key-r>", lambda _e: self._manual_refresh())
        self.root.bind_all("<Alt-Key-R>", lambda _e: self._manual_refresh())
        self.root.bind_all("<Alt-Key-t>", lambda _e: self._refresh_tracks_explicit())
        self.root.bind_all("<Alt-Key-T>", lambda _e: self._refresh_tracks_explicit())
        self.root.bind_all("<Alt-Key-c>", lambda _e: self._do_reconnect())
        self.root.bind_all("<Alt-Key-C>", lambda _e: self._do_reconnect())
        self.root.bind_all("<Alt-Key-a>", lambda _e: self._focus_picker("audio"))
        self.root.bind_all("<Alt-Key-A>", lambda _e: self._focus_picker("audio"))
        self.root.bind_all("<Alt-Key-s>", lambda _e: self._focus_picker("subtitle"))
        self.root.bind_all("<Alt-Key-S>", lambda _e: self._focus_picker("subtitle"))
        self.root.bind_all("<Alt-Key-h>", lambda _e: self._toggle_hls_from_keyboard())
        self.root.bind_all("<Alt-Key-H>", lambda _e: self._toggle_hls_from_keyboard())
        self.root.bind_all("<Control-Key-q>", lambda _e: self._ctrl_q())
        self.root.bind_all("<Control-Key-Q>", lambda _e: self._ctrl_q())
        self.search_entry.bind("<Return>", lambda _e: self._do_search())
        self.search_entry.bind("<KP_Enter>", lambda _e: self._do_search())

    # -- focus & shortcuts -------------------------------------------------
    def _move_focus(self, direction: int):
        try:
            current = self.root.focus_get()
        except (KeyError, tk.TclError):
            current = None
        if current in self.focus_order:
            index = self.focus_order.index(current)
        else:
            index = (len(self.focus_order) - 1) if direction > 0 else 0
        for _ in range(len(self.focus_order)):
            index = (index + direction) % len(self.focus_order)
            target = self.focus_order[index]
            try:
                if self._widget_disabled(target):
                    continue
                target.focus_set()
                break
            except tk.TclError:
                continue
        return "break"

    @staticmethod
    def _widget_disabled(widget: tk.Misc) -> bool:
        try:
            if hasattr(widget, "instate"):
                return bool(widget.instate(["disabled"]))  # type: ignore[attr-defined]
            state = widget.cget("state")
            return "disabled" in str(state)
        except (tk.TclError, AttributeError):
            return False

    def _focus_search(self):
        if self.closing:
            return "break"
        try:
            self.search_entry.focus_set()
            self.search_entry.selection_range(0, tk.END)
        except tk.TclError:
            pass
        return "break"

    def _shortcut_control(self, task_id: str):
        if not self.closing:
            self._activate_task(task_id)
        return "break"

    def _shortcut_catalog(self, action: str):
        if not self.closing:
            if action == "browse":
                self._do_browse()
        return "break"

    def _shortcut_select(self):
        if not self.closing:
            self._do_select()
        return "break"

    def _ctrl_q(self):
        self.request_close()
        return "break"

    def _manual_refresh(self):
        """Explicit user refresh: fresh observed status and selected-offer tracks.

        Never replays playback and never reconnects automatically.
        """
        if self.closing or self.closed:
            return "break"
        refreshed = []
        if self.connected:
            self.backend.request_status()
            self._last_status_request = time.monotonic()
            refreshed.append("observed status")
        if self.selected_offer is not None and not self.tracks_busy:
            self._request_tracks(self.selected_offer, preserve_selection=True)
            refreshed.append(f"tracks for offer {self.selected_offer.get('offer_id')}")
        if refreshed:
            self.error_var.set("")
            self.activity_var.set("Explicit refresh requested: " + " and ".join(refreshed) + ".")
        elif self.selected_offer is not None and self.tracks_busy:
            self.activity_var.set("Tracks request already in progress; no duplicate refresh sent.")
        else:
            self.activity_var.set("Nothing to refresh yet; select an exact edition first.")
        return "break"

    def _manual_status_refresh(self):
        return self._manual_refresh()

    def _refresh_tracks_explicit(self):
        if self.closing or self.closed:
            return "break"
        offer = self.selected_offer
        if offer is None:
            self.error_var.set("Select an exact edition before refreshing tracks.")
            return "break"
        if self.tracks_busy:
            self.error_var.set("A tracks request for the selected offer is already in progress.")
            return "break"
        self.error_var.set("")
        self._request_tracks(offer, preserve_selection=True)
        self.activity_var.set(
            f"Explicitly requested fresh tracks for offer {offer.get('offer_id')} via native tracks --json."
        )
        return "break"

    def _do_reconnect(self):
        if self.closing or self.closed:
            return "break"
        if self.connected:
            self.error_var.set("Playback owner is already connected.")
            return "break"
        if self.reconnecting:
            self.activity_var.set("Reconnect already in progress.")
            return "break"
        if not self.owner_disconnected:
            self.activity_var.set("Playback owner is still starting.")
            return "break"
        self.error_var.set("")
        self.reconnecting = True
        self._clear_pending()
        self.command_busy = None
        self.activity_var.set(
            "Reconnecting playback owner explicitly; playback will not replay automatically."
        )
        self._update_connection_label()
        self._update_controls()
        if not self.backend.reconnect_owner():
            self.reconnecting = False
            self.error_var.set(
                "Could not start a new playback owner. Check the native binary/token file and try Reconnect again."
            )
            self.activity_var.set("Reconnect failed; nothing was replayed.")
            self._render_status()
        return "break"

    def _reconnect_owner(self):
        return self._do_reconnect()

    def _focus_picker(self, kind: str):
        if self.closing or self.closed:
            return "break"
        picker = self.audio_picker if kind == "audio" else self.subtitle_picker
        if self._widget_disabled(picker):
            if not self.connected:
                self.error_var.set("Reconnect the playback owner before choosing tracks.")
            elif not self.hls_var.get():
                self.error_var.set("Enable Use HLS (Alt+H) before choosing audio/subtitle tracks.")
            else:
                self.error_var.set("Track picker is not available yet.")
            return "break"
        try:
            picker.focus_set()
        except tk.TclError:
            pass
        self.activity_var.set(
            f"{'Audio' if kind == 'audio' else 'Subtitle'} picker focused; use Up/Down then Enter or Tab."
        )
        return "break"

    def _toggle_hls_from_keyboard(self):
        if self.closing or self.closed:
            return "break"
        if self._widget_disabled(self.hls_check):
            if not self.connected:
                self.error_var.set("Reconnect the playback owner before changing HLS options.")
            return "break"
        self.hls_var.set(not bool(self.hls_var.get()))
        self.activity_var.set(
            f"HLS {'enabled' if self.hls_var.get() else 'disabled'} (keyboard)."
        )
        return "break"

    def _picker_values(self, kind: str) -> list[str]:
        if kind == "audio":
            return list(self.audio_picker.cget("values") or ())
        return list(self.subtitle_picker.cget("values") or ())

    def _picker_var(self, kind: str) -> tk.StringVar:
        return self.audio_var if kind == "audio" else self.subtitle_var

    def _cycle_picker(self, kind: str, delta: int):
        picker = self.audio_picker if kind == "audio" else self.subtitle_picker
        if self.closing or self._widget_disabled(picker):
            return "break"
        values = self._picker_values(kind)
        if not values:
            return "break"
        raw = self._picker_var(kind).get().strip()
        try:
            current = values.index(raw)
        except ValueError:
            current = 0 if delta > 0 else len(values) - 1
        for _ in range(len(values)):
            current = (current + delta) % len(values)
            candidate = values[current]
            if kind == "subtitle":
                index = self._subtitle_label_to_index.get(candidate)
                if index is not None:
                    track = next(
                        (t for t in self.subtitle_tracks if t.stream_index == index), None
                    )
                    if track is None or not track.hls_burn_in_supported:
                        continue
            self._picker_var(kind).set(candidate)
            self._on_picker_selected(kind)
            break
        return "break"

    def _jump_picker(self, kind: str, position: int | str):
        picker = self.audio_picker if kind == "audio" else self.subtitle_picker
        if self.closing or self._widget_disabled(picker):
            return "break"
        values = self._picker_values(kind)
        if not values:
            return "break"
        index = len(values) - 1 if position == "end" else max(0, min(len(values) - 1, int(position)))
        if kind == "subtitle" and position == "end":
            # End must land on the last burn-in-supported subtitle, skipping
            # unsupported entries shown for their reason text.
            for candidate in range(len(values) - 1, 0, -1):
                stream_index = self._subtitle_label_to_index.get(values[candidate])
                track = next(
                    (t for t in self.subtitle_tracks if t.stream_index == stream_index), None
                )
                if track is not None and track.hls_burn_in_supported:
                    index = candidate
                    break
            else:
                index = 0
        self._picker_var(kind).set(values[index])
        self._on_picker_selected(kind)
        return "break"

    def _on_picker_selected(self, kind: str):
        if self.closing or self.closed:
            return
        raw = self._picker_var(kind).get().strip()
        if kind == "audio":
            if not raw or raw == AUDIO_DEFAULT_LABEL:
                self.activity_var.set("Audio track: optional default (automatic for HLS).")
                return
            index = self._audio_label_to_index.get(raw)
            if index is None:
                try:
                    index = parse_stream_index(raw, "Audio stream index")
                except ValueError as exc:
                    self.error_var.set(str(exc))
                    return
            tracks = self._current_tracks()
            if tracks is not None and index not in {t.stream_index for t in tracks.audio_tracks}:
                self.error_var.set(
                    f"Audio stream index {index} is not available for offer {tracks.offer_id}."
                )
                self.audio_var.set("")
                return
            self.error_var.set("")
            self.activity_var.set(f"Audio track selected: stream index {index}.")
            return
        if not raw or raw == SUBTITLE_OFF_LABEL:
            self.activity_var.set("Subtitle burn-in: off.")
            return
        index = self._subtitle_label_to_index.get(raw)
        if index is None:
            try:
                index = parse_stream_index(raw, "Subtitle stream index")
            except ValueError as exc:
                self.error_var.set(str(exc))
                return
        tracks = self._current_tracks()
        track = next((t for t in self.subtitle_tracks if t.stream_index == index), None)
        if tracks is None:
            self.error_var.set(
                "Subtitle burn-in requires loaded tracks for the selected exact offer; refresh tracks first."
            )
            self.subtitle_var.set("")
            return
        if track is None:
            self.error_var.set(
                f"Subtitle stream index {index} is not available for offer {tracks.offer_id}."
            )
            self.subtitle_var.set("")
            return
        if not track.hls_burn_in_supported:
            self.error_var.set(
                f"Subtitle stream index {index} does not support HLS burn-in: {track.burn_in_reason_display}"
            )
            self.activity_var.set("Unsupported subtitle burn-in selection rejected; subtitle burn-in is off.")
            self.subtitle_var.set("")
            return
        self.error_var.set("")
        self.activity_var.set(f"Subtitle burn-in selected: stream index {index} (supported).")

    def _nudge_seek(self, delta_seconds: int):
        if self.closing:
            return "break"
        if not self._control_available("media.seek"):
            self.error_var.set("Seek requires an active playback session and no pending request.")
            return "break"
        base_ms = self.status.position_ms if self.status.connected else 0
        target_ms = max(0, base_ms + delta_seconds * 1000)
        if self.status.duration_ms > 0:
            target_ms = min(target_ms, self.status.duration_ms)
        self.seek_var.set(f"{target_ms / 1000.0:.1f}")
        self._dispatch_seek(target_ms)
        return "break"

    def _focus_seek_entry(self):
        if not self._control_available("media.seek"):
            self.error_var.set("Seek is available while playback is observed playing or paused.")
            return
        try:
            self.seek_entry.focus_set()
            self.seek_entry.selection_range(0, tk.END)
        except tk.TclError:
            pass
        self.activity_var.set("Enter a seek position and press Enter or Apply seek.")

    # -- status presentation ----------------------------------------------
    def _update_connection_label(self) -> None:
        if self.closing:
            self.connection_var.set("Playback owner: closing safely…")
        elif self.connected:
            self.connection_var.set("Playback owner: connected")
        elif self.reconnecting:
            self.connection_var.set("Playback owner: reconnecting…")
        elif self.status.state == "unknown" and not self.owner_disconnected:
            self.connection_var.set("Playback owner: starting…")
        else:
            self.connection_var.set("Playback owner: disconnected (Reconnect with Alt+C)")

    def _observed_state_text(self) -> str:
        if not self.connected:
            return "Disconnected"
        state = self.status.state
        if state == "idle":
            return "Idle (no playback session)"
        mapping = {
            "playing": "Playing",
            "paused": "Paused",
            "ended": "Ended",
            "failed": "Failed",
            "closed": "Stopped (closed)",
            "lost": "Lease lost",
            "unknown": "Unknown",
        }
        return mapping.get(state, state)

    def _apply_status(self, status: PlaybackStatus) -> None:
        if self.closing or self.closed:
            return
        self.status = status
        if status.connected and not self.connected:
            self.connected = True
        now = time.monotonic()
        if self.pending_task_id and self.pending_since > 0 and status.observed_at >= self.pending_since:
            task_id = self.pending_task_id
            expected = self.pending_expected
            confirmed = False
            if expected == "playing":
                confirmed = status.state == "playing"
            elif expected == "paused":
                confirmed = status.state == "paused"
            elif expected == "stopped":
                confirmed = status.state in ("closed", "ended", "paused", "idle", "failed")
            elif expected == "seeked":
                # The owner clamps seeks to media bounds, so confirmation is
                # the observed post-command position, not the requested value.
                confirmed = status.state in ("playing", "paused")
            if confirmed:
                suffix = f" at {format_time(status.position_ms)} ({status.position_ms} ms)"
                self.activity_var.set(f"{task_id}: observed owner confirmation — {status.state}{suffix}")
                self._clear_pending()
            elif status.state in ("ended", "failed", "closed", "lost", "idle"):
                # A terminal observation settles (and never confirms) the
                # pending request; do not leave a stale pending indicator.
                self.activity_var.set(
                    f"{task_id}: observed terminal state {status.state}; request was not confirmed as {expected}."
                )
                self._clear_pending()
        self._render_status()

    def _set_pending_seek_target(self, target_ms: int | None) -> None:
        self._pending_seek_target_ms = target_ms

    def _clear_pending(self) -> None:
        self.pending_task_id = None
        self.pending_expected = None
        self.pending_since = 0.0
        self._pending_seek_target_ms = None

    def _render_status(self) -> None:
        self._update_connection_label()
        self.playback_state_var.set(f"Playback status: {self._observed_state_text()}")
        status = self.status
        if status.connected and status.state != "idle":
            total = format_time(status.duration_ms) if status.duration_ms > 0 else "--:--"
            self.position_var.set(
                f"Observed position: {format_time(status.position_ms)} / {total} "
                f"({status.position_ms / 1000.0:.1f} s)"
            )
            if status.duration_ms > 0:
                self.progress["value"] = max(0, min(1000, int(status.position_ms * 1000 / status.duration_ms)))
            else:
                self.progress["value"] = 0
        else:
            self.position_var.set("Observed position: --:-- / --:--")
            self.progress["value"] = 0

        if not status.connected:
            lines = ["Waiting for a connected playback owner.", "No playback state is confirmed while disconnected."]
        else:
            lines = [
                "Intent reducer observed state: "
                f"{status.intent_state_name or 'unknown'} "
                f"(generation {status.intent_generation}, sequence {status.intent_sequence}, "
                f"bound={'yes' if status.intent_bound else 'no'})",
                "Lease: "
                f"{status.lease_state or '-'} (generation {status.lease_generation}, "
                f"next seq {status.lease_next_sequence}, server {status.lease_server_state or '-'})",
                f"Observed media: offer {status.offer_id or '-'} · work {status.work_id or '-'} · "
                f"edition {status.edition_id or '-'}",
                f"Transport: encoder {status.encoder_id or '-'} · destination {status.destination_id or '-'}",
            ]
            if self.pending_task_id:
                lines.append(
                    f"Request pending (not yet confirmation): {self.pending_task_id} "
                    f"awaiting observed {self.pending_expected}"
                )
            if status.errors:
                lines.append("Owner errors: " + "; ".join(status.errors))
            if status.warnings:
                lines.append("Warnings: " + "; ".join(status.warnings))
        self.detail_var.set("\n".join(lines))
        self._update_controls()

    def _update_controls(self) -> None:
        active = self.connected and not self.closing and not self.closed
        for task_id, button in self.task_buttons.items():
            available = self._control_available(task_id)
            button.state(["!disabled"] if available else ["disabled"])
        available_seek = self._control_available("media.seek")
        self.seek_apply_button.state(["!disabled"] if available_seek else ["disabled"])
        self.seek_entry.state(["!disabled"] if active else ["disabled"])
        options_enabled = active and self.command_busy is None
        self.start_over_check.state(["!disabled"] if options_enabled else ["disabled"])
        self.hls_check.state(["!disabled"] if options_enabled else ["disabled"])
        stream_enabled = options_enabled and bool(self.hls_var.get())
        self.audio_picker.state(["!disabled"] if stream_enabled else ["disabled"])
        self.subtitle_picker.state(["!disabled"] if stream_enabled else ["disabled"])
        tracks_refresh_enabled = (
            not self.closing
            and not self.closed
            and self.selected_offer is not None
            and not self.tracks_busy
        )
        self.tracks_refresh_button.state(["!disabled"] if tracks_refresh_enabled else ["disabled"])
        refresh_enabled = (
            not self.closing
            and not self.closed
            and not self.reconnecting
            and (self.connected or self.selected_offer is not None)
        )
        self.refresh_button.state(["!disabled"] if refresh_enabled else ["disabled"])
        reconnect_enabled = (
            not self.closing
            and not self.closed
            and not self.connected
            and not self.reconnecting
            and self.owner_disconnected
        )
        self.reconnect_button.state(["!disabled"] if reconnect_enabled else ["disabled"])
        catalog_enabled = active and not self.catalog_busy
        self.search_button.state(["!disabled"] if catalog_enabled else ["disabled"])
        self.browse_button.state(["!disabled"] if catalog_enabled else ["disabled"])
        self.continue_button.state(["!disabled"] if catalog_enabled else ["disabled"])
        self.select_button.state(["!disabled"] if catalog_enabled else ["disabled"])
        for entry in (self.search_entry, self.work_entry, self.edition_entry):
            entry.state(["!disabled"] if (active or not self.closing) else ["disabled"])
        self.results_list.configure(state=tk.NORMAL if not self.closing else tk.DISABLED)

    def _control_available(self, task_id: str) -> bool:
        if self.closing or self.closed or not self.connected:
            return False
        if task_id == "media.stop":
            return self.command_busy is None
        if self.command_busy is not None:
            return False
        state = self.status.state if self.status.connected else "idle"
        if task_id == "media.play":
            target = (self.work_var.get().strip(), self.edition_var.get().strip())
            return all(target) and not self.resolving_edition and target != self.failed_edition
        if task_id == "media.pause":
            return state == "playing"
        if task_id == "media.resume":
            return state == "paused"
        if task_id == "media.seek":
            return state in ("playing", "paused")
        return False

    def _on_hls_changed(self, *_args: Any) -> None:
        if hasattr(self, "audio_entry"):
            self._update_controls()

    def _show_selection_error(self, message: str) -> None:
        self._selection_error = message
        self.error_var.set(message)

    def _on_selection_text_changed(self, *_args: Any) -> None:
        if self._selection_error and self.error_var.get() == self._selection_error:
            self.error_var.set("")
        self._selection_error = ""
        offer = self.selected_offer
        work = self.work_var.get().strip()
        edition = self.edition_var.get().strip()
        if self._row_target is not None and self._row_target != (work, edition):
            self._row_target = None
            self.results_list.selection_clear(0, tk.END)
        if self._row_target is None and offer is None:
            self.offer_var.set("Manual selection. Select the exact edition to check availability.")
            self.activity_var.set("IDs edited. Choose a row or press Alt+E to check the entered edition.")
        if offer is not None:
            if offer.get("work_id") != work or offer.get("edition_id") != edition:
                self.selected_offer = None
                self.offer_var.set(
                    "Selection changed; no offer is selected for this exact edition yet."
                )
                self._invalidate_tracks(
                    "Selection changed; select the exact edition again to load fresh tracks."
                )
        elif self.tracks is not None or self.tracks_busy or self._track_request_id is not None:
            self._invalidate_tracks(
                "Selection changed; select an exact edition to load fresh tracks."
            )
        self._update_controls()

    # -- track picker / tracks --json --------------------------------------
    @staticmethod
    def _audio_track_label(track: AudioTrack) -> str:
        parts = [str(track.stream_index), track.language or "und"]
        layout = track.channel_layout
        if layout:
            parts.append(layout)
        elif track.channels:
            parts.append(f"{track.channels}ch")
        if track.codec:
            parts.append(track.codec)
        if track.default:
            parts.append("default")
        return " · ".join(parts)

    @staticmethod
    def _subtitle_track_label(track: SubtitleTrack) -> str:
        parts = [str(track.stream_index), track.language or "und"]
        if track.role:
            parts.append(track.role)
        if track.kind:
            parts.append(track.kind)
        if track.codec:
            parts.append(track.codec)
        if track.forced:
            parts.append("forced")
        if track.hearing_impaired:
            parts.append("SDH")
        if track.hls_burn_in_supported:
            parts.append("burn-in supported")
        else:
            parts.append(f"burn-in unsupported: {track.burn_in_reason_display}")
        return " · ".join(parts)

    def _invalidate_tracks(self, message: str) -> None:
        self._track_request_id = None
        self._track_request_offer_id = None
        self._track_request_work_id = None
        self._track_request_edition_id = None
        self._track_restore = None
        self.tracks_busy = False
        self.tracks = None
        self.audio_tracks = ()
        self.subtitle_tracks = ()
        self._audio_label_to_index = {}
        self._subtitle_label_to_index = {}
        self.audio_picker.configure(values=[AUDIO_DEFAULT_LABEL])
        self.subtitle_picker.configure(values=[SUBTITLE_OFF_LABEL])
        self.audio_var.set("")
        self.subtitle_var.set("")
        self.tracks_status_var.set(message)

    def _selected_audio_index(self) -> int | None:
        raw = self.audio_var.get().strip()
        if raw == "" or raw == AUDIO_DEFAULT_LABEL:
            return None
        if raw in self._audio_label_to_index:
            return self._audio_label_to_index[raw]
        return parse_stream_index(raw, "Audio stream index")

    def _selected_subtitle_index(self) -> int | None:
        raw = self.subtitle_var.get().strip()
        if raw == "" or raw == SUBTITLE_OFF_LABEL:
            return None
        if raw in self._subtitle_label_to_index:
            return self._subtitle_label_to_index[raw]
        return parse_stream_index(raw, "Subtitle stream index")

    def _selected_audio_index_quiet(self) -> int | None:
        try:
            return self._selected_audio_index()
        except ValueError:
            return None

    def _selected_subtitle_index_quiet(self) -> int | None:
        try:
            return self._selected_subtitle_index()
        except ValueError:
            return None

    @property
    def selected_audio_index(self) -> int | None:
        return self._selected_audio_index_quiet()

    @property
    def selected_subtitle_index(self) -> int | None:
        index = self._selected_subtitle_index_quiet()
        if index is None:
            return None
        track = next((t for t in self.subtitle_tracks if t.stream_index == index), None)
        if track is None or not track.hls_burn_in_supported:
            return None
        return index

    def _current_tracks(self) -> Tracks | None:
        offer = self.selected_offer
        if offer is None or self.tracks is None:
            return None
        if self.tracks.offer_id != str(offer.get("offer_id") or ""):
            return None
        work = self.work_var.get().strip()
        edition = self.edition_var.get().strip()
        if offer.get("work_id") != work or offer.get("edition_id") != edition:
            return None
        return self.tracks

    def _request_tracks(self, offer: dict[str, Any], preserve_selection: bool = False) -> None:
        offer_id = str(offer.get("offer_id") or "").strip()
        work_id = str(offer.get("work_id") or "").strip()
        edition_id = str(offer.get("edition_id") or "").strip()
        if not offer_id:
            self._invalidate_tracks("Tracks: selected offer has no offer id.")
            self._update_controls()
            return
        previous = self._current_tracks() if preserve_selection else None
        self._track_restore = None
        if previous is not None and previous.offer_id == offer_id:
            audio = self.selected_audio_index
            subtitle = self.selected_subtitle_index
            self._track_restore = _TrackRestore(
                offer_id, previous.source_revision,
                next((t for t in previous.audio_tracks if t.stream_index == audio), None),
                next((t for t in previous.subtitle_tracks if t.stream_index == subtitle), None),
            )
        request_id = self._request_id("tracks")
        self._track_request_id = request_id
        self._track_request_offer_id = offer_id
        self._track_request_work_id = work_id
        self._track_request_edition_id = edition_id
        self.tracks_busy = True
        self.tracks = None
        self.audio_tracks = ()
        self.subtitle_tracks = ()
        self._audio_label_to_index = {}
        self._subtitle_label_to_index = {}
        self.audio_picker.configure(values=[AUDIO_DEFAULT_LABEL])
        self.subtitle_picker.configure(values=[SUBTITLE_OFF_LABEL])
        if self._track_restore is None or self.audio_var.get().strip() != AUDIO_DEFAULT_LABEL:
            self.audio_var.set("")
        if self._track_restore is None or self.subtitle_var.get().strip() != SUBTITLE_OFF_LABEL:
            self.subtitle_var.set("")
        self.tracks_status_var.set(
            f"Tracks: loading for offer {offer_id} via native tracks --json…"
        )
        self.backend.submit_tracks(offer_id, request_id)
        self._update_controls()

    def _on_tracks_result(self, event: dict[str, Any]) -> None:
        request = event.get("request") if isinstance(event.get("request"), dict) else {}
        request_id = str(event.get("request_id") or "")
        if request_id != self._track_request_id:
            return  # stale result from a superseded selection/refresh
        offer_id = str(request.get("offer_id") or self._track_request_offer_id or "")
        work_id = str(
            self._track_request_work_id
            if self._track_request_work_id is not None
            else request.get("work_id") or ""
        )
        edition_id = str(
            self._track_request_edition_id
            if self._track_request_edition_id is not None
            else request.get("edition_id") or ""
        )
        current = self.selected_offer
        current_valid = (
            not self.closing
            and current is not None
            and str(current.get("offer_id") or "") == offer_id
            and self.work_var.get().strip() == work_id
            and self.edition_var.get().strip() == edition_id
        )
        if not current_valid:
            self._invalidate_tracks(
                "Tracks result discarded because the exact edition/offer selection changed."
            )
            self._update_controls()
            return
        self.tracks_busy = False
        self._track_request_id = None
        self._track_request_offer_id = None
        self._track_request_work_id = None
        self._track_request_edition_id = None
        restore = self._track_restore
        self._track_restore = None
        if not event.get("ok"):
            message = str(event.get("message") or "native tracks query failed")
            self._invalidate_tracks(
                f"Tracks unavailable for offer {offer_id}: {message}"
            )
            self.error_var.set(f"tracks failed for offer {offer_id}: {message}")
            self.activity_var.set("Tracks could not be loaded; no stale stream index is retained.")
            self._update_controls()
            return
        try:
            parsed = parse_tracks_payload(event.get("data"), expected_offer_id=offer_id)
        except ValueError as exc:
            self._invalidate_tracks(f"Tracks rejected for offer {offer_id}: {exc}")
            self.error_var.set(f"tracks rejected: {exc}")
            self.activity_var.set("Invalid tracks response rejected; no stream index was applied.")
            self._update_controls()
            return
        self.tracks = parsed
        self.audio_tracks = parsed.audio_tracks
        self.subtitle_tracks = parsed.subtitle_tracks
        audio_labels = [self._audio_track_label(track) for track in parsed.audio_tracks]
        subtitle_labels = [self._subtitle_track_label(track) for track in parsed.subtitle_tracks]
        self._audio_label_to_index = {
            label: track.stream_index
            for label, track in zip(audio_labels, parsed.audio_tracks)
        }
        self._subtitle_label_to_index = {
            label: track.stream_index
            for label, track in zip(subtitle_labels, parsed.subtitle_tracks)
        }
        self.audio_picker.configure(values=[AUDIO_DEFAULT_LABEL, *audio_labels])
        self.subtitle_picker.configure(values=[SUBTITLE_OFF_LABEL, *subtitle_labels])
        audio_by_index = {track.stream_index: label for label, track in zip(audio_labels, parsed.audio_tracks)}
        subtitle_by_index = {
            track.stream_index: (label, track)
            for label, track in zip(subtitle_labels, parsed.subtitle_tracks)
        }
        current_audio = self._selected_audio_index_quiet()
        current_subtitle = self._selected_subtitle_index_quiet()
        restore_audio = restore_subtitle = None
        # A rescan can reuse the offer and stream numbers for different bytes.
        # Compare frozen track records independently, including for legacy
        # responses where neither side supplies a revision. Row order is immaterial.
        if restore and restore.offer_id == offer_id and restore.source_revision == parsed.source_revision:
            if restore.audio is not None and restore.audio in parsed.audio_tracks:
                restore_audio = restore.audio.stream_index
            if restore.subtitle is not None and restore.subtitle in parsed.subtitle_tracks:
                restore_subtitle = restore.subtitle.stream_index
        # Explicit Default and Off override saved choices, including during loading.
        explicit_default = self.audio_var.get().strip() == AUDIO_DEFAULT_LABEL
        explicit_off = self.subtitle_var.get().strip() == SUBTITLE_OFF_LABEL
        chosen_audio = current_audio if current_audio in audio_by_index else None
        if not explicit_default:
            if chosen_audio is None and restore_audio in audio_by_index:
                chosen_audio = restore_audio
            self.audio_var.set(audio_by_index[chosen_audio] if chosen_audio is not None else "")
        chosen_subtitle = current_subtitle
        subtitle_choice = subtitle_by_index.get(chosen_subtitle) if chosen_subtitle is not None else None
        if subtitle_choice is None or not subtitle_choice[1].hls_burn_in_supported:
            subtitle_choice = subtitle_by_index.get(restore_subtitle) if restore_subtitle is not None else None
        if not explicit_off:
            if subtitle_choice is not None and subtitle_choice[1].hls_burn_in_supported:
                self.subtitle_var.set(subtitle_choice[0])
            else:
                self.subtitle_var.set("")
        supported_count = sum(1 for t in parsed.subtitle_tracks if t.hls_burn_in_supported)
        summary = (
            f"Tracks for offer {offer_id}: {len(parsed.audio_tracks)} audio · "
            f"{len(parsed.subtitle_tracks)} subtitle ({supported_count} burn-in supported)"
        )
        unsupported = [t for t in parsed.subtitle_tracks if not t.hls_burn_in_supported]
        if unsupported:
            details = "; ".join(
                f"stream {t.stream_index}: {t.burn_in_reason_display}" for t in unsupported
            )
            summary += f". Unsupported burn-in: {details}"
        self.tracks_status_var.set(summary)
        self.error_var.set("")
        self.activity_var.set(
            f"Tracks loaded for offer {offer_id} via native tracks --json "
            f"({len(parsed.audio_tracks)} audio, {len(parsed.subtitle_tracks)} subtitle)."
        )
        self._update_controls()

    def _validate_hls_track_selection(self) -> tuple[int | None, int | None]:
        audio_index = self._selected_audio_index()
        subtitle_index = self._selected_subtitle_index()
        tracks = self._current_tracks()
        if audio_index is not None:
            if tracks is None:
                raise ValueError(
                    "Audio stream index selection requires loaded tracks for the selected exact offer; "
                    "wait for tracks or press Refresh tracks (Alt+T)."
                )
            if audio_index not in {t.stream_index for t in tracks.audio_tracks}:
                raise ValueError(
                    f"Audio stream index {audio_index} is not available for offer {tracks.offer_id}."
                )
        if subtitle_index is not None:
            if tracks is None:
                raise ValueError(
                    "Subtitle stream index selection requires loaded tracks for the selected exact offer; "
                    "wait for tracks or press Refresh tracks (Alt+T)."
                )
            track = next((t for t in tracks.subtitle_tracks if t.stream_index == subtitle_index), None)
            if track is None:
                raise ValueError(
                    f"Subtitle stream index {subtitle_index} is not available for offer {tracks.offer_id}."
                )
            if not track.hls_burn_in_supported:
                raise ValueError(
                    f"Subtitle stream index {subtitle_index} does not support HLS burn-in: "
                    f"{track.burn_in_reason_display}"
                )
        return audio_index, subtitle_index

    # -- catalog -----------------------------------------------------------
    def _request_id(self, prefix: str = "catalog") -> str:
        self._request_counter += 1
        return f"{prefix}-{self._request_counter}"

    def _set_catalog_busy(self, busy: bool, message: str = "") -> None:
        self.catalog_busy = busy
        self.catalog_busy_var.set(message)
        self._update_controls()

    def _do_search(self):
        if self.closing:
            return "break"
        if self.catalog_busy:
            self.error_var.set("A catalog request is already in progress.")
            return "break"
        query = self.search_var.get().strip()
        if not query:
            self.error_var.set("Enter a search query.")
            self.search_entry.focus_set()
            return "break"
        self.error_var.set("")
        control = self.control_by_task.get("media.search")
        label = control.task_id if control else "media.search"
        self.backend.submit_catalog("search", self._request_id(), query=query)
        self._set_catalog_busy(True, f"Searching for “{query}” via {label}…")
        self.activity_var.set(f"Search requested ({label}, control {control.control_id if control else '-'}).")
        return "break"

    def _do_browse(self):
        if self.closing:
            return "break"
        if self.catalog_busy:
            self.error_var.set("A catalog request is already in progress.")
            return "break"
        self.error_var.set("")
        control = self.control_by_task.get("media.browse")
        label = control.task_id if control else "media.browse"
        self.backend.submit_catalog("browse", self._request_id())
        self._set_catalog_busy(True, f"Browsing library via {label}…")
        self.activity_var.set(f"Browse requested ({label}, control {control.control_id if control else '-'}).")
        return "break"

    def _do_continue_watching(self):
        if self.closing or not self.connected or self.catalog_busy:
            return "break"
        self.error_var.set("")
        self.backend.submit_catalog("continue-watching", self._request_id())
        self._set_catalog_busy(True, "Loading Continue Watching…")
        return "break"

    def _do_select(self):
        if self.closing:
            return "break"
        if self.catalog_busy:
            self.error_var.set("A catalog request is already in progress.")
            return "break"
        work_id = self.work_var.get().strip()
        edition_id = self.edition_var.get().strip()
        if not work_id:
            self.error_var.set("Select a catalog item or enter a work ID first.")
            self.work_entry.focus_set()
            return "break"
        if not edition_id:
            self.error_var.set("An exact edition ID is required to select an offer.")
            self.edition_entry.focus_set()
            return "break"
        try:
            validate_repl_token(work_id, "Work ID", allow_leading_dash=False)
            validate_repl_token(edition_id, "Edition ID", allow_leading_dash=True)
        except ValueError as exc:
            self.error_var.set(str(exc))
            return "break"
        self.error_var.set("")
        control = self.control_by_task.get("media.details")
        label = control.task_id if control else "media.details"
        self.resolving_edition = True
        self.selected_offer = None
        self.offer_var.set("Resolving exact edition…")
        self._invalidate_tracks(
            f"Selecting exact edition {edition_id}; tracks will load for the returned offer."
        )
        self.backend.submit_catalog(
            "select", self._request_id(), work_id=work_id, edition_id=edition_id
        )
        self._set_catalog_busy(True, f"Selecting exact edition {edition_id} via {label}…")
        self.activity_var.set(
            f"Exact edition select requested ({label}, control {control.control_id if control else '-'})."
        )
        return "break"

    @staticmethod
    def _edition_summary(edition_id: str) -> str:
        return edition_id if len(edition_id) <= 32 else f"{edition_id[:12]}…{edition_id[-19:]}"

    def _item_label(self, item: dict[str, Any], index: int, duplicate: bool = False) -> str:
        title = str(item.get("title") or "(untitled)")
        year = item.get("release_year")
        year_text = f" ({year})" if year is not None else ""
        progress = item.get("resume_label", "")
        media_type = item.get("media_type") or "media"
        identity = item.get("media_identity") if isinstance(item.get("media_identity"), dict) else {}
        work_id = str(identity.get("work_id") or "")
        edition_id = str(identity.get("edition_id") or "")
        provider = str(item.get("provider") or "")
        if duplicate:
            # The list has no horizontal scrollbar. Put distinguishing details
            # before the potentially long shared title. Full IDs remain editable.
            short_id = self._edition_summary(edition_id)
            return (
                f"{index + 1}. Edition {short_id or '?'} · {provider or '?'} — "
                f"{title}{year_text}{progress} — {media_type} · work {work_id or '?'}"
            )
        return (
            f"{index + 1}. {title}{year_text}{progress} — {media_type} · work {work_id or '?'} · "
            f"edition {edition_id or '?'} · source {provider or '?'}"
        )

    def _on_catalog_result(self, event: dict[str, Any]) -> None:
        action = event.get("action")
        if action == "tracks":
            if self.closing:
                return
            self._on_tracks_result(event)
            return
        request = event.get("request") if isinstance(event.get("request"), dict) else {}
        if action == "select":
            self.resolving_edition = False
            requested_work = str(request.get("work_id", ""))
            requested_edition = str(request.get("edition_id", ""))
            target = (self.work_var.get().strip(), self.edition_var.get().strip())
            if (requested_work, requested_edition) != target:
                # Neither an old success nor an old failure describes this row.
                # Preserve its retry requirement as well as its visible identity.
                self._set_catalog_busy(False)
                if not self.closing:
                    if self._row_target is None:
                        self._invalidate_tracks("Select the current exact edition to load tracks.")
                    if not self.error_var.get() or self.error_var.get() == self._selection_error:
                        self._show_selection_error("Stale select result discarded: the selection changed during lookup.")
                    self.activity_var.set("Press Alt+E to check the current edition.")
                return
            # A failed explicit lookup requires a retry or a different target.
            self.failed_edition = (requested_work, requested_edition)
        self._set_catalog_busy(False)
        if self.closing:
            return
        if not event.get("ok"):
            if action == "select":
                self.selected_offer = None
                self.offer_var.set("Exact edition unavailable. Retry selection or choose another edition.")
                self._invalidate_tracks("Exact edition select failed; no tracks are loaded.")
                self._show_selection_error(f"select failed: {event.get('message')}")
            else:
                self.error_var.set(f"{action} failed: {event.get('message')}")
            self.activity_var.set(f"Catalog {action} failed; previous results are unchanged.")
            return
        data = event.get("data") if isinstance(event.get("data"), dict) else {}
        if action in ("browse", "search", "continue-watching"):
            items = data.get("items") if isinstance(data.get("items"), list) else []
            normalized = [item for item in items if isinstance(item, dict)]
            if action == "continue-watching":
                if not isinstance(data.get("items"), list) or len(normalized) != len(items):
                    self.error_var.set("Invalid Continue Watching result. Try again.")
                    return
                for item in normalized:
                    position, duration = item.get("position_ms"), item.get("duration_ms")
                    identity = {key: item.get(key) for key in ("work_id", "edition_id")}
                    if (type(position) is not int or type(duration) is not int
                            or not 0 < position < duration
                            or not all(isinstance(v, str) and v.strip() for v in identity.values())):
                        self.error_var.set("Invalid Continue Watching result. Try again.")
                        return
                    item["media_identity"] = identity
                    item["resume_label"] = f" · Resume at {format_time(position)} / {format_time(duration)}"
            # Only a validated replacement retires the previous Play target.
            # The observed playback session and its transport remain independent.
            self.selected_offer = None
            self._row_target = None
            self._invalidate_tracks("Select an exact edition to load tracks.")
            self.work_var.set("")
            self.edition_var.set("")
            self.offer_var.set("Choose a result or enter a work ID and exact edition ID to play.")
            self.catalog_items = normalized
            self.results_list.delete(0, tk.END)
            titles = Counter(str(item.get("title") or "").strip().casefold() for item in normalized)
            for index, item in enumerate(normalized):
                duplicate = titles[str(item.get("title") or "").strip().casefold()] > 1
                self.results_list.insert(tk.END, self._item_label(item, index, duplicate))
            if normalized:
                self.activity_var.set(
                    f"{len(normalized)} catalog item(s) returned for {action}; "
                    "choose one with Up/Down and press Enter to check that edition."
                )
                # Enter alone is unambiguous only for a single result.
                self.results_list.focus_set()
            else:
                self.activity_var.set("No unfinished titles to continue." if action == "continue-watching"
                                      else f"No catalog items returned for {action}.")
            self.results_list.selection_clear(0, tk.END)
            self.error_var.set("")
        elif action == "select":
            offer = data.get("offer") if isinstance(data.get("offer"), dict) else None
            if offer is None:
                self.selected_offer = None
                self._invalidate_tracks("No offer was returned; no tracks are loaded.")
                self.offer_var.set("No offer was returned for the selected edition.")
                self._show_selection_error("select returned no offer.")
                return
            if offer.get("work_id") != requested_work or offer.get("edition_id") != requested_edition:
                self.selected_offer = None
                self._invalidate_tracks("Exact edition mismatch rejected; no tracks are loaded.")
                self.offer_var.set("Offer rejected: controller returned a different work or edition.")
                self._show_selection_error(
                    "Exact edition mismatch: requested "
                    f"{requested_work}/{requested_edition}, received "
                    f"{offer.get('work_id')}/{offer.get('edition_id')}."
                )
                return
            self.failed_edition = None
            self.selected_offer = offer
            self.work_var.set(requested_work)
            self.edition_var.set(requested_edition)
            self.offer_var.set(
                f"Selected offer {offer.get('offer_id')} · work {offer.get('work_id')} · "
                f"edition {offer.get('edition_id')} · rendition {offer.get('rendition_id', '-')} · "
                f"readiness {data.get('readiness') or offer.get('readiness') or '-'} · "
                f"{offer.get('provider', '-')}:{offer.get('provider_item_id', '-')} · "
                f"{offer.get('width', '?')}x{offer.get('height', '?')} {offer.get('video_codec') or ''}"
            )
            self._request_tracks(offer, preserve_selection=False)
            self.activity_var.set("Exact edition selected. Loading tracks. Press Play when ready.")
            self.error_var.set("")
            play_button = self.task_buttons.get("media.play")
            if play_button is not None and self.connected:
                play_button.focus_set()

    def _on_result_selected(self, _event: Any = None) -> None:
        selection = self.results_list.curselection()
        if not selection:
            return
        index = int(selection[0])
        if index < 0 or index >= len(self.catalog_items):
            return
        self._apply_result_index(index)

    def _reveal_selected_result(self, _event: Any) -> None:
        # Wrapping feedback or resizing the window can shrink the viewport
        # after the keyboard handler has already scrolled to the selected row.
        selection = self.results_list.curselection()
        if selection:
            self.results_list.see(selection[0])

    def _select_result_index(self, index: int) -> None:
        if index < 0 or index >= self.results_list.size():
            return
        self.results_list.selection_clear(0, tk.END)
        self.results_list.selection_set(index)
        self.results_list.activate(index)
        self.results_list.see(index)
        self._apply_result_index(index)

    def _move_result(self, delta: int):
        if self.closing or self.results_list.size() == 0:
            return "break"
        selection = self.results_list.curselection()
        if not selection:
            # Tk keeps an ACTIVE index of 0 even when nothing is selected, so
            # the first Down/Up must move to an end of the list explicitly.
            target = 0 if delta > 0 else self.results_list.size() - 1
        else:
            current = int(selection[0])
            target = max(0, min(self.results_list.size() - 1, current + delta))
        self._select_result_index(target)
        return "break"

    def _jump_result(self, index: int):
        if self.closing or self.results_list.size() == 0:
            return "break"
        self._select_result_index(max(0, min(self.results_list.size() - 1, index)))
        return "break"

    def _apply_result_index(self, index: int) -> None:
        item = self.catalog_items[index]
        identity = item.get("media_identity") if isinstance(item.get("media_identity"), dict) else {}
        work_id = str(identity.get("work_id") or "")
        edition_id = str(identity.get("edition_id") or "")
        self.selected_offer = None
        self._row_target = None
        self.work_var.set(work_id)
        self.edition_var.set(edition_id)
        self._row_target = (work_id.strip(), edition_id.strip())
        self._invalidate_tracks(
            "Catalog item selected; press Select exact edition to load tracks for its offer."
        )
        # Bound the summary so long titles cannot collapse the list. The
        # full title stays in the list and both exact IDs remain editable.
        edition = self._edition_summary(edition_id)
        title = ' '.join(str(item.get('title') or '(untitled)').split())
        if len(title) > 32:
            title = title[:31] + '…'
        self.offer_var.set(f"Result {index + 1}: {title} · edition {edition or '?'}")
        self.activity_var.set(
            "Catalog item selected; work and exact edition fields filled. "
            "Activate Select exact edition (Alt+E or Enter in the list)."
        )
        self._update_controls()

    def _on_result_activate(self, _event: Any = None):
        if self.closing:
            return "break"
        selection = self.results_list.curselection()
        if selection:
            index = int(selection[0])
        elif self.results_list.size() == 1 and not (self.work_var.get().strip() or self.edition_var.get().strip()):
            index = 0
            self._select_result_index(index)
        else:
            self._show_selection_error(
                "Choose a result with Up/Down before pressing Enter." if self.catalog_items
                else "No catalog result is selected."
            )
            return "break"
        if 0 <= index < len(self.catalog_items):
            self._do_select()
        else:
            self.error_var.set("No catalog result is selected.")
        return "break"

    # -- transport ---------------------------------------------------------
    def _activate_task(self, task_id: str) -> None:
        if self.closing or self.closed:
            return
        control = self.control_by_task.get(task_id)
        if control is None or not control.is_transport:
            self.error_var.set(f"Unknown transport task {task_id!r}.")
            return
        if not self._control_available(task_id):
            if not self.connected:
                self.error_var.set("Playback owner is not connected.")
            elif self.command_busy is not None:
                self.error_var.set(f"Please wait: {self.command_busy} is still awaiting a reply.")
            elif task_id == "media.play" and self.resolving_edition:
                self._show_selection_error("Wait for the exact edition lookup to finish.")
            elif task_id == "media.play" and self.failed_edition == (
                self.work_var.get().strip(), self.edition_var.get().strip()
            ):
                self._show_selection_error("Retry Select exact edition or choose a different edition before Play.")
            elif task_id == "media.play":
                self.error_var.set("Select a work and exact edition before Play.")
            elif task_id == "media.pause":
                self.error_var.set("Pause is available when playback is observed playing.")
            elif task_id == "media.resume":
                self.error_var.set("Resume is available when playback is observed paused.")
            elif task_id == "media.seek":
                self.error_var.set("Seek is available while playback is observed playing or paused.")
            return
        if task_id == "media.seek":
            self._focus_seek_entry()
            return

        operation = control.operation
        detail = ""
        if operation == "play":
            work_id = self.work_var.get().strip()
            edition_id = self.edition_var.get().strip()
            try:
                validate_repl_token(work_id, "Work ID", allow_leading_dash=False)
                validate_repl_token(edition_id, "Edition ID", allow_leading_dash=True)
            except ValueError as exc:
                self.error_var.set(str(exc))
                return
            line = f"play {work_id} --edition {edition_id}"
            if self.hls_var.get():
                try:
                    audio_index = self._selected_audio_index()
                except ValueError as exc:
                    self.error_var.set(str(exc))
                    self.audio_picker.focus_set()
                    return
                try:
                    subtitle_index = self._selected_subtitle_index()
                except ValueError as exc:
                    self.error_var.set(str(exc))
                    self.subtitle_picker.focus_set()
                    return
                if self.tracks_busy:
                    self.error_var.set(
                        "Tracks are still loading for the selected exact offer; wait or refresh tracks before Play."
                    )
                    return
                try:
                    audio_index, subtitle_index = self._validate_hls_track_selection()
                except ValueError as exc:
                    self.error_var.set(str(exc))
                    return
                line += " --hls"
                if audio_index is not None:
                    line += f" --audio {audio_index}"
                if subtitle_index is not None:
                    line += f" --subtitle {subtitle_index}"
                detail = (
                    f" [HLS audio={audio_index if audio_index is not None else 'default'} "
                    f"subtitle={subtitle_index if subtitle_index is not None else 'default'}]"
                )
            if self.start_over_var.get():
                line += " --no-resume"
                detail += " [start from beginning]"
        elif operation == "pause":
            line = "pause"
        elif operation == "resume":
            line = "resume"
        elif operation == "stop":
            line = "stop"
        else:
            self.error_var.set(f"Unsupported transport operation {operation!r}.")
            return
        self._dispatch_control(control, line, detail)

    def _dispatch_control(self, control: ControlDecl, line: str, detail: str = "") -> None:
        self.error_var.set("")
        self.command_busy = control.task_id
        self.pending_task_id = control.task_id
        self.pending_expected = EXPECTED_OBSERVATION.get(control.task_id)
        self.pending_since = 0.0
        self._set_pending_seek_target(None)
        self.activity_var.set(
            f"Requested {control.task_id} via {control.control_id}{detail} "
            f"(permission {', '.join(control.permissions)}; awaiting observed confirmation…)"
        )
        self.backend.submit_control(control.task_id, line, control.operation)
        self.catalog_busy_var.set("")
        self._update_controls()

    def _apply_seek_from_entry(self):
        if self.closing:
            return "break"
        if not self._control_available("media.seek"):
            if not self.connected:
                self.error_var.set("Playback owner is not connected.")
            elif self.command_busy is not None:
                self.error_var.set(f"Please wait: {self.command_busy} is still awaiting a reply.")
            else:
                self.error_var.set("Seek is available while playback is observed playing or paused.")
            return "break"
        try:
            target_ms = parse_position_ms(self.seek_var.get())
        except ValueError as exc:
            self.error_var.set(str(exc))
            self.seek_entry.focus_set()
            return "break"
        self._dispatch_seek(target_ms)
        return "break"

    def _dispatch_seek(self, target_ms: int) -> None:
        control = self.control_by_task["media.seek"]
        self.error_var.set("")
        self.command_busy = control.task_id
        self.pending_task_id = control.task_id
        self.pending_expected = EXPECTED_OBSERVATION.get(control.task_id)
        self.pending_since = 0.0
        self._set_pending_seek_target(target_ms)
        seconds = f"{target_ms / 1000.0:.3f}"
        self.activity_var.set(
            f"Requested {control.task_id} via {control.control_id} to {format_time(target_ms)} "
            f"({target_ms} ms); awaiting observed position…"
        )
        self.backend.submit_control(control.task_id, f"seek {seconds}", control.operation)
        self._update_controls()

    def _on_command_result(self, event: dict[str, Any]) -> None:
        task_id = str(event.get("task_id"))
        if self.command_busy == task_id:
            self.command_busy = None
        if self.closing or self.closed:
            return
        if not self.connected:
            # A reply/failure that races with owner exit must not replace the
            # visible disconnected status and Reconnect guidance.
            self.activity_var.set(
                f"{task_id}: owner disconnected before confirmation; nothing was confirmed."
            )
            self._render_status()
            return
        if event.get("ok"):
            self.pending_since = time.monotonic()
            self.activity_var.set(
                f"{task_id}: owner replied — {event.get('message')} "
                "(waiting for observed status refresh)"
            )
            self.error_var.set("")
        else:
            self._clear_pending()
            self.error_var.set(f"{task_id} failed: {event.get('message')}")
            self.activity_var.set(f"{task_id}: request failed; observed status is unchanged.")
        self.backend.request_status()
        self._last_status_request = time.monotonic()
        self._render_status()

    # -- events & close ----------------------------------------------------
    def _handle_event(self, event: dict[str, Any]) -> None:
        kind = event.get("type")
        if kind == "repl_state":
            state = event.get("state")
            if state == "connected":
                reconnected = self.reconnecting
                self.reconnecting = False
                self.owner_disconnected = False
                self.connected = True
                self.command_busy = None
                self._clear_pending()
                self.status = PlaybackStatus(connected=True, state="unknown")
                self.error_var.set("")
                if reconnected:
                    self.activity_var.set(
                        "Playback owner reconnected; requesting fresh observed status. "
                        "Nothing was replayed automatically."
                    )
                else:
                    self.activity_var.set("Playback owner connected; waiting for observed status.")
                self.backend.request_status()
                self._last_status_request = time.monotonic()
                self._render_status()
            elif state == "disconnected":
                message = str(event.get("message") or "Playback owner disconnected.")
                self.connected = False
                self.reconnecting = False
                self.owner_disconnected = True
                self.command_busy = None
                self.catalog_busy = False
                self.catalog_busy_var.set("")
                self._clear_pending()
                self.status = self.status.copy_disconnected(message)
                if not self.closing:
                    self.error_var.set(
                        f"{message}. Playback controls are disabled; use Reconnect (Alt+C) "
                        "for a fresh owner without automatic replay, or close with Ctrl+Q."
                    )
                    self.activity_var.set(
                        "Playback owner disconnected; nothing was optimistically confirmed and "
                        "nothing will replay automatically."
                    )
                self._render_status()
        elif kind == "status":
            if not self.closing:
                self._apply_status(event["status"])
        elif kind == "command_result":
            self._on_command_result(event)
        elif kind == "catalog_result":
            self._on_catalog_result(event)
        elif kind == "repl_error":
            if not self.closing:
                self.error_var.set(str(event.get("message") or "Playback owner error."))
                self.activity_var.set("Observed status could not be refreshed; previous status retained.")
        elif kind == "shutdown_complete":
            if self.closing:
                self._finish_close()

    def _poll(self) -> None:
        if self.closed:
            return
        try:
            while True:
                event = self.events.get_nowait()
                self._handle_event(event)
                if self.closed:
                    return
        except queue.Empty:
            pass
        if self.closed:
            return
        if not self.closing and self.connected and self.command_busy is None:
            now = time.monotonic()
            if now - self._last_status_request >= STATUS_POLL_INTERVAL:
                self.backend.request_status()
                self._last_status_request = now
        try:
            self._after_id = self.root.after(40, self._poll)
        except tk.TclError:
            self.closed = True

    def request_close(self) -> None:
        if self.closing or self.closed:
            return
        self.closing = True
        self.command_busy = None
        self._clear_pending()
        self.catalog_busy_var.set("Closing: stopping playback and releasing the lease…")
        self.activity_var.set("Closing safely: asking the playback owner to stop, release the lease and quit…")
        self.error_var.set("")
        self._update_connection_label()
        self._update_controls()
        try:
            self._watchdog_id = self.root.after(CLOSE_WATCHDOG_MS, self._force_close)
        except tk.TclError:
            pass
        self.backend.shutdown()

    def _force_close(self) -> None:
        if not self.closed:
            self.activity_var.set("Close timed out; closing the window now.")
            self._finish_close()

    def _finish_close(self) -> None:
        if self.closed:
            return
        self.closed = True
        self.closed_cleanly = True
        for after_id in (self._after_id, self._watchdog_id):
            if after_id is not None:
                try:
                    self.root.after_cancel(after_id)
                except tk.TclError:
                    pass
        try:
            self.root.destroy()
        except tk.TclError:
            pass
