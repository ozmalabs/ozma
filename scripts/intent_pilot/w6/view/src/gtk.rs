//! Native GTK 3 window through direct C FFI.
//!
//! Only runtime shared libraries are linked (`libgtk-3.so.0`, `libgdk-3.so.0`,
//! `libatk-1.0.so.0`, `libgobject-2.0.so.0`, `libglib-2.0.so.0`); no GTK
//! development headers or Rust GUI crates are required. GTK supplies the
//! native window, keyboard focus traversal, list selection and the AT-SPI
//! accessibility bridge for its widgets. Accessible names mirror index.html.

#![allow(dead_code)]

use std::collections::HashMap;
use std::ffi::{c_char, c_double, c_int, c_uint, c_ulong, c_void, CString};
use std::sync::mpsc;
use std::time::Duration;

use w6_view::{
    Action, UiModel, FOCUS_BODY, NAME_CHANNEL_A, NAME_CHANNEL_B, NAME_DISABLE, NAME_EVENTS,
    NAME_HANDOFF, NAME_HEADING, NAME_MAIN, NAME_MESSAGES, NAME_NAV, NAME_OLDER, NAME_QUIT,
    NAME_RESTORE, WINDOW_TITLE,
};

type GtkWidget = c_void;
type GtkWindow = c_void;
type GtkLabel = c_void;
type GtkButton = c_void;
type GtkToggleButton = c_void;
type GtkListBox = c_void;
type GtkListBoxRow = c_void;
type GtkScrolledWindow = c_void;
type GtkAdjustment = c_void;
type GtkContainer = c_void;
type GtkBox = c_void;
type AtkObject = c_void;
type GdkDisplay = c_void;

type GCallback = *const c_void;
type Gpointer = *mut c_void;

const GTK_WINDOW_TOPLEVEL: c_int = 0;
const GTK_ORIENTATION_HORIZONTAL: c_int = 1;
const GTK_ORIENTATION_VERTICAL: c_int = 0;
const GTK_SELECTION_SINGLE: c_int = 1;
const GTK_POLICY_AUTOMATIC: c_int = 1;
const GDK_KEY_PRESS_MASK: c_int = 1 << 0;
const G_PRIORITY_HIGH: c_int = -100;
const ROW_HEIGHT: c_int = 32;

#[repr(C)]
struct GList {
    data: Gpointer,
    next: *mut GList,
    prev: *mut GList,
}

/// Prefix of `GdkEventKey`; only `type`, `window`, `send_event`, `time`,
/// `state`, `keyval` are read.
#[repr(C)]
struct GdkEventKey {
    type_: c_int,
    _pad0: c_int,
    window: Gpointer,
    send_event: u8,
    _pad1: [u8; 3],
    time: c_uint,
    state: c_uint,
    keyval: c_uint,
}

