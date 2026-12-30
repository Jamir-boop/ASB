//! The blocks of the chat pane: the Markdown of a turn, as Android `ChatMarkdown`, and a run of tool calls.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gtk::glib::markup_escape_text;
use gtk::prelude::*;
use gtk::{glib, pango};
use serde_json::Value;

use crate::logic::chat_pane::{TurnText, tool_icon, tool_text};
use crate::logic::chat_rules::{CHAT_TURN_CUT, chat_run_label};
use crate::logic::markdown::{
    Alignment, Block, CODE_FOLD_THRESHOLD, ListItem, code_fold_button_text, code_line_count, folded_code_text,
    md_blocks, md_link_target,
};
use crate::logic::py;
use crate::logic::row::{Row, RowRead};
use crate::ui::callback::{guard, when_idle};
use crate::ui::helpers::{c_text, label, open_uri, set_accessible_label, set_css_class};
use crate::ui::markdown_view::md_markup;

// shortcut: 29 monospace characters is about the Android 240 dp column cap at 13 px; measure when a font differs.
const TABLE_CELL_CHARS: i32 = 29;

/// A set that a button of a block changes. It stays when the block is built again.
type OpenKeys<K> = Rc<RefCell<HashSet<K>>>;

/// Builds the blocks of the turns.
#[derive(Debug, Default)]
pub struct BlockBuilder {
    /// The code blocks that the user opened (Android `expandedCodeBlocks`): the key of the turn and the place in it
    open_code: OpenKeys<(String, String)>,
    /// The tool runs that the user opened: the time of their first call
    open_runs: OpenKeys<Value>,
}

fn vertical(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

/// A line of the pane that shows only with a text
pub(super) fn note(parent: &gtk::Box) -> gtk::Label {
    let note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .visible(false)
        .selectable(true)
        .build();
    note.add_css_class("chat-note");
    parent.append(&note);
    note
}

pub(super) fn show_note(note: &gtk::Label, text: &str, is_error: bool) {
    note.set_text(c_text(text));
    note.set_visible(!text.is_empty());
    set_css_class(note, "chat-error", is_error);
}

/// A label of 13 px Markdown text with its links
fn md_label(text: &str, class: &str, code_background: &str) -> gtk::Label {
    md_label_of(gtk::Label::builder().xalign(0.0), text, class, code_background)
}

fn md_label_of(builder: gtk::builders::LabelBuilder, text: &str, class: &str, code_background: &str) -> gtk::Label {
    let label = builder.wrap(true).wrap_mode(pango::WrapMode::WordChar).width_chars(1).selectable(true).build();
    label.set_markup(&md_markup(text, code_background));
    label.add_css_class(class);
    // GTK opens no link itself: only an http(s) link opens.
    label.connect_activate_link(|label, uri| {
        guard((), || {
            let window = label.root().and_downcast::<gtk::Window>();
            if let Some(window) = window.filter(|_| md_link_target(Some(uri)).is_some()) {
                open_uri(&window, uri);
            }
        });
        glib::Propagation::Stop
    });
    label
}

/// A horizontal scroller that gives the child its natural width, as Android `horizontalScroll`.
fn md_scroller(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let viewport = gtk::Viewport::builder().hscroll_policy(gtk::ScrollablePolicy::Natural).child(child).build();
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&viewport)
        .build();
    // The scroller takes only horizontal scrolls, so a vertical wheel over a code block or a table scrolls the chat.
    let flags = gtk::EventControllerScrollFlags::HORIZONTAL | gtk::EventControllerScrollFlags::KINETIC;
    for controller in scroller.observe_controllers().iter::<glib::Object>().flatten() {
        if let Some(scroll) = controller.downcast_ref::<gtk::EventControllerScroll>() {
            scroll.set_flags(flags);
        }
    }
    scroller
}

