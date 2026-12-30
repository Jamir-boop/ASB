//! The Preferences window: its eight sections, narrow/wide navigation, lazy editors, and Escape handling.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gdk, glib};

use super::backup::UsageBackupEditor;
use super::connector::AIAccountsEditor;
use super::features::FeaturesEditor;
use super::machines::MachinesEditor;
use super::phone::PhoneEditor;
use super::sources::AppSourcesEditor;
use super::{Editor, EditorOwner, Preferences, call, run};
use crate::board::window::SwitchboardWindow;
use crate::ui::callback::guard;
use crate::ui::helpers::{SHORTCUT_MASK, label, remove_children, set_accessible_label, set_css_class};
use crate::ui::popover::non_autohide_choice;

/// What the Profiles editor tells the engine
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfilesReport {
    /// `None` until the editor has the profiles
    pub revision: Option<String>,
    /// The form has changes that are not saved.
    pub is_dirty: bool,
}

/// The name of the stack page of a section: its title in lowercase, with a hyphen for each space.
pub fn section_name(title: &str) -> String {
    title.to_lowercase().replace(' ', "-")
}

type MakeEditor = fn(Rc<dyn EditorOwner>, Weak<dyn Preferences>) -> Rc<dyn Editor>;

/// A section with an editor, which the first use of the section makes
struct EditorSection {
    /// The name of its page in the stack
    name: &'static str,
    page: gtk::Box,
    make: MakeEditor,
    editor: RefCell<Option<Rc<dyn Editor>>>,
}

impl EditorSection {
    fn editor(&self) -> Option<Rc<dyn Editor>> {
        self.editor.borrow().clone()
    }
}

/// The Preferences window. The board makes it on its first use, with its own two pages, and keeps it.
pub struct PreferencesWindow {
    this: Weak<Self>,
    owner: glib::WeakRef<SwitchboardWindow>,
    window: adw::Window,
    is_closed: Cell<bool>,
    pub title: adw::WindowTitle,
    pub back: gtk::Button,
    pub stack: gtk::Stack,
    pub sidebar: gtk::StackSidebar,
    pub section_list: gtk::ListBox,
    pub pages: gtk::Stack,
    pub breakpoint: adw::Breakpoint,
    sections: [EditorSection; 6],
}