#[link(name = "libgtk-3.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn gtk_init(argc: *mut c_int, argv: *mut *mut *mut c_char);
    fn gtk_main();
    fn gtk_main_quit();
    fn gtk_window_new(window_type: c_int) -> *mut GtkWidget;
    fn gtk_window_set_title(window: *mut GtkWindow, title: *const c_char);
    fn gtk_window_set_default_size(window: *mut GtkWindow, width: c_int, height: c_int);
    fn gtk_window_set_wmclass(
        window: *mut GtkWindow,
        wmclass_name: *const c_char,
        wmclass_class: *const c_char,
    );
    fn gtk_window_present(window: *mut GtkWindow);
    fn gtk_window_get_focus(window: *mut GtkWindow) -> *mut GtkWidget;
    fn gtk_window_set_focus(window: *mut GtkWindow, focus: *mut GtkWidget);
    fn gtk_container_add(container: *mut GtkContainer, widget: *mut GtkWidget);
    fn gtk_container_get_children(container: *mut GtkContainer) -> *mut GList;
    fn gtk_box_new(orientation: c_int, spacing: c_int) -> *mut GtkWidget;
    fn gtk_box_pack_start(
        box_: *mut GtkBox,
        child: *mut GtkWidget,
        expand: c_int,
        fill: c_int,
        padding: c_uint,
    );
    fn gtk_label_new(text: *const c_char) -> *mut GtkWidget;
    fn gtk_label_set_text(label: *mut GtkLabel, text: *const c_char);
    fn gtk_label_set_xalign(label: *mut GtkLabel, xalign: f32);
    fn gtk_label_set_line_wrap(label: *mut GtkLabel, wrap: c_int);
    fn gtk_button_new_with_label(label: *const c_char) -> *mut GtkWidget;
    fn gtk_toggle_button_new_with_label(label: *const c_char) -> *mut GtkWidget;
    fn gtk_toggle_button_set_active(toggle_button: *mut GtkToggleButton, is_active: c_int);
    fn gtk_widget_set_sensitive(widget: *mut GtkWidget, sensitive: c_int);
    fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> c_int;
    fn gtk_widget_set_can_focus(widget: *mut GtkWidget, can_focus: c_int);
    fn gtk_widget_grab_focus(widget: *mut GtkWidget);
    fn gtk_widget_get_accessible(widget: *mut GtkWidget) -> *mut AtkObject;
    fn gtk_widget_show_all(widget: *mut GtkWidget);
    fn gtk_widget_destroy(widget: *mut GtkWidget);
    fn gtk_widget_add_events(widget: *mut GtkWidget, events: c_int);
    fn gtk_widget_set_size_request(widget: *mut GtkWidget, width: c_int, height: c_int);
    fn gtk_widget_set_margin_start(widget: *mut GtkWidget, margin: c_int);
    fn gtk_widget_set_margin_end(widget: *mut GtkWidget, margin: c_int);
    fn gtk_widget_set_margin_top(widget: *mut GtkWidget, margin: c_int);
    fn gtk_widget_set_margin_bottom(widget: *mut GtkWidget, margin: c_int);
    fn gtk_widget_set_halign(widget: *mut GtkWidget, align: c_int);
    fn gtk_widget_queue_draw(widget: *mut GtkWidget);
    fn gtk_scrolled_window_new(
        hadjustment: *mut c_void,
        vadjustment: *mut c_void,
    ) -> *mut GtkWidget;
    fn gtk_scrolled_window_set_policy(
        scrolled: *mut GtkScrolledWindow,
        hpolicy: c_int,
        vpolicy: c_int,
    );
    fn gtk_scrolled_window_get_vadjustment(scrolled: *mut GtkScrolledWindow) -> *mut GtkAdjustment;
    fn gtk_adjustment_set_value(adjustment: *mut GtkAdjustment, value: c_double);
    fn gtk_list_box_new() -> *mut GtkWidget;
    fn gtk_list_box_set_selection_mode(list_box: *mut GtkListBox, mode: c_int);
    fn gtk_list_box_set_activate_on_single_click(list_box: *mut GtkListBox, single: c_int);
    fn gtk_list_box_insert(list_box: *mut GtkListBox, child: *mut GtkWidget, position: c_int);
    fn gtk_list_box_select_row(list_box: *mut GtkListBox, row: *mut GtkListBoxRow);
    fn gtk_list_box_get_selected_row(list_box: *mut GtkListBox) -> *mut GtkListBoxRow;
    fn gtk_list_box_get_row_at_index(list_box: *mut GtkListBox, index: c_int)
        -> *mut GtkListBoxRow;
    fn gtk_list_box_row_new() -> *mut GtkWidget;
    fn gtk_list_box_row_set_selectable(row: *mut GtkListBoxRow, selectable: c_int);
    fn gtk_list_box_row_get_index(row: *mut GtkListBoxRow) -> c_int;
    fn gtk_list_box_row_set_activatable(row: *mut GtkListBoxRow, activatable: c_int);
}

#[link(name = "libgdk-3.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn gdk_display_get_default() -> *mut GdkDisplay;
    fn gdk_display_flush(display: *mut GdkDisplay) -> c_int;
    fn gdk_display_sync(display: *mut GdkDisplay);
    fn gdk_window_process_all_updates();
}

#[link(name = "libatk-1.0.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn atk_object_set_name(object: *mut AtkObject, name: *const c_char);
    fn atk_object_set_role(object: *mut AtkObject, role: c_int);
    fn atk_object_set_description(object: *mut AtkObject, description: *const c_char);
}

#[link(name = "libgobject-2.0.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn g_signal_connect_data(
        instance: Gpointer,
        detailed_signal: *const c_char,
        c_handler: GCallback,
        data: Gpointer,
        destroy_data: *const c_void,
        connect_flags: c_uint,
    ) -> c_ulong;
}

#[link(name = "libglib-2.0.so.0", kind = "dylib", modifiers = "+verbatim")]
extern "C" {
    fn g_main_context_default() -> Gpointer;
    fn g_main_context_invoke_full(
        context: Gpointer,
        priority: c_int,
        function: Option<unsafe extern "C" fn(Gpointer) -> c_int>,
        data: Gpointer,
        notify: Option<unsafe extern "C" fn(Gpointer)>,
    );
    fn g_list_free(list: *mut GList);
}

