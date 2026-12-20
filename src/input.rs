//! Single-line text input for GPUI 0.3.
//!
//! Adapted from the official GPUI `examples/input.rs` (Apache-2.0, Zed Industries),
//! trimmed to a compact single-line field with IME, selection and clipboard support.

use std::ops::Range;
use std::time::Duration;

use gpui::{
    App, Bounds, ClickEvent, ClipboardItem, Context, CursorStyle, Div, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, GlobalElementId,
    KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad,
    Pixels, Point, ShapedLine, SharedString, Stateful, Style, TextRun, UTF16Selection,
    UnderlineStyle, Window, actions, anchored, deferred, div, fill, point, prelude::*, px,
    relative, rgb, rgba, size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::theme;

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        Paste,
        Cut,
        Copy,
        CloseMenu,
    ]
);

const BLINK_INTERVAL_MS: u64 = 530;
const BLINK_ACTIVE_TICK_MS: u64 = 50;
const BLINK_IDLE_POLL_MS: u64 = 180;

fn sanitize_pasted_text(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

/// Pure caret-blink state machine: toggles visibility every
/// `BLINK_INTERVAL_MS` while active and restarts the phase whenever the
/// input's epoch changes (typing, caret move, click).
#[derive(Default)]
struct BlinkClock {
    elapsed_ms: u64,
    last_epoch: u64,
    was_active: bool,
}

impl BlinkClock {
    /// Returns `Some(new_visible)` when visibility should flip.
    fn tick(&mut self, active: bool, epoch: u64, visible: bool, tick_ms: u64) -> Option<bool> {
        if !active {
            self.elapsed_ms = 0;
            self.last_epoch = epoch;
            self.was_active = false;
            return (!visible).then_some(true);
        }
        if !self.was_active {
            self.was_active = true;
            self.elapsed_ms = 0;
            self.last_epoch = epoch;
            return (!visible).then_some(true);
        }
        if epoch != self.last_epoch {
            self.last_epoch = epoch;
            self.elapsed_ms = 0;
            return (!visible).then_some(true);
        }
        self.elapsed_ms += tick_ms;
        if self.elapsed_ms >= BLINK_INTERVAL_MS {
            self.elapsed_ms = 0;
            return Some(!visible);
        }
        None
    }
}

pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("backspace", Backspace, None),
        KeyBinding::new("delete", Delete, None),
        KeyBinding::new("left", Left, None),
        KeyBinding::new("right", Right, None),
        KeyBinding::new("shift-left", SelectLeft, None),
        KeyBinding::new("shift-right", SelectRight, None),
        // `ctrl-*` is the standard chord on Windows/Linux; `cmd-*` keeps macOS shortcuts.
        KeyBinding::new("ctrl-a", SelectAll, None),
        KeyBinding::new("cmd-a", SelectAll, None),
        KeyBinding::new("ctrl-v", Paste, None),
        KeyBinding::new("cmd-v", Paste, None),
        KeyBinding::new("ctrl-c", Copy, None),
        KeyBinding::new("cmd-c", Copy, None),
        KeyBinding::new("ctrl-x", Cut, None),
        KeyBinding::new("cmd-x", Cut, None),
        KeyBinding::new("escape", CloseMenu, None),
        KeyBinding::new("home", Home, None),
        KeyBinding::new("end", End, None),
    ]
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    /// Render every character as a bullet while editing the real content.
    mask: bool,
    /// Window position of the open right-click context menu, if any.
    context_menu: Option<Point<Pixels>>,
    /// Whether the caret is allowed to blink (input focused and window active).
    cursor_blink_active: bool,
    /// Current caret visibility phase.
    cursor_blink_visible: bool,
    /// Bumped on any caret/typing activity to restart the blink phase.
    blink_epoch: u64,
}