impl PreferencesWindow {
    pub fn new(owner: &SwitchboardWindow, sessions: &gtk::Box, appearance: &gtk::Box) -> Rc<Self> {
        let window = adw::Window::builder()
            .title("Preferences")
            .transient_for(owner)
            .destroy_with_parent(true)
            .default_width(780)
            .default_height(560)
            .build();
        window.set_application(owner.application().as_ref());
        window.set_size_request(420, 360);
        window.add_css_class("asb-column-flow");
        window.add_css_class("asb-preferences");

        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = adw::HeaderBar::new();
        let title = adw::WindowTitle::new("Preferences", "");
        header.set_title_widget(Some(&title));
        let back = gtk::Button::builder().icon_name("go-previous-symbolic").tooltip_text("Back").visible(false).build();
        back.add_css_class("flat");
        set_accessible_label(&back, "Back");
        header.pack_start(&back);
        body.append(&header);

        let stack = gtk::Stack::builder().vexpand(true).hexpand(true).hhomogeneous(false).vhomogeneous(false).build();
        let sidebar = gtk::StackSidebar::builder().stack(&stack).build();
        sidebar.set_size_request(150, -1);
        sidebar.add_css_class("asb-preferences-nav");
        let layout = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        layout.append(&sidebar);
        layout.append(&stack);

        // Eight tabs do not fit in 420 px, so the narrow layout shows a section list first.
        let section_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .valign(gtk::Align::Start)
            .margin_start(20)
            .margin_end(20)
            .margin_top(20)
            .margin_bottom(20)
            .build();
        section_list.add_css_class("boxed-list");
        set_accessible_label(&section_list, "Preferences sections");

        let pages = gtk::Stack::builder().vexpand(true).build();
        let list_scroll =
            gtk::ScrolledWindow::builder().child(&section_list).hscrollbar_policy(gtk::PolicyType::Never).build();
        pages.add_named(&list_scroll, Some("list"));
        pages.add_named(&layout, Some("section"));
        pages.set_visible_child_name("section");
        body.append(&pages);

        let editor_section = |name, make| EditorSection {
            name,
            page: gtk::Box::new(gtk::Orientation::Vertical, 12),
            make,
            editor: RefCell::default(),
        };
        let sections = [
            editor_section("profiles", |owner, preferences| AppSourcesEditor::new(owner, preferences)),
            editor_section("phone", |owner, preferences| PhoneEditor::new(owner, preferences)),
            editor_section("ai-accounts", |owner, preferences| AIAccountsEditor::new(owner, preferences)),
            editor_section("machines", |owner, preferences| MachinesEditor::new(owner, preferences)),
            editor_section("usage", |owner, preferences| UsageBackupEditor::new(owner, preferences)),
            editor_section("features", |owner, preferences| FeaturesEditor::new(owner, preferences)),
        ];
        let [profiles, phone, ai_accounts, machines, usage, features] =
            sections.each_ref().map(|section| &section.page);

        for (section_title, content) in [
            ("Sessions", sessions),
            ("Appearance", appearance),
            ("Profiles", profiles),
            ("Phone", phone),
            ("AI accounts", ai_accounts),
            ("Machines", machines),
            ("Usage", usage),
            ("Features", features),
        ] {
            let page = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(16)
                .margin_top(20)
                .margin_bottom(20)
                .margin_start(20)
                .margin_end(20)
                .build();
            page.append(&label(section_title, Some("title-2")));
            page.append(content);
            let scroll = gtk::ScrolledWindow::builder()
                .child(&page)
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vscrollbar_policy(gtk::PolicyType::Automatic)
                .build();
            stack.add_titled(&scroll, Some(&section_name(section_title)), section_title);
            let row = adw::ActionRow::builder().title(section_title).activatable(true).build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            section_list.append(&row);
        }

        window.set_content(Some(&body));
        let owner_pages = owner.pages();
        for choice in [&owner_pages.card_limit_setting, &owner_pages.view_filter, &owner_pages.theme_mode] {
            non_autohide_choice(&window, choice);
        }

        let breakpoint =
            adw::Breakpoint::new(adw::BreakpointCondition::parse("max-width: 600px").expect("valid breakpoint"));
        breakpoint.add_setter(&sidebar, "visible", Some(&false.to_value()));
        window.add_breakpoint(breakpoint.clone());
        set_accessible_label(&stack, "Preferences sections");

        let preferences = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            owner: owner.downgrade(),
            window,
            is_closed: Cell::new(false),
            title,
            back,
            stack,
            sidebar,
            section_list,
            pages,
            breakpoint,
            sections,
        });

        let weak = &preferences.this;
        let on = |work: fn(&Self)| {
            call(weak, move |preferences| {
                work(preferences);
                Ok(())
            })
        };
        preferences.window.connect_close_request({
            let action = on(Self::close);
            move |_| {
                action();
                glib::Propagation::Stop
            }
        });
        let action = on(Self::section_changed);
        preferences.window.connect_visible_notify(move |_| action());
        let action = on(Self::section_changed);
        preferences.window.connect_map(move |_| action());
        let action = on(Self::section_changed);
        preferences.window.connect_unmap(move |_| action());
        let action = on(Self::section_changed);
        preferences.pages.connect_visible_child_name_notify(move |_| action());
        let action = on(Self::section_changed);
        preferences.stack.connect_visible_child_name_notify(move |_| action());
        let action = on(Self::go_back);
        preferences.back.connect_clicked(move |_| action());
        let action = on(Self::navigation_changed);
        preferences.window.connect_current_breakpoint_notify(move |_| action());
        preferences.section_list.connect_row_activated({
            let weak = weak.clone();
            move |_, row| {
                run(|| {
                    if let Some(preferences) = weak.upgrade()
                        && let Some(row) = row.downcast_ref::<adw::ActionRow>()
                    {
                        preferences.show_section(&section_name(&row.title()));
                    }
                    Ok(())
                });
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed({
            let weak = weak.clone();
            move |_, key, _, modifiers| {
                guard(glib::Propagation::Proceed, || {
                    weak.upgrade()
                        .map_or(glib::Propagation::Proceed, |preferences| preferences.window_key(key, modifiers))
                })
            }
        });
        preferences.window.add_controller(keys);

        preferences
    }

    pub fn window(&self) -> &adw::Window {
        &self.window
    }

    /// `not closed and get_visible()`
    pub fn is_open(&self) -> bool {
        !self.is_closed.get() && self.window.get_visible()
    }

    /// The Profiles section shows: the window is open and mapped, and not its list of sections.
    pub fn shows_profiles(&self) -> bool {
        !self.is_closed.get()
            && self.window.get_visible()
            && self.window.is_mapped()
            && self.pages.visible_child_name().as_deref() == Some("section")
            && self.stack.visible_child_name().as_deref() == Some("profiles")
    }

    /// `None` when there is no Profiles editor yet.
    pub fn profiles_report(&self) -> Option<ProfilesReport> {
        Some(self.editor::<AppSourcesEditor>()?.report())
    }

    /// The editor of this type, after the first use of its section
    pub fn editor<E: Editor>(&self) -> Option<Rc<E>> {
        self.sections.iter().find_map(|section| (section.editor()? as Rc<dyn Any>).downcast().ok())
    }

    /// The revision of the profiles in the engine, for the Profiles editor.
    pub fn observe_revision(&self, revision: Option<&str>) {
        if let Some(editor) = self.editor::<AppSourcesEditor>() {
            let _ = editor.observe_revision(revision);
        }
    }

    /// The engine is at another address.
    pub fn set_base(&self, base: &str) {
        self.sections.iter().filter_map(EditorSection::editor).for_each(|editor| editor.set_base(base));
    }

    /// The board has other colors: the class `asb-custom`, and the marker colors of the Profiles editor.
    pub fn set_custom(&self, is_custom: bool) {
        set_css_class(&self.window, "asb-custom", is_custom);
        if let Some(editor) = self.editor::<AppSourcesEditor>() {
            editor.update_marker_colors();
        }
    }

    /// The board has other waiting messages for the AI accounts.
    pub fn update_inbox(&self) {
        if let Some(editor) = self.editor::<AIAccountsEditor>() {
            editor.update_inbox();
        }
    }

    pub fn section_changed(&self) {
        let current = self.stack.visible_child_name().map(String::from).unwrap_or_default();
        // The narrow section list covers the section page.
        let shown = !self.is_closed.get()
            && self.window.get_visible()
            && self.window.is_mapped()
            && self.pages.visible_child_name().as_deref() == Some("section");
        if let Some(owner) = self.owner.upgrade() {
            owner.pages().pet_stage.set_active(shown && current == "appearance");
        }
        for section in &self.sections {
            let is_shown = shown && current == section.name;
            if is_shown && section.editor().is_none() {
                let editor = (section.make)(Rc::new(self.owner.clone()), self.this.clone());
                section.editor.replace(Some(editor.clone()));
                section.page.append(editor.widget());
            }
            if let Some(editor) = section.editor() {
                editor.set_active(is_shown);
            }
        }
        if let Some(owner) = self.owner.upgrade() {
            owner.report_ui();
            owner.sync_tick();
        }
    }

    pub fn is_narrow(&self) -> bool {
        self.window.current_breakpoint().as_ref() == Some(&self.breakpoint)
    }

    pub fn show_section(&self, name: &str) {
        self.stack.set_visible_child_name(name);
        if self.is_narrow() {
            if let Some(child) = self.stack.visible_child()
                && let Some(title) = self.stack.page(&child).title()
            {
                self.title.set_title(&title);
            }
            self.back.set_visible(true);
            self.pages.set_visible_child_name("section");
            self.back.grab_focus();
        }
    }

    pub fn show_list(&self) {
        self.title.set_title("Preferences");
        self.back.set_visible(false);
        self.pages.set_visible_child_name("list");
    }

    pub fn go_back(&self) {
        self.show_list();
        if let Some(row) = self.section_row() {
            row.grab_focus();
        }
    }

    pub fn section_row(&self) -> Option<adw::ActionRow> {
        let current = self.stack.visible_child_name()?;
        let mut child = self.section_list.first_child();
        while let Some(widget) = child {
            if let Some(row) = widget.downcast_ref::<adw::ActionRow>()
                && section_name(&row.title()) == current.as_str()
            {
                return Some(row.clone());
            }
            child = widget.next_sibling();
        }
        None
    }

    fn navigation_changed(&self) {
        // The focused navigation hides, so the focus goes to the item of the shown section.
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        if self.is_narrow() {
            let moved = focus.as_ref().is_some_and(|focus| {
                focus == self.sidebar.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&self.sidebar)
            });
            self.show_list();
            if moved && let Some(row) = self.section_row() {
                row.grab_focus();
            }
            return;
        }
        let moved = focus.as_ref().is_some_and(|focus| {
            focus == self.back.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&self.section_list)
        });
        self.title.set_title("Preferences");
        self.back.set_visible(false);
        self.pages.set_visible_child_name("section");
        if moved {
            let mut rows = self.sidebar.first_child();
            while let Some(widget) = rows {
                if let Ok(list) = widget.clone().downcast::<gtk::ListBox>() {
                    if let Some(row) = list.selected_row() {
                        row.grab_focus();
                    }
                    break;
                }
                rows = widget.first_child();
            }
        }
    }

    pub fn window_key(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> glib::Propagation {
        if key == gdk::Key::Escape && !modifiers.intersects(SHORTCUT_MASK) {
            let has_mapped_profile_dialog = self.editor::<AppSourcesEditor>().is_some_and(|editor| {
                editor.is_editing.get() && editor.dialog().is_some_and(|dialog| dialog.dialog.is_mapped())
            });
            if has_mapped_profile_dialog {
                return glib::Propagation::Proceed;
            }
            if self.is_narrow() && self.pages.visible_child_name().as_deref() == Some("section") {
                self.go_back();
            } else {
                self.close();
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    pub fn cancel_dialogs(&self) {
        if let Some(editor) = self.editor::<AppSourcesEditor>() {
            let _ = editor.cancel_dialogs();
        }
        for toplevel in gtk::Window::list_toplevels() {
            let Ok(window) = toplevel.downcast::<gtk::Window>() else { continue };
            if window.transient_for().as_ref() == Some(self.window.upcast_ref::<gtk::Window>()) {
                window.close();
            }
        }
    }

    pub fn close(&self) {
        // GtkWindow::close closes an embedded AdwDialog first instead of hiding Preferences.
        self.sections.iter().filter_map(EditorSection::editor).for_each(|editor| editor.set_active(false));
        self.cancel_dialogs();
        self.window.set_visible(false);
    }

    /// The board closes.
    pub fn dispose(&self) {
        self.is_closed.set(true);
        for section in &self.sections {
            if let Some(editor) = section.editor.take() {
                editor.close();
            }
            remove_children(&section.page);
        }
        self.cancel_dialogs();
        self.window.set_transient_for(gtk::Window::NONE);
        self.window.destroy();
    }
}

impl Preferences for PreferencesWindow {
    fn window(&self) -> gtk::Window {
        self.window.clone().upcast()
    }

    fn is_closed(&self) -> bool {
        self.is_closed.get()
    }

    fn is_narrow(&self) -> bool {
        Self::is_narrow(self)
    }

    fn show_section(&self, name: &str) {
        Self::show_section(self, name);
    }
}