fn c_string(text: &str) -> CString {
    CString::new(text.replace('\0', "\\u{0000}")).expect("no interior NUL after escaping")
}

unsafe fn set_accessible_name(widget: *mut GtkWidget, name: &str) {
    let accessible = gtk_widget_get_accessible(widget);
    if !accessible.is_null() {
        let name = c_string(name);
        atk_object_set_name(accessible, name.as_ptr());
    }
}

unsafe fn set_accessible_role(widget: *mut GtkWidget, role: c_int) {
    let accessible = gtk_widget_get_accessible(widget);
    if !accessible.is_null() {
        atk_object_set_role(accessible, role);
    }
}

unsafe fn set_accessible_description(widget: *mut GtkWidget, description: &str) {
    let accessible = gtk_widget_get_accessible(widget);
    if !accessible.is_null() {
        let description = c_string(description);
        atk_object_set_description(accessible, description.as_ptr());
    }
}

unsafe fn connect_signal(widget: *mut GtkWidget, signal: &str, handler: GCallback, data: Gpointer) {
    let signal = c_string(signal);
    g_signal_connect_data(
        widget as Gpointer,
        signal.as_ptr(),
        handler,
        data,
        std::ptr::null(),
        0,
    );
}

type Job = Box<dyn FnOnce() + Send + 'static>;

unsafe extern "C" fn run_job(data: Gpointer) -> c_int {
    let job = Box::from_raw(data as *mut Job);
    job();
    0
}

fn invoke_on_main<F: FnOnce() + Send + 'static>(job: F) {
    let boxed: Job = Box::new(job);
    let pointer = Box::into_raw(Box::new(boxed)) as Gpointer;
    unsafe {
        g_main_context_invoke_full(
            g_main_context_default(),
            G_PRIORITY_HIGH,
            Some(run_job),
            pointer,
            None,
        );
    }
}

/// Ask the GTK main loop to terminate. Safe to call from any thread.
pub fn quit_main_loop() {
    invoke_on_main(|| unsafe {
        gtk_main_quit();
    });
}

pub struct UiApply {
    pub focus: String,
}

struct Ui {
    window: *mut GtkWidget,
    /// Focusable page-body container. Protocol focus "body" is a real GTK
    /// focus on this container (AT-SPI role filler), never a fake button.
    root: *mut GtkWidget,
    heading: *mut GtkWidget,
    status: *mut GtkWidget,
    nav: *mut GtkWidget,
    actions: *mut GtkWidget,
    main: *mut GtkWidget,
    scrolled: *mut GtkWidget,
    list: *mut GtkWidget,
    btn_a: *mut GtkWidget,
    btn_b: *mut GtkWidget,
    btn_events: *mut GtkWidget,
    btn_older: *mut GtkWidget,
    btn_handoff: *mut GtkWidget,
    btn_disable: *mut GtkWidget,
    btn_restore: *mut GtkWidget,
    btn_quit: *mut GtkWidget,
    on_action: Box<dyn Fn(Action) + Send + Sync>,
    updating: bool,
    row_ids: Vec<u64>,
    selected_by_channel: HashMap<String, u64>,
    current_channel: String,
}

impl Ui {
    fn focus_widget(&self, name: &str) -> Option<*mut GtkWidget> {
        let pointer = match name {
            FOCUS_BODY => self.root,
            NAME_CHANNEL_A => self.btn_a,
            NAME_CHANNEL_B => self.btn_b,
            NAME_EVENTS => self.btn_events,
            NAME_OLDER => self.btn_older,
            NAME_MESSAGES => self.list,
            NAME_HANDOFF => self.btn_handoff,
            NAME_DISABLE => self.btn_disable,
            NAME_RESTORE => self.btn_restore,
            NAME_QUIT => self.btn_quit,
            _ => return None,
        };
        Some(pointer)
    }