impl TextInput {
    pub fn new(
        placeholder: impl Into<SharedString>,
        initial: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = Self {
            focus_handle: cx.focus_handle(),
            content: initial.into(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            mask: false,
            context_menu: None,
            cursor_blink_active: false,
            cursor_blink_visible: true,
            blink_epoch: 0,
        };

        cx.spawn(async move |this, cx| {
            let mut clock = BlinkClock::default();
            loop {
                let active_now = match this.update(cx, |input, _| input.cursor_blink_active) {
                    Ok(active) => active,
                    Err(_) => break,
                };
                let tick_ms = if active_now {
                    BLINK_ACTIVE_TICK_MS
                } else {
                    BLINK_IDLE_POLL_MS
                };
                cx.background_executor()
                    .timer(Duration::from_millis(tick_ms))
                    .await;
                let updated = this.update(cx, |input, cx| {
                    let effective_tick = if active_now { tick_ms } else { 0 };
                    if let Some(next_visible) = clock.tick(
                        input.cursor_blink_active,
                        input.blink_epoch,
                        input.cursor_blink_visible,
                        effective_tick,
                    ) {
                        if input.cursor_blink_visible != next_visible {
                            input.cursor_blink_visible = next_visible;
                            cx.notify();
                        }
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        input
    }

    fn reset_blink(&mut self) {
        self.cursor_blink_visible = true;
        self.blink_epoch = self.blink_epoch.wrapping_add(1);
    }

    pub fn new_secret(
        placeholder: impl Into<SharedString>,
        initial: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = Self::new(placeholder, initial, cx);
        input.mask = true;
        input
    }

    fn display_text(&self) -> SharedString {
        if self.mask && !self.content.is_empty() {
            "•".repeat(self.content.chars().count()).into()
        } else {
            self.content.clone()
        }
    }

    /// Map a byte offset in `content` to a byte offset in the rendered display string.
    fn display_byte(&self, content_byte: usize) -> usize {
        if self.mask {
            self.content[..content_byte].chars().count() * '•'.len_utf8()
        } else {
            content_byte
        }
    }

    /// Map a byte offset in the rendered display string back to `content`.
    fn content_byte(&self, display_byte: usize) -> usize {
        if self.mask {
            let chars = display_byte / '•'.len_utf8();
            self.content
                .char_indices()
                .nth(chars)
                .map(|(index, _)| index)
                .unwrap_or(self.content.len())
        } else {
            display_byte
        }
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn set_content(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.content = text.into();
        self.selected_range = self.content.len()..self.content.len();
        self.selection_reversed = false;
        self.marked_range = None;
        self.reset_blink();
        cx.notify();
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx)
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx)
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                return;
            }
            self.select_to(prev, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                return;
            }
            self.select_to(next, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        window.focus(&self.focus_handle, cx);
        self.is_selecting = true;
        window.request_virtual_keyboard();

        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), window, cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &sanitize_pasted_text(&text), window, cx);
        }
        cx.notify();
    }

    fn copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
        cx.notify();
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
        cx.notify();
    }

    fn on_right_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.is_selecting = false;
        self.reset_blink();
        self.context_menu = Some(event.position);
        cx.notify();
    }

    fn dismiss_context_menu(
        &mut self,
        _: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    fn close_context_menu(
        &mut self,
        _: &CloseMenu,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    fn context_menu_paste(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        window.focus(&self.focus_handle, cx);
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_text_in_range(None, &sanitize_pasted_text(&text), window, cx);
        }
        cx.notify();
    }

    fn context_menu_copy(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
        cx.notify();
    }

    fn context_menu_cut(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        window.focus(&self.focus_handle, cx);
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx);
        }
        cx.notify();
    }