fn md_list(items: &[ListItem], code_background: &str) -> gtk::Box {
    let list = vertical(2);
    for item in items {
        let line = gtk::Box::builder().margin_start(item.depth as i32 * 16).build();
        let mark = label(item.task.map_or(&item.marker, |is_done| if is_done { "☑" } else { "☐" }), Some("chat-body"));
        mark.add_css_class("chat-marker");
        mark.set_valign(gtk::Align::Start);
        mark.set_margin_end(6);
        line.append(&mark);
        let text = md_label(&item.text, "chat-body", code_background);
        text.set_hexpand(true);
        line.append(&text);
        list.append(&line);
    }
    list
}

fn md_table(
    headers: &[String],
    alignments: &[Alignment],
    rows: &[Vec<String>],
    code_background: &str,
) -> gtk::ScrolledWindow {
    let grid = gtk::Grid::new();
    let rule_count = rows.len().max(1);
    let mut line = 0;
    for (index, cells) in std::iter::once(headers).chain(rows.iter().map(Vec::as_slice)).enumerate() {
        for (column, (cell, alignment)) in cells.iter().zip(alignments).enumerate() {
            let (xalign, justify) = match alignment {
                Alignment::Start => (0.0, gtk::Justification::Left),
                Alignment::Center => (0.5, gtk::Justification::Center),
                Alignment::End => (1.0, gtk::Justification::Right),
            };
            let builder = gtk::Label::builder()
                .xalign(xalign)
                .justify(justify)
                .max_width_chars(TABLE_CELL_CHARS)
                .margin_start(6)
                .margin_end(6)
                .margin_top(4)
                .margin_bottom(4);
            let cell = md_label_of(builder, cell, "chat-table-cell", code_background);
            // The scroller takes the height of the table at its smallest width, so a cell that wraps there leaves an empty space below.
            cell.set_width_chars((cell.text().chars().count() as i32).min(TABLE_CELL_CHARS));
            if index == 0 {
                cell.add_css_class("chat-table-head");
            }
            grid.attach(&cell, column as i32, line, 1, 1);
        }
        line += 1;
        if index < rule_count {
            let rule = gtk::Separator::new(gtk::Orientation::Horizontal);
            if index > 0 {
                rule.add_css_class("chat-table-faint");
            }
            grid.attach(&rule, 0, line, headers.len() as i32, 1);
            line += 1;
        }
    }
    md_scroller(&grid)
}

/// Shows two lines of a tool text, with a button for the rest when there is more.
fn fold_tool_text(row: &gtk::Box, detail: &gtk::Label) {
    let show = |detail: &gtk::Label, is_expanded: bool| {
        detail.set_lines(if is_expanded { -1 } else { 2 });
        detail.set_ellipsize(if is_expanded { pango::EllipsizeMode::None } else { pango::EllipsizeMode::End });
    };
    show(detail, false);
    let arrow = gtk::ToggleButton::builder()
        .icon_name("pan-down-symbolic")
        .valign(gtk::Align::Start)
        .visible(false)
        .tooltip_text("Tool description, collapsed")
        .build();
    arrow.add_css_class("flat");
    row.append(&arrow);
    let weak_arrow = arrow.downgrade();
    detail.connect_map(move |detail| {
        let weak_arrow = weak_arrow.clone();
        // The text has its width only after the next layout.
        detail.add_tick_callback(move |detail, _| {
            let weak_arrow = weak_arrow.clone();
            when_idle(detail, move |detail| {
                if let Some(arrow) = weak_arrow.upgrade().filter(|arrow| !arrow.is_active()) {
                    arrow.set_visible(detail.layout().is_ellipsized());
                }
            });
            glib::ControlFlow::Break
        });
    });
    let detail = detail.clone();
    arrow.connect_toggled(move |button| {
        guard((), || {
            let is_expanded = button.is_active();
            show(&detail, is_expanded);
            button.set_icon_name(if is_expanded { "pan-up-symbolic" } else { "pan-down-symbolic" });
            let word = if is_expanded { "expanded" } else { "collapsed" };
            button.set_tooltip_text(Some(&format!("Tool description, {word}")));
        });
    });
}