    fn focus_name(&self, widget: *mut GtkWidget) -> Option<&'static str> {
        for (name, candidate) in [
            (FOCUS_BODY, self.root),
            (NAME_CHANNEL_A, self.btn_a),
            (NAME_CHANNEL_B, self.btn_b),
            (NAME_EVENTS, self.btn_events),
            (NAME_OLDER, self.btn_older),
            (NAME_MESSAGES, self.list),
            (NAME_HANDOFF, self.btn_handoff),
            (NAME_DISABLE, self.btn_disable),
            (NAME_RESTORE, self.btn_restore),
            (NAME_QUIT, self.btn_quit),
        ] {
            if candidate == widget {
                return Some(name);
            }
        }
        None
    }

    /// Explicit focus traversal in browser-first order, skipping disabled
    /// controls. Used for Tab / Shift-Tab so keyboard traversal remains
    /// usable while focus rests on the focusable body container.
    unsafe fn tab_focus(&mut self, backward: bool) -> bool {
        let order = [
            self.btn_a,
            self.btn_b,
            self.btn_events,
            self.list,
            self.btn_older,
            self.btn_handoff,
            self.btn_disable,
            self.btn_restore,
            self.btn_quit,
        ];
        let current = gtk_window_get_focus(self.window as *mut GtkWindow);
        let current_index = order.iter().position(|widget| *widget == current);
        let n = order.len() as isize;
        let mut index = match (current_index, backward) {
            (Some(index), false) => (index as isize + 1) % n,
            (Some(index), true) => (index as isize - 1 + n) % n,
            (None, false) => 0,
            (None, true) => n - 1,
        };
        for _ in 0..order.len() {
            let candidate = order[index as usize];
            if gtk_widget_get_sensitive(candidate) != 0 {
                gtk_widget_grab_focus(candidate);
                return true;
            }
            index = if backward {
                (index - 1 + n) % n
            } else {
                (index + 1) % n
            };
        }
        false
    }

    unsafe fn apply(&mut self, model: &UiModel) -> UiApply {
        self.updating = true;

        let heading = c_string(model.heading);
        gtk_label_set_text(self.heading as *mut GtkLabel, heading.as_ptr());
        let status = c_string(&model.status);
        gtk_label_set_text(self.status as *mut GtkLabel, status.as_ptr());
        set_accessible_name(self.status, &model.status);
        // ATK/AT-SPI has no GTK3 setter for aria-live/atomic; keep the
        // role=status semantics and carry the declared metadata on the
        // accessible description so assistive tooling can inspect it honestly.
        set_accessible_description(
            self.status,
            "aria-live=polite; aria-atomic=true; role=status",
        );

        let active = !model.handed_off && !model.disabled;
        // Channel buttons are real GtkToggleButtons so AT-SPI exposes a
        // toggle-button role with CHECKABLE/CHECKED state matching
        // aria-pressed in the browser.
        gtk_toggle_button_set_active(
            self.btn_a as *mut GtkToggleButton,
            (model.active.as_deref() == Some("a")) as c_int,
        );
        gtk_toggle_button_set_active(
            self.btn_b as *mut GtkToggleButton,
            (model.active.as_deref() == Some("b")) as c_int,
        );
        gtk_widget_set_sensitive(self.btn_a, (active && !model.busy) as c_int);
        gtk_widget_set_sensitive(self.btn_b, (active && !model.busy) as c_int);
        gtk_widget_set_sensitive(
            self.btn_events,
            (active && !model.busy && model.loaded) as c_int,
        );
        gtk_widget_set_sensitive(
            self.btn_older,
            (active && !model.busy && model.loaded && model.next.is_some()) as c_int,
        );
        gtk_widget_set_sensitive(self.btn_handoff, active as c_int);
        gtk_widget_set_sensitive(self.btn_disable, (!model.disabled) as c_int);
        gtk_widget_set_sensitive(self.btn_restore, model.handed_off as c_int);

        // Rebuild the list rows. Selection is remembered per channel by id.
        self.row_ids.clear();
        let children = gtk_container_get_children(self.list as *mut GtkContainer);
        let mut cursor = children;
        while !cursor.is_null() {
            let child = (*cursor).data as *mut GtkWidget;
            if !child.is_null() {
                gtk_widget_destroy(child);
            }
            cursor = (*cursor).next;
        }
        if !children.is_null() {
            g_list_free(children);
        }

        self.current_channel = model.active.clone().unwrap_or_default();
        if model.handed_off || model.disabled {
            self.selected_by_channel.clear();
        }
        let channel = self.current_channel.clone();
        self.selected_by_channel.remove(""); // never retain a key for no channel

        let desired_selection = self.selected_by_channel.get(&channel).copied();
        let mut ids_in_view: Vec<u64> = Vec::new();

        if !model.handed_off && !model.disabled {
            for row in &model.rows {
                let author = intent_pilot_view::inert(&row.author);
                let text = intent_pilot_view::inert(&row.text);
                // Match the browser list item text: "author: text". The id and
                // revision stay in the row description, not the accessible text.
                let accessible_text = format!("{author}: {text}");
                let row_widget = gtk_list_box_row_new();
                gtk_list_box_row_set_selectable(row_widget as *mut GtkListBoxRow, 1);
                gtk_list_box_row_set_activatable(row_widget as *mut GtkListBoxRow, 1);
                gtk_widget_set_size_request(row_widget, -1, ROW_HEIGHT);
                // Like the browser's AX listitem, the row itself has no name;
                // its child label supplies the content text once.
                set_accessible_name(row_widget, "");
                set_accessible_description(
                    row_widget,
                    &format!("message {} revision {}", row.id, row.revision),
                );

                let label = gtk_label_new(c_string(&accessible_text).as_ptr());
                gtk_label_set_xalign(label as *mut GtkLabel, 0.0);
                set_accessible_name(label, &accessible_text);
                gtk_container_add(row_widget as *mut GtkContainer, label);
                gtk_widget_show_all(row_widget);
                gtk_list_box_insert(self.list as *mut GtkListBox, row_widget, -1);
                self.row_ids.push(row.id);
                ids_in_view.push(row.id);
            }

            // Select the remembered row; if it disappeared (delete event or
            // channel switch), fall back to the scroll anchor, then the first
            // visible row.
            let target = desired_selection
                .filter(|id| ids_in_view.contains(id))
                .or_else(|| model.anchor.filter(|id| ids_in_view.contains(id)))
                .or_else(|| ids_in_view.first().copied());
            if let Some(id) = target {
                if let Some(index) = ids_in_view.iter().position(|candidate| *candidate == id) {
                    let row =
                        gtk_list_box_get_row_at_index(self.list as *mut GtkListBox, index as c_int);
                    if !row.is_null() {
                        gtk_list_box_select_row(self.list as *mut GtkListBox, row);
                    }
                }
                if !channel.is_empty() {
                    self.selected_by_channel.insert(channel.clone(), id);
                }
            }
        }

        // Keep the scroll anchor row at the top of the viewport when possible.
        let adjustment =
            gtk_scrolled_window_get_vadjustment(self.scrolled as *mut GtkScrolledWindow);
        if !adjustment.is_null() {
            let value = (model.scroll_top as c_double) * (ROW_HEIGHT as c_double);
            gtk_adjustment_set_value(adjustment, value);
        }

        // Move focus to the requested control. "body" means the browser-like
        // no-control-focused state: clear button focus and really focus the
        // body container. Other requests fall back to an enabled safe shell
        // control when the requested control is disabled.
        let mut chosen_focus: Option<&'static str> = None;
        if model.desired_focus == FOCUS_BODY {
            gtk_widget_grab_focus(self.root);
            chosen_focus = Some(FOCUS_BODY);
        } else {
            for candidate in [
                model.desired_focus.as_str(),
                NAME_RESTORE,
                NAME_HANDOFF,
                NAME_CHANNEL_A,
                NAME_QUIT,
            ] {
                if let Some(widget) = self.focus_widget(candidate) {
                    if gtk_widget_get_sensitive(widget) != 0 {
                        gtk_widget_grab_focus(widget);
                        chosen_focus = self.focus_name(widget);
                        break;
                    }
                }
            }
        }
        if chosen_focus == Some(FOCUS_BODY) {
            gtk_window_set_focus(self.window as *mut GtkWindow, self.root);
        }
        // Report the widget GTK actually considers focused when available;
        // apart from disabled controls this matches the grabbed widget.
        let mut focus_name = chosen_focus.unwrap_or(FOCUS_BODY).to_owned();
        let actual = gtk_window_get_focus(self.window as *mut GtkWindow);
        if !actual.is_null() {
            if let Some(name) = self.focus_name(actual) {
                focus_name = name.to_owned();
            }
        }

        gtk_widget_queue_draw(self.window);
        gdk_window_process_all_updates();
        let display = gdk_display_get_default();
        if !display.is_null() {
            gdk_display_flush(display);
            gdk_display_sync(display);
        }

        self.updating = false;
        UiApply { focus: focus_name }
    }
}

