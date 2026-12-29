//! The Preferences window: its eight sections, narrow/wide navigation, lazy editors, and Escape handling.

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
use super::{EditorOwner, Preferences, call, run};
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

type MakeEditor<E> = fn(Rc<dyn EditorOwner>, Weak<dyn Preferences>) -> Rc<E>;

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
    pub profiles: gtk::Box,
    pub phone: gtk::Box,
    pub ai_accounts: gtk::Box,
    pub machines: gtk::Box,
    pub usage: gtk::Box,
    pub features: gtk::Box,
    profiles_editor: RefCell<Option<Rc<AppSourcesEditor>>>,
    phone_editor: RefCell<Option<Rc<PhoneEditor>>>,
    ai_accounts_editor: RefCell<Option<Rc<AIAccountsEditor>>>,
    machines_editor: RefCell<Option<Rc<MachinesEditor>>>,
    usage_editor: RefCell<Option<Rc<UsageBackupEditor>>>,
    features_editor: RefCell<Option<Rc<FeaturesEditor>>>,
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

        let profiles = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let phone = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let ai_accounts = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let machines = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let usage = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let features = gtk::Box::new(gtk::Orientation::Vertical, 12);

        for (section_title, content) in [
            ("Sessions", sessions),
            ("Appearance", appearance),
            ("Profiles", &profiles),
            ("Phone", &phone),
            ("AI accounts", &ai_accounts),
            ("Machines", &machines),
            ("Usage", &usage),
            ("Features", &features),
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
            profiles,
            phone,
            ai_accounts,
            machines,
            usage,
            features,
            profiles_editor: RefCell::default(),
            phone_editor: RefCell::default(),
            ai_accounts_editor: RefCell::default(),
            machines_editor: RefCell::default(),
            usage_editor: RefCell::default(),
            features_editor: RefCell::default(),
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
        let editor = self.profiles_editor.borrow().clone()?;
        Some(editor.report())
    }

    pub fn profiles_editor(&self) -> Option<Rc<AppSourcesEditor>> {
        self.profiles_editor.borrow().clone()
    }

    pub fn phone_editor(&self) -> Option<Rc<PhoneEditor>> {
        self.phone_editor.borrow().clone()
    }

    pub fn ai_accounts_editor(&self) -> Option<Rc<AIAccountsEditor>> {
        self.ai_accounts_editor.borrow().clone()
    }

    pub fn machines_editor(&self) -> Option<Rc<MachinesEditor>> {
        self.machines_editor.borrow().clone()
    }

    pub fn usage_editor(&self) -> Option<Rc<UsageBackupEditor>> {
        self.usage_editor.borrow().clone()
    }

    pub fn features_editor(&self) -> Option<Rc<FeaturesEditor>> {
        self.features_editor.borrow().clone()
    }

    /// The revision of the profiles in the engine, for the Profiles editor.
    pub fn observe_revision(&self, revision: Option<&str>) {
        if let Some(editor) = self.profiles_editor.borrow().clone() {
            let _ = editor.observe_revision(revision);
        }
    }

    /// The engine is at another address: the Profiles, Phone, AI accounts, Machines, and Usage editors use it.
    pub fn set_base(&self, base: &str) {
        if let Some(editor) = self.profiles_editor.borrow().clone() {
            editor.set_base(base);
        }
        if let Some(editor) = self.phone_editor.borrow().clone() {
            editor.set_base(base);
        }
        if let Some(editor) = self.ai_accounts_editor.borrow().clone() {
            editor.set_base(base);
        }
        if let Some(editor) = self.machines_editor.borrow().clone() {
            editor.set_base(base);
        }
        if let Some(editor) = self.usage_editor.borrow().clone() {
            editor.set_base(base);
        }
    }

    /// The board has other colors: the class `asb-custom`, and the marker colors of the Profiles editor.
    pub fn set_custom(&self, is_custom: bool) {
        set_css_class(&self.window, "asb-custom", is_custom);
        if let Some(editor) = self.profiles_editor.borrow().clone() {
            editor.update_marker_colors();
        }
    }

    /// The board has other waiting messages for the AI accounts.
    pub fn update_inbox(&self) {
        if let Some(editor) = self.ai_accounts_editor.borrow().clone() {
            editor.update_inbox();
        }
    }

    /// The editor of a section. `is_needed` makes it, and puts it on its page, if there is none yet.
    fn editor<E>(
        &self,
        is_needed: bool,
        slot: &RefCell<Option<Rc<E>>>,
        page: &gtk::Box,
        make: MakeEditor<E>,
        widget: fn(&E) -> &gtk::Box,
    ) -> Option<Rc<E>> {
        if is_needed && slot.borrow().is_none() {
            let editor = make(Rc::new(self.owner.clone()), self.this.clone());
            slot.replace(Some(editor.clone()));
            page.append(widget(&editor));
        }
        slot.borrow().clone()
    }

    pub fn section_changed(&self) {
        let section = self.stack.visible_child_name().map(String::from).unwrap_or_default();
        let is_profiles = !self.is_closed.get() && section == "profiles";
        let profiles_editor = self.editor(
            is_profiles,
            &self.profiles_editor,
            &self.profiles,
            AppSourcesEditor::new,
            AppSourcesEditor::widget,
        );
        // The narrow section list covers the section page.
        let shown = !self.is_closed.get()
            && self.window.get_visible()
            && self.window.is_mapped()
            && self.pages.visible_child_name().as_deref() == Some("section");
        if let Some(owner) = self.owner.upgrade() {
            owner.pages().pet_stage.set_active(shown && section == "appearance");
        }
        if let Some(editor) = profiles_editor {
            let _ = editor.set_active(shown && section == "profiles");
        }
        let is_shown = shown && section == "phone";
        if let Some(editor) =
            self.editor(is_shown, &self.phone_editor, &self.phone, PhoneEditor::new, PhoneEditor::widget)
        {
            let _ = editor.set_active(is_shown);
        }
        let is_shown = shown && section == "ai-accounts";
        if let Some(editor) = self.editor(
            is_shown,
            &self.ai_accounts_editor,
            &self.ai_accounts,
            AIAccountsEditor::new,
            AIAccountsEditor::widget,
        ) {
            let _ = editor.set_active(is_shown);
        }
        let is_shown = shown && section == "machines";
        if let Some(editor) =
            self.editor(is_shown, &self.machines_editor, &self.machines, MachinesEditor::new, MachinesEditor::widget)
        {
            let _ = editor.set_active(is_shown);
        }
        let is_shown = shown && section == "usage";
        if let Some(editor) =
            self.editor(is_shown, &self.usage_editor, &self.usage, UsageBackupEditor::new, UsageBackupEditor::widget)
        {
            let _ = editor.set_active(is_shown);
        }
        let is_shown = shown && section == "features";
        if let Some(editor) =
            self.editor(is_shown, &self.features_editor, &self.features, FeaturesEditor::new, FeaturesEditor::widget)
        {
            editor.set_active(is_shown);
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
            let has_mapped_profile_dialog = self.profiles_editor.borrow().as_ref().is_some_and(|editor| {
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
        if let Some(editor) = self.profiles_editor.borrow().clone() {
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
        if let Some(editor) = self.profiles_editor.borrow().clone() {
            let _ = editor.set_active(false);
        }
        if let Some(editor) = self.usage_editor.borrow().clone() {
            let _ = editor.set_active(false);
        }
        if let Some(editor) = self.features_editor.borrow().clone() {
            editor.set_active(false);
        }
        self.cancel_dialogs();
        self.window.set_visible(false);
    }

    /// The board closes.
    pub fn dispose(&self) {
        self.is_closed.set(true);
        if let Some(editor) = self.profiles_editor.take() {
            editor.close();
        }
        if let Some(editor) = self.phone_editor.take() {
            editor.close();
        }
        if let Some(editor) = self.ai_accounts_editor.take() {
            editor.close();
        }
        if let Some(editor) = self.machines_editor.take() {
            editor.close();
        }
        if let Some(editor) = self.usage_editor.take() {
            editor.close();
        }
        if let Some(editor) = self.features_editor.take() {
            editor.close();
        }
        for container in [&self.profiles, &self.phone, &self.ai_accounts, &self.machines, &self.usage, &self.features] {
            remove_children(container);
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