/// The line of a tool call, or the count of the calls that the PC did not send
fn tool_row(item: &Row, is_stale: bool) -> gtk::Widget {
    if let Some(more) = item.get("more").filter(|more| py::truthy(more)) {
        let more = label(&format!("and {} more", py::str_of(more)), Some("chat-note"));
        more.add_css_class("chat-more");
        more.set_margin_start(20);
        return more.upcast();
    }
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let icon = tool_icon(item.text("state"));
    row.append(&gtk::Image::builder().icon_name(icon).pixel_size(14).valign(gtk::Align::Start).build());
    let detail = gtk::Label::builder()
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .selectable(true)
        .xalign(0.0)
        .hexpand(true)
        .build();
    detail.add_css_class("chat-note");
    let escaped = |text: &str| markup_escape_text(c_text(text));
    detail.set_markup(&format!("<tt>{}</tt> {}", escaped(item.text("name")), escaped(&tool_text(item, is_stale))));
    row.append(&detail);
    fold_tool_text(&row, &detail);
    row.upcast()
}

impl BlockBuilder {
    /// One turn: its sender, its text, and the line of a cut text
    pub fn turn(&self, turn: &TurnText, code_background: &str) -> gtk::Box {
        // Yours is a band over the full width, with its insets in the CSS.
        let inset = if turn.is_mine { 0 } else { 12 };
        let block = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_start(inset)
            .margin_end(inset)
            .focusable(true)
            .build();
        set_accessible_label(&block, &turn.sender);
        let heading = label(&turn.sender, Some("chat-note"));
        heading.add_css_class("chat-sender");
        heading.set_ellipsize(pango::EllipsizeMode::End);
        heading.set_margin_bottom(2);
        if turn.is_mine {
            block.add_css_class("chat-yours");
            heading.add_css_class("chat-you");
        }
        block.append(&heading);
        block.append(&self.markdown(&turn.body, &turn.key, code_background));
        if turn.is_cut {
            let cut = note(&block);
            cut.set_margin_top(4);
            show_note(&cut, CHAT_TURN_CUT, false);
        }
        block
    }

    /// The text of a turn as Markdown blocks
    fn markdown(&self, text: &str, turn_key: &str, code_background: &str) -> gtk::Box {
        let parts = vertical(8);
        for (index, block) in md_blocks(text, 0).iter().enumerate() {
            parts.append(&self.md_block(block, turn_key, &format!("/{index}"), code_background));
        }
        parts
    }

    fn md_block(&self, block: &Block, turn_key: &str, path: &str, code_background: &str) -> gtk::Widget {
        match block {
            Block::Heading { level, text } => {
                let builder = gtk::Label::builder().xalign(0.0).accessible_role(gtk::AccessibleRole::Heading);
                let heading = md_label_of(builder, text, &format!("chat-h{level}"), code_background);
                heading.update_property(&[gtk::accessible::Property::Level(*level as i32)]);
                heading.upcast()
            }
            Block::Paragraph(text) => md_label(text, "chat-body", code_background).upcast(),
            Block::Code { code, .. } => self.md_code(code, (turn_key.into(), path.into())).upcast(),
            Block::Items(items) => md_list(items, code_background).upcast(),
            Block::Quote(children) => {
                let quote = gtk::Box::default();
                let bar = gtk::Box::default();
                bar.add_css_class("chat-quote-bar");
                quote.append(&bar);
                let inner = vertical(8);
                inner.set_margin_start(8);
                inner.set_hexpand(true);
                for (index, child) in children.iter().enumerate() {
                    inner.append(&self.md_block(child, turn_key, &format!("{path}/q{index}"), code_background));
                }
                quote.append(&inner);
                quote.upcast()
            }
            Block::Rule => gtk::Separator::new(gtk::Orientation::Horizontal).upcast(),
            Block::Table { headers, alignments, rows } => md_table(headers, alignments, rows, code_background).upcast(),
        }
    }