fn lookup_widget(ui: *mut Ui, widget: *mut GtkWidget) -> Option<Action> {
    unsafe {
        let ui = &*ui;
        if widget == ui.btn_a {
            Some(Action::A)
        } else if widget == ui.btn_b {
            Some(Action::B)
        } else if widget == ui.btn_events {
            Some(Action::Events)
        } else if widget == ui.btn_older {
            Some(Action::Older)
        } else if widget == ui.btn_handoff {
            Some(Action::Handoff)
        } else if widget == ui.btn_disable {
            Some(Action::Disable)
        } else if widget == ui.btn_restore {
            Some(Action::Restore)
        } else if widget == ui.btn_quit {
            Some(Action::Quit)
        } else {
            None
        }
    }
}

unsafe extern "C" fn on_button_clicked(widget: *mut GtkWidget, data: Gpointer) {
    let ui = data as *mut Ui;
    if let Some(action) = lookup_widget(ui, widget) {
        ((*ui).on_action)(action);
    }
}

unsafe extern "C" fn on_toggle_toggled(widget: *mut GtkWidget, data: Gpointer) {
    let ui = data as *mut Ui;
    if (*ui).updating {
        return;
    }
    if let Some(action) = lookup_widget(ui, widget) {
        ((*ui).on_action)(action);
    }
}