    fn context_menu_select_all(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        window.focus(&self.focus_handle, cx);
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx);
        cx.notify();
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.reset_blink();
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }

        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        let display_index = line.closest_index_for_x(position.x - bounds.left());
        self.content_byte(display_index)
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.reset_blink();
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;

        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }

        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;

        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }

        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        self.reset_blink();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sanitized;
        let new_text = if new_text.contains(['\r', '\n']) {
            sanitized = sanitize_pasted_text(new_text);
            sanitized.as_str()
        } else {
            new_text
        };
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.selection_reversed = false;
        self.marked_range.take();
        self.reset_blink();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|selected| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + selected.start.min(inserted_length_utf16)
                        ..insertion_start_utf16 + selected.end.min(inserted_length_utf16)),
                )
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;
        self.reset_blink();

        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        if last_layout.text != self.display_text() {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        let start = self.display_byte(range.start);
        let end = self.display_byte(range.end);
        Some(Bounds::from_corners(
            point(
                bounds.left() + last_layout.x_for_index(start),
                bounds.top(),
            ),
            point(
                bounds.left() + last_layout.x_for_index(end),
                bounds.bottom(),
            ),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;

        if last_layout.text != self.display_text() {
            return None;
        }
        let display_index = last_layout.closest_index_for_x(line_point.x);
        let utf8_index = self.content_byte(display_index);
        Some(self.offset_to_utf16(utf8_index))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();
        let masked_text = input.display_text();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), rgb(theme::TEXT_DIM).into())
        } else {
            (masked_text, style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked_range) = input.marked_range.as_ref() {
            let start = input.display_byte(marked_range.start);
            let end = input.display_byte(marked_range.end);
            vec![
                TextRun {
                    len: start,
                    ..run.clone()
                },
                TextRun {
                    len: end - start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_pos = line.x_for_index(input.display_byte(cursor));
        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(bounds.left() + cursor_pos, bounds.top()),
                        size(px(1.5), bounds.bottom() - bounds.top()),
                    ),
                    rgb(theme::ACCENT),
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(
                            bounds.left()
                                + line.x_for_index(input.display_byte(selected_range.start)),
                            bounds.top(),
                        ),
                        point(
                            bounds.left()
                                + line.x_for_index(input.display_byte(selected_range.end)),
                            bounds.bottom(),
                        ),
                    ),
                    rgba(theme::INPUT_SELECTION),
                )),
                None,
            )
        };
        PrepaintState {
            line: Some(line),
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus_handle, blink_visible) = {
            let input = self.input.read(cx);
            (input.focus_handle.clone(), input.cursor_blink_visible)
        };
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection)
        }
        let line = prepaint.line.take().unwrap();
        line.paint(
            bounds.origin,
            window.line_height(),
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        )
        .unwrap();

        if focus_handle.is_focused(window)
            && window.is_window_active()
            && blink_visible
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }

        self.input.update(cx, |input, _cx| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
        });
    }
}