    fn md_code(&self, code: &str, key: (String, String)) -> gtk::Box {
        let block = vertical(0);
        block.add_css_class("chat-code");
        let (lines, is_open) = (code_line_count(code), self.open_code.borrow().contains(&key));
        let text = gtk::Label::builder()
            .label(c_text(folded_code_text(code, is_open)))
            .xalign(0.0)
            .yalign(0.0)
            .selectable(true)
            .margin_start(8)
            .margin_end(8)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        text.add_css_class("chat-code-text");
        let scroller = md_scroller(&text);
        scroller.set_size_request(-1, 48);
        block.append(&scroller);
        if lines <= CODE_FOLD_THRESHOLD {
            return block;
        }
        let toggle = gtk::Button::builder()
            .label(code_fold_button_text(lines, is_open))
            .halign(gtk::Align::Start)
            .margin_start(8)
            .margin_bottom(6)
            .height_request(32)
            .build();
        toggle.add_css_class("flat");
        toggle.add_css_class("chat-code-toggle");
        let (open_code, code) = (self.open_code.clone(), code.to_owned());
        toggle.connect_clicked(move |button| {
            guard((), || {
                let is_open = change(&open_code, &key);
                text.set_label(c_text(folded_code_text(&code, is_open)));
                button.set_label(&code_fold_button_text(lines, is_open));
            });
        });
        block.append(&toggle);
        block
    }

    /// A run of tool calls. A single call has no button; in a run, the calls that did not fail show only when it is open.
    pub fn tool_run(&self, run: &[Value], inset: i32, is_stale: bool) -> gtk::Box {
        let block = vertical(2);
        block.set_margin_start(inset);
        block.set_margin_end(12);
        let items: Vec<&Row> = run.iter().filter_map(Value::as_object).collect();
        let add_rows = || -> Vec<(gtk::Widget, bool)> {
            let rows = items.iter().map(|item| {
                let (row, has_failed) = (tool_row(item, is_stale), item.text("state") == "failed");
                if has_failed {
                    row.add_css_class("chat-error");
                }
                block.append(&row);
                (row, has_failed)
            });
            rows.collect()
        };
        if matches!(&items[..], [item] if !item.truthy("more")) {
            add_rows();
            return block;
        }
        let key = items.first().and_then(|item| item.get("atMs")).cloned().unwrap_or_default();
        let is_open = self.open_runs.borrow().contains(&key);
        let toggle = gtk::ToggleButton::builder().active(is_open).height_request(48).build();
        toggle.add_css_class("flat");
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let text = label(&chat_run_label(run), Some("chat-note"));
        text.set_hexpand(true);
        text.set_wrap(true);
        head.append(&text);
        let arrow = gtk::Image::new();
        head.append(&arrow);
        toggle.set_child(Some(&head));
        block.append(&toggle);
        let rows = add_rows();
        let show = move |is_open: bool| {
            arrow.set_icon_name(Some(if is_open { "pan-up-symbolic" } else { "pan-down-symbolic" }));
            for (row, has_failed) in &rows {
                row.set_visible(is_open || *has_failed);
            }
        };
        show(is_open);
        let open_runs = self.open_runs.clone();
        toggle.connect_toggled(move |button| {
            guard((), || {
                if button.is_active() {
                    open_runs.borrow_mut().insert(key.clone());
                } else {
                    open_runs.borrow_mut().remove(&key);
                }
                show(button.is_active());
            });
        });
        block
    }
}

/// Opens or closes the key. `true` when it is open now.
fn change(open: &OpenKeys<(String, String)>, key: &(String, String)) -> bool {
    let mut open = open.borrow_mut();
    let is_open = !open.remove(key);
    if is_open {
        open.insert(key.clone());
    }
    is_open
}