unsafe extern "C" fn on_row_selected(_list: *mut GtkWidget, row: *mut GtkWidget, data: Gpointer) {
    let ui = &mut *(data as *mut Ui);
    if ui.updating || row.is_null() {
        return;
    }
    let index = gtk_list_box_row_get_index(row as *mut GtkListBoxRow);
    if index >= 0 {
        if let Some(id) = ui.row_ids.get(index as usize).copied() {
            if !ui.current_channel.is_empty() {
                ui.selected_by_channel
                    .insert(ui.current_channel.clone(), id);
            }
        }
    }
}

unsafe extern "C" fn on_key_press(
    _widget: *mut GtkWidget,
    event: *mut c_void,
    data: Gpointer,
) -> c_int {
    let event = &*(event as *const GdkEventKey);
    // Ignore Control, Mod1 (Alt) and Super chords; Shift is allowed.
    if event.state & ((1 << 2) | (1 << 3) | (1 << 6)) != 0 {
        return 0;
    }
    let ui = data as *mut Ui;
    if matches!(event.keyval, 0xff09 | 0xfe20) {
        let backward = event.keyval == 0xfe20 || (event.state & 1) != 0;
        if (*ui).updating {
            return 0;
        }
        return ((*ui).tab_focus(backward)) as c_int;
    }
    let action = match event.keyval {
        0x61 | 0x41 => Some(Action::A),
        0x62 | 0x42 => Some(Action::B),
        0x6f | 0x4f => Some(Action::Older),
        0x65 | 0x45 => Some(Action::Events),
        0x68 | 0x48 => Some(Action::Handoff),
        0x64 | 0x44 => Some(Action::Disable),
        0x72 | 0x52 => Some(Action::Restore),
        0x71 | 0x51 => Some(Action::Quit),
        _ => None,
    };
    if let Some(action) = action {
        ((*ui).on_action)(action);
        1
    } else {
        0
    }
}

unsafe extern "C" fn on_delete_event(
    _widget: *mut GtkWidget,
    _event: *mut c_void,
    data: Gpointer,
) -> c_int {
    let ui = &*(data as *mut Ui);
    // Closing the window is a safe handoff/quit through the same controller
    // path, never a direct request or a forwarded keystroke.
    (ui.on_action)(Action::Quit);
    1
}

unsafe extern "C" fn on_destroy(_widget: *mut GtkWidget, _data: Gpointer) {
    gtk_main_quit();
}

unsafe fn make_label(text: &str, name: Option<&str>) -> *mut GtkWidget {
    let label = gtk_label_new(c_string(text).as_ptr());
    gtk_label_set_xalign(label as *mut GtkLabel, 0.0);
    gtk_label_set_line_wrap(label as *mut GtkLabel, 1);
    if let Some(name) = name {
        set_accessible_name(label, name);
    }
    label
}

unsafe fn make_button(text: &str, name: &str) -> *mut GtkWidget {
    let button = gtk_button_new_with_label(c_string(text).as_ptr());
    set_accessible_name(button, name);
    gtk_widget_set_can_focus(button, 1);
    button
}

unsafe fn make_toggle_button(text: &str, name: &str) -> *mut GtkWidget {
    let button = gtk_toggle_button_new_with_label(c_string(text).as_ptr());
    set_accessible_name(button, name);
    gtk_widget_set_can_focus(button, 1);
    button
}

pub struct GtkUi {
    ui: *mut Ui,
}