fn menu_item(
    id: &'static str,
    label: &'static str,
    shortcut: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let mut item = div()
        .id(id)
        .w_full()
        .h(px(28.))
        .px(px(8.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .rounded(px(5.))
        .text_size(px(12.));
    if enabled {
        item = item
            .text_color(rgb(theme::TEXT))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::HOVER)))
            .on_click(on_click);
    } else {
        item = item.text_color(rgb(theme::TEXT_DIM));
    }
    item.child(label).child(
        div()
            .text_size(px(10.))
            .text_color(rgb(theme::TEXT_DIM))
            .child(shortcut),
    )
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let blink_allowed = focused && window.is_window_active();
        let was_active = self.cursor_blink_active;
        self.cursor_blink_active = blink_allowed;
        if blink_allowed && !was_active {
            self.cursor_blink_visible = true;
            self.blink_epoch = self.blink_epoch.wrapping_add(1);
        }
        let viewport = window.viewport_size();
        let has_selection = !self.selected_range.is_empty();

        let menu_layers = self.context_menu.map(|position| {
            let backdrop = deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .w(viewport.width)
                        .h(viewport.height)
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::dismiss_context_menu))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(Self::dismiss_context_menu),
                        ),
                ),
            );
            let panel = deferred(
                anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        div()
                            .w(px(178.))
                            .p(px(4.))
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .rounded(px(8.))
                            .bg(rgb(theme::POPUP))
                            .border_1()
                            .border_color(rgb(theme::BORDER))
                            .occlude()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                            .child(menu_item(
                                "input-context-paste",
                                "粘贴",
                                "Ctrl+V",
                                true,
                                cx.listener(Self::context_menu_paste),
                            ))
                            .child(menu_item(
                                "input-context-copy",
                                "复制",
                                "Ctrl+C",
                                has_selection,
                                cx.listener(Self::context_menu_copy),
                            ))
                            .child(menu_item(
                                "input-context-cut",
                                "剪切",
                                "Ctrl+X",
                                has_selection,
                                cx.listener(Self::context_menu_cut),
                            ))
                            .child(
                                div()
                                    .h(px(1.))
                                    .mx(px(4.))
                                    .my(px(2.))
                                    .bg(rgb(theme::BORDER_SOFT)),
                            )
                            .child(menu_item(
                                "input-context-select-all",
                                "全选",
                                "Ctrl+A",
                                true,
                                cx.listener(Self::context_menu_select_all),
                            )),
                    ),
            )
            .with_priority(1);
            (backdrop, panel)
        });

        let mut root = div()
            .flex()
            .items_center()
            .key_context("TextInput")
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::close_context_menu))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .h(px(32.))
            .px(px(9.))
            .bg(rgb(theme::POPUP))
            .border_1()
            .border_color(if focused { rgb(theme::ACCENT) } else { rgb(theme::BORDER) })
            .rounded(px(6.))
            .text_size(px(13.))
            .line_height(px(18.))
            .text_color(rgb(theme::TEXT));

        if let Some((backdrop, panel)) = menu_layers {
            root = root.child(backdrop).child(panel);
        }

        root.child(
            div()
                .w_full()
                .overflow_hidden()
                .child(TextElement { input: cx.entity() }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_sanitizes_newlines() {
        assert_eq!(sanitize_pasted_text("a\r\nb\nc"), "a  b c");
        assert_eq!(sanitize_pasted_text("plain"), "plain");
    }

    #[test]
    fn blink_clock_toggles_and_resets_on_activity() {
        let mut clock = BlinkClock::default();
        let mut visible = true;
        // First tick activates without toggling.
        assert_eq!(clock.tick(true, 0, visible, 0), None);
        for _ in 0..10 {
            assert_eq!(clock.tick(true, 0, visible, 50), None);
        }
        assert_eq!(clock.tick(true, 0, visible, 50), Some(false));
        visible = false;
        for _ in 0..10 {
            assert_eq!(clock.tick(true, 0, visible, 50), None);
        }
        assert_eq!(clock.tick(true, 0, visible, 50), Some(true));
        visible = true;

        // Caret activity (new epoch) restarts the blink interval.
        for _ in 0..8 {
            assert_eq!(clock.tick(true, 0, visible, 50), None);
        }
        assert_eq!(clock.tick(true, 1, visible, 0), None);
        for _ in 0..10 {
            assert_eq!(clock.tick(true, 1, visible, 50), None);
        }
        assert_eq!(clock.tick(true, 1, visible, 50), Some(false));
    }

    #[test]
    fn blink_clock_restores_caret_when_inactive() {
        let mut clock = BlinkClock::default();
        assert_eq!(clock.tick(false, 0, false, 0), Some(true));
        assert_eq!(clock.tick(false, 0, true, 0), None);
    }

    #[test]
    fn ctrl_shortcuts_are_registered() {
        let bindings = key_bindings();
        let has_ctrl = |key: &str| {
            bindings.iter().any(|binding| {
                binding.keystrokes().first().is_some_and(|keystroke| {
                    let inner = keystroke.inner();
                    inner.key == key
                        && inner.modifiers.control
                        && !inner.modifiers.platform
                        && !inner.modifiers.alt
                        && !inner.modifiers.shift
                })
            })
        };
        assert!(has_ctrl("v"), "ctrl-v paste binding missing");
        assert!(has_ctrl("c"), "ctrl-c copy binding missing");
        assert!(has_ctrl("x"), "ctrl-x cut binding missing");
        assert!(has_ctrl("a"), "ctrl-a select-all binding missing");
        assert!(bindings.iter().any(|binding| {
            binding
                .keystrokes()
                .first()
                .is_some_and(|keystroke| keystroke.inner().key == "escape")
        }));
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