// The pointer is only dereferenced inside callbacks on the GTK main thread.
unsafe impl Send for GtkUi {}
unsafe impl Sync for GtkUi {}

impl GtkUi {
    /// Build and show the native window. Must be called before `run` on the
    /// main thread. No stdout output is produced.
    pub fn new(
        on_action: Box<dyn Fn(Action) + Send + Sync + 'static>,
        initial: &UiModel,
    ) -> Result<Self, String> {
        unsafe {
            let mut argc: c_int = 0;
            let mut argv: *mut *mut c_char = std::ptr::null_mut();
            gtk_init(&mut argc, &mut argv as *mut *mut *mut c_char);
            if gdk_display_get_default().is_null() {
                return Err("GTK could not open a display (is DISPLAY set?)".into());
            }

            let window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
            if window.is_null() {
                return Err("GTK failed to create a window".into());
            }
            gtk_window_set_title(window as *mut GtkWindow, c_string(WINDOW_TITLE).as_ptr());
            gtk_window_set_default_size(window as *mut GtkWindow, 560, 440);
            gtk_window_set_wmclass(
                window as *mut GtkWindow,
                c_string("w6-view").as_ptr(),
                c_string("OzmaW6View").as_ptr(),
            );
            set_accessible_name(window, WINDOW_TITLE);

            let root = gtk_box_new(GTK_ORIENTATION_VERTICAL, 8);
            gtk_widget_set_can_focus(root, 1);
            gtk_widget_set_margin_start(root, 12);
            gtk_widget_set_margin_end(root, 12);
            gtk_widget_set_margin_top(root, 12);
            gtk_widget_set_margin_bottom(root, 12);
            gtk_container_add(window as *mut GtkContainer, root);

            let heading = make_label(NAME_HEADING, Some(NAME_HEADING));
            set_accessible_role(heading, 81); // ATK_ROLE_HEADING, matching <h1>
            gtk_box_pack_start(root as *mut GtkBox, heading, 0, 0, 0);

            let status = make_label(&initial.status, Some(&initial.status));
            // ATK_ROLE_STATUSBAR (53) is the ATK role paired with ARIA
            // role=status. Live/atomic metadata has no GTK3 ATK setter and is
            // recorded on the accessible description instead of faked.
            set_accessible_role(status, 53);
            set_accessible_description(status, "aria-live=polite; aria-atomic=true; role=status");
            gtk_box_pack_start(root as *mut GtkBox, status, 0, 0, 0);

            // Browser control order: Channel a, Channel b, Apply events.
            let nav = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
            set_accessible_name(nav, NAME_NAV);
            gtk_widget_set_margin_top(nav, 4);

            let btn_a = make_toggle_button(NAME_CHANNEL_A, NAME_CHANNEL_A);
            let btn_b = make_toggle_button(NAME_CHANNEL_B, NAME_CHANNEL_B);
            let btn_events = make_button(NAME_EVENTS, NAME_EVENTS);
            gtk_box_pack_start(nav as *mut GtkBox, btn_a, 0, 0, 0);
            gtk_box_pack_start(nav as *mut GtkBox, btn_b, 0, 0, 0);
            gtk_box_pack_start(nav as *mut GtkBox, btn_events, 0, 0, 0);
            gtk_box_pack_start(root as *mut GtkBox, nav, 0, 0, 0);

            // Browser main area: Messages list then Load older.
            let main = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
            set_accessible_name(main, NAME_MAIN);
            gtk_widget_set_margin_top(main, 4);

            let scrolled = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
            gtk_scrolled_window_set_policy(
                scrolled as *mut GtkScrolledWindow,
                GTK_POLICY_AUTOMATIC,
                GTK_POLICY_AUTOMATIC,
            );
            gtk_widget_set_size_request(scrolled, -1, ROW_HEIGHT * 2);
            let list = gtk_list_box_new();
            gtk_list_box_set_selection_mode(list as *mut GtkListBox, GTK_SELECTION_SINGLE);
            gtk_list_box_set_activate_on_single_click(list as *mut GtkListBox, 1);
            gtk_widget_set_can_focus(list, 1);
            set_accessible_name(list, NAME_MESSAGES);
            set_accessible_role(list, 30); // ATK_ROLE_LIST, matching index.html <ul>
            gtk_container_add(scrolled as *mut GtkContainer, list);
            gtk_box_pack_start(main as *mut GtkBox, scrolled, 1, 1, 0);

            let btn_older = make_button(NAME_OLDER, NAME_OLDER);
            gtk_widget_set_halign(btn_older, 1); // GTK_ALIGN_START
            gtk_box_pack_start(main as *mut GtkBox, btn_older, 0, 0, 0);
            gtk_box_pack_start(root as *mut GtkBox, main, 1, 1, 0);

            // Additional native shell actions live in their own separate
            // group after the browser-ordered controls.
            let actions = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
            set_accessible_name(actions, "Native view actions");
            gtk_widget_set_margin_top(actions, 4);
            let btn_handoff = make_button(NAME_HANDOFF, NAME_HANDOFF);
            let btn_disable = make_button(NAME_DISABLE, NAME_DISABLE);
            let btn_restore = make_button(NAME_RESTORE, NAME_RESTORE);
            let btn_quit = make_button(NAME_QUIT, NAME_QUIT);
            gtk_box_pack_start(actions as *mut GtkBox, btn_handoff, 0, 0, 0);
            gtk_box_pack_start(actions as *mut GtkBox, btn_disable, 0, 0, 0);
            gtk_box_pack_start(actions as *mut GtkBox, btn_restore, 0, 0, 0);
            gtk_box_pack_start(actions as *mut GtkBox, btn_quit, 0, 0, 0);
            gtk_box_pack_start(root as *mut GtkBox, actions, 0, 0, 0);

            let boxed = Box::new(Ui {
                window,
                root,
                heading,
                status,
                nav,
                actions,
                main,
                scrolled,
                list,
                btn_a,
                btn_b,
                btn_events,
                btn_older,
                btn_handoff,
                btn_disable,
                btn_restore,
                btn_quit,
                on_action,
                updating: false,
                row_ids: Vec::new(),
                selected_by_channel: HashMap::new(),
                current_channel: String::new(),
            });
            let ui = Box::into_raw(boxed);
            let data = ui as Gpointer;

            // Channel buttons are toggles: use their toggled signal. All other
            // buttons are push buttons with the ordinary clicked signal.
            for toggle in [btn_a, btn_b] {
                connect_signal(
                    toggle,
                    "toggled",
                    on_toggle_toggled as *const () as GCallback,
                    data,
                );
            }
            for button in [
                btn_events,
                btn_older,
                btn_handoff,
                btn_disable,
                btn_restore,
                btn_quit,
            ] {
                connect_signal(
                    button,
                    "clicked",
                    on_button_clicked as *const () as GCallback,
                    data,
                );
            }
            connect_signal(
                list,
                "row-selected",
                on_row_selected as *const () as GCallback,
                data,
            );
            gtk_widget_add_events(window, GDK_KEY_PRESS_MASK);
            connect_signal(
                window,
                "key-press-event",
                on_key_press as *const () as GCallback,
                data,
            );
            connect_signal(
                window,
                "delete-event",
                on_delete_event as *const () as GCallback,
                data,
            );
            connect_signal(
                window,
                "destroy",
                on_destroy as *const () as GCallback,
                data,
            );

            let _ = (*ui).apply(initial);

            gtk_widget_show_all(window);
            gtk_window_present(window as *mut GtkWindow);
            gdk_window_process_all_updates();
            let display = gdk_display_get_default();
            if !display.is_null() {
                gdk_display_flush(display);
                gdk_display_sync(display);
            }
            Ok(Self { ui })
        }
    }

    pub fn raw_addr(&self) -> usize {
        self.ui as usize
    }

    /// Run the GTK main loop until quit. Must be called on the main thread.
    pub fn run(&self) {
        unsafe {
            gtk_main();
        }
    }
}

/// Apply one model on the GTK main thread and wait for widget/focus update.
/// Called by the controller while holding its publish lock so a preempting
/// disable/handoff cannot publish stale content.
pub fn apply_from_thread(ui_addr: usize, model: UiModel, fallback_focus: String) -> UiApply {
    let (sender, receiver) = mpsc::sync_channel::<UiApply>(1);
    let addr = ui_addr;
    invoke_on_main(move || {
        let result = unsafe { (*(addr as *mut Ui)).apply(&model) };
        let _ = sender.send(result);
    });
    match receiver.recv_timeout(Duration::from_secs(10)) {
        Ok(result) => result,
        Err(_) => UiApply {
            focus: fallback_focus,
        },
    }
}

/// Apply an initial model directly on the main thread (used before gtk_main).
pub fn apply_on_main_thread(ui_addr: usize, model: &UiModel) -> UiApply {
    unsafe { (*(ui_addr as *mut Ui)).apply(model) }
}
