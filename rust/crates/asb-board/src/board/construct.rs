//! The construction of the board window: its widgets with their controllers, in the order of the baseline.

use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use asb_core::process::random_uuid;
use gtk::{gio, glib};

use super::actions::ROW_ACTIONS;
use super::inbox::InboxWidgets;
use super::palette::Style;
use super::preferences_pages::Pages;
use super::window::{BoardStart, Fixed, SwitchboardWindow, Widgets, WindowHost};
use crate::logic::cards::{APP_ID, text_scale};
use crate::logic::layout_file::{BoardLayout, BoardView, read_layout, read_theme};
use crate::ui::callback::{guard, when_idle};
use crate::ui::columns::ColumnScroll;
use crate::ui::helpers::{label, set_accessible_label};
use crate::ui::host::set_host;
use crate::ui::icons::set_icon;
use crate::ui::popover::non_autohide_popover;
use crate::ui::program_file;
use crate::ui::strip::SessionStrip;

impl SwitchboardWindow {
    /// `false` when the system gives no thread, as for `request`: the window is not complete then.
    pub(super) fn construct(&self, start: BoardStart) -> bool {
        let host = Rc::new(WindowHost { window: self.downgrade() });
        let _ = self.imp().host.set(host);
        set_host(self, self.owner());
        self.set_size_request(0, self.size_request().1);
        self.add_css_class("asb-column-flow");
        let state = self.state();
        state.base.replace(start.base);
        let (layout, layout_error) = match read_layout(&start.layout_path) {
            Ok(layout) => (layout, String::new()),
            Err(error) => (BoardLayout::default(), error.to_string()),
        };
        let has_snapshot = start.hooks.snapshot.is_some();
        state.is_snapshot_pending.set(has_snapshot);
        state.refresh.interval_ms.set(5000);
        let is_comfortable = layout.view == BoardView::Comfortable;
        state.layout.replace(layout);
        let fixed = Fixed {
            theme_path: start.theme_path,
            layout_path: start.layout_path,
            ui_client_id: random_uuid(),
            launcher: start.launcher,
            activity: start.activity,
            hooks: start.hooks,
        };
        let _ = self.imp().fixed.set(fixed);
        let geometry = &state.geometry;
        geometry.text_scale.set(text_scale(self.settings().gtk_xft_dpi()));
        geometry.card_heights.set(self.measure_card_heights());
        geometry.pocket_bottom.set(self.measure_pocket_bottom());
        geometry.row_height.set(self.default_row_height());
        if is_comfortable {
            self.add_css_class("asb-comfortable");
        }
        self.connect_focus_widget_notify(|window| guard((), || window.focus_changed()));
        self.connect_focus_widget_notify(|window| guard((), || window.key_focus_changed()));
        self.connect_focus_visible_notify(|window| guard((), || window.key_focus_changed()));
        self.add_row_actions();
        self.connect_close_request(|window| {
            guard((), || window.on_close());
            glib::Propagation::Proceed
        });
        self.build_style();
        let refresh_button = self.build_refresh_button();
        self.build_widgets(refresh_button, &layout_error);
        self.apply_saved_theme();
        if !self.publish_palette() {
            return false;
        }
        self.follow_style_manager();
        self.connect_realize(|window| guard((), || window.watch_layout()));
        self.start_tick();
        if !self.start_events() {
            return false;
        }
        if let Some(dashboard) = start.dashboard {
            self.apply_dashboard(Some(dashboard), None, None, false);
        } else if let Some(launcher) = start.first_load {
            // The launcher start already asked for the first dashboard. Until it ends, a refresh waits in the queue.
            state.refresh.queue.is_loading.set(true);
            if !self.take_first_dashboard(&launcher) {
                state.refresh.queue.is_loading.set(false);
                return self.refresh(false, false);
            }
        } else {
            return self.refresh(false, false);
        }
        true
    }

    fn add_row_actions(&self) {
        for name in ROW_ACTIONS {
            self.add_session_action(name, move |window, identity| window.row_action(name, identity));
        }
        // Copy is local: it sends no request, so a pending server action does not block it.
        self.add_session_action("copy-reference", Self::copy_reference);
    }

    fn add_session_action(&self, name: &str, activate: impl Fn(&Self, &str) + 'static) {
        let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
        let activated = self.on(move |window, identity: String| activate(window, &identity));
        action.connect_activate(move |_, target| {
            if let Some(identity) = target.and_then(|target| target.get()) {
                activated(identity);
            }
        });
        self.add_action(&action);
    }

    /// The CSS, the icons, and the hidden label that has the theme caption size.
    fn build_style(&self) {
        let display = WidgetExt::display(self);
        let style = Style::new(&display);
        gtk::IconTheme::for_display(&display).add_search_path(program_file("assets/icons"));
        self.set_icon_name(Some(APP_ID));
        if let Some(set_icon) = self.fixed().hooks.windows_icon.clone() {
            self.connect_realize(move |window| guard((), || set_icon(window.surface().as_ref())));
        }
        // The theme caption size: a hidden label with the caption class in a box with the card text size (caption_px). It is in the window from the
        // start; an unmapped label can keep an old style, so the map checks the size again.
        let probe = gtk::Box::builder()
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .can_target(false)
            .opacity(0.0)
            .build();
        probe.add_css_class("asb-caption-probe");
        probe.append(&style.caption_probe);
        style.content_overlay.add_overlay(&probe);
        style.content_overlay.set_measure_overlay(&probe, false);
        self.set_content(Some(&style.content_overlay));
        let _ = self.imp().style.set(style);
        self.connect_map(|window| {
            guard((), || {
                if window.caption_px() != window.state().palette.caption_size.get() {
                    let _ = window.set_palette(window.hover_colors());
                }
            });
        });
        // An open Messages or Usage window has a board already, so this one cannot fail.
        let _ = self.set_palette(None);
        let changed = self.call(Self::text_scale_changed);
        let signal = self.settings().connect_gtk_xft_dpi_notify(move |_| changed());
        self.state().geometry.text_scale_signal.replace(Some(signal));
    }

    fn build_refresh_button(&self) -> gtk::Button {
        let button = gtk::Button::builder().icon_name("view-refresh-symbolic").tooltip_text("Refresh sessions").build();
        let clicked = self.call(|window| {
            window.refresh(true, false);
        });
        button.connect_clicked(move |_| clicked());
        button
    }

    fn build_search(&self) -> (gtk::SearchEntry, gtk::Revealer, gtk::EventControllerFocus) {
        let search = gtk::SearchEntry::builder().placeholder_text("Find a session or folder").hexpand(true).build();
        search.set_search_delay(0);
        search.set_margin_start(4);
        search.set_margin_end(4);
        search.set_margin_bottom(4);
        search.set_tooltip_text(Some(
            "Search title or folder. cl: or claude: selects Claude; cx: or codex: selects Codex; \
             oc: or opencode: selects OpenCode; pi: selects Pi; mcode: selects MiniMax Code.",
        ));
        let changed = self.call(Self::search_changed);
        search.connect_search_changed(move |_| changed());
        let stopped = self.call(|window| {
            window.clear_search();
        });
        search.connect_stop_search(move |_| stopped());
        // Always SLIDE_DOWN: GTK skips the slide with animations off, but a hidden NONE revealer keeps its child's height.
        let row = gtk::Revealer::builder()
            .child(&search)
            .transition_duration(150)
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .build();
        let revealed = self.on(|window, is_shown| window.state().filters.is_search_expanded.set(is_shown));
        row.connect_reveal_child_notify(move |row| revealed(row.reveals_child()));
        // The board lays out once when the search row has slid in or out (see check_geometry).
        let slid = self.call(Self::queue_geometry);
        row.connect_child_revealed_notify(move |_| slid());
        let focus = gtk::EventControllerFocus::new();
        let moved = self.call(Self::sync_search_visibility);
        focus.connect_contains_focus_notify(move |_| moved());
        search.add_controller(focus.clone());
        self.share_clear_icon(&search);
        (search, row, focus)
    }

    /// A click on the clear icon of the search field also resets the filters.
    fn share_clear_icon(&self, search: &gtk::SearchEntry) {
        let mut next = search.first_child();
        while let Some(child) = next {
            next = child.next_sibling();
            let icon = child.downcast_ref::<gtk::Image>().and_then(gtk::Image::icon_name);
            if icon.as_deref() != Some("edit-clear-symbolic") {
                continue;
            }
            let clear = gtk::GestureClick::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
            let released = self.call(Self::reset_view);
            clear.connect_released(move |_, _, _, _| released());
            child.add_controller(clear.clone());
            // Share GTK's gesture claim so both release handlers run.
            for controller in child.observe_controllers().iter::<glib::Object>().flatten() {
                if let Some(gesture) =
                    controller.downcast_ref::<gtk::GestureClick>().filter(|gesture| **gesture != clear)
                {
                    clear.group_with(gesture);
                }
            }
            break;
        }
    }

    fn build_menu(&self) -> gtk::MenuButton {
        let preferences = gio::SimpleAction::new("preferences", None);
        let open = self.call(Self::open_preferences);
        preferences.connect_activate(move |_, _| open());
        self.add_action(&preferences);
        let (model, windows, settings) = (gio::Menu::new(), gio::Menu::new(), gio::Menu::new());
        windows.append(Some("Messages"), Some("app.messages"));
        windows.append(Some("Usage"), Some("app.usage"));
        settings.append(Some("Preferences"), Some("win.preferences"));
        model.append_section(None, &windows);
        model.append_section(None, &settings);
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Main menu")
            .menu_model(&model)
            .build();
        set_accessible_label(&menu, "Main menu");
        menu.add_css_class("asb-toolbar-button");
        if let Some(popover) = menu.popover() {
            popover.add_css_class("asb-main-menu");
            non_autohide_popover(self, &popover, &menu);
        }
        menu
    }

    fn build_widgets(&self, refresh_button: gtk::Button, layout_error: &str) {
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let tools = gtk::Box::builder().spacing(4).margin_start(4).margin_end(4).margin_top(2).build();
        tools.add_css_class("asb-toolbar");
        let app_mark = gtk::Image::builder().icon_name(APP_ID).pixel_size(16).tooltip_text("ASB").build();
        app_mark.set_size_request(20, -1);
        app_mark.set_valign(gtk::Align::Start);
        set_accessible_label(&app_mark, "ASB app icon");
        tools.append(&app_mark);
        let toolbar_center = gtk::Box::builder().spacing(4).hexpand(true).valign(gtk::Align::Start).build();
        tools.append(&toolbar_center);
        let (search, search_row, search_focus) = self.build_search();
        // Any popover blocks the number keys, also one that does not take the focus.
        self.watch_popovers();
        let search_button = gtk::Button::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text("Find a session or folder")
            .valign(gtk::Align::Start)
            .build();
        search_button.add_css_class("asb-toolbar-button");
        set_accessible_label(&search_button, "Search sessions");
        let open_search = self.call(Self::open_search);
        search_button.connect_clicked(move |_| open_search());
        toolbar_center.append(&search_button);
        let menu_button = self.build_menu();
        let pages = Pages::new(self, &refresh_button, layout_error);
        let _ = self.imp().pages.set(pages);
        let toolbar_end = gtk::Box::builder().spacing(4).valign(gtk::Align::Start).build();
        tools.append(&toolbar_end);
        // The zoom badge shows the level while it is not 100%; a click resets it (show_zoom_badge).
        let zoom_badge = gtk::Button::builder()
            .label("100%")
            .tooltip_text("Reset zoom to 100% (Ctrl+0)")
            .valign(gtk::Align::Start)
            .visible(false)
            .build();
        zoom_badge.add_css_class("asb-toolbar-button");
        zoom_badge.add_css_class("asb-zoom-badge");
        let reset_zoom = self.call(|window| {
            window.set_board_zoom(100);
        });
        zoom_badge.connect_clicked(move |_| reset_zoom());
        toolbar_end.append(&zoom_badge);
        toolbar_end.append(&menu_button);
        let window_controls =
            gtk::WindowControls::builder().side(gtk::PackType::End).decoration_layout(":close").build();
        toolbar_end.append(&window_controls);
        let window_handle = gtk::WindowHandle::builder().child(&tools).margin_bottom(3).build();
        body.append(&window_handle);
        body.append(&search_row);
        let toolbar_strip = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        toolbar_center.append(&toolbar_strip);
        let inbox = InboxWidgets::new(self);
        toolbar_center.append(&inbox.button);
        let (chip_box, toolbar_scroll) = self.build_chip_scroll();
        toolbar_center.append(&toolbar_scroll);
        let (drawer_only, drawer_dot) = self.build_drawer_pill();
        toolbar_strip.append(&drawer_only);
        let filters_pill = self.build_filters_pill();
        toolbar_strip.append(&filters_pill);
        let notice = label("", Some("caption"));
        notice.set_wrap(true);
        notice.set_margin_start(10);
        notice.set_margin_end(10);
        notice.set_margin_bottom(3);
        notice.add_css_class("warning");
        notice.set_visible(false);
        body.append(&notice);
        let loading_line = label("Reading sessions…", Some("caption"));
        loading_line.add_css_class("dim-label");
        loading_line.set_xalign(0.5);
        loading_line.set_halign(gtk::Align::Center);
        loading_line.set_valign(gtk::Align::Center);
        loading_line.set_vexpand(true);
        loading_line.set_wrap(true);
        let (list_body, scroll) = self.build_board();
        // The no-open toast shows at the bottom center of the board (show_no_open_toast).
        let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).vexpand(true).build();
        content.append(&loading_line);
        scroll.set_visible(false);
        content.append(&scroll);
        let toast_overlay = adw::ToastOverlay::new();
        toast_overlay.set_child(Some(&content));
        let chat_overlay = gtk::Overlay::builder().child(&toast_overlay).vexpand(true).build();
        body.append(&chat_overlay);
        self.add_board_pointer(&list_body, &scroll);
        let content_overlay = self.style().content_overlay.clone();
        content_overlay.set_child(Some(&body));
        let widgets = Widgets {
            content_overlay,
            tools,
            app_mark,
            toolbar_center,
            toolbar_strip,
            toolbar_scroll,
            toolbar_end,
            window_controls,
            window_handle,
            search,
            search_row,
            search_focus,
            search_button,
            menu_button,
            zoom_badge,
            inbox,
            chip_box,
            drawer_only,
            drawer_dot,
            filters_pill,
            notice,
            loading_line,
            list_body,
            scroll,
            toast_overlay,
            chat_overlay,
        };
        let _ = self.imp().widgets.set(widgets);
        self.show_zoom_badge(false);
        self.add_window_keys();
    }

    fn build_chip_scroll(&self) -> (gtk::Box, gtk::ScrolledWindow) {
        let chip_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&chip_box)
            .build();
        scroll.set_propagate_natural_width(true);
        scroll.set_size_request(0, -1);
        scroll.add_css_class("asb-chip-scroll");
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let scrolled = self.with(glib::Propagation::Proceed, |window, (dx, dy)| window.scroll_toolbar(dx, dy));
        wheel.connect_scroll(move |_, dx, dy| scrolled((dx, dy)));
        scroll.add_controller(wheel);
        (chip_box, scroll)
    }

    fn build_drawer_pill(&self) -> (gtk::ToggleButton, gtk::Box) {
        let tooltip = "Show only the sessions in the drawer, as unread. Point here to see them in the list.";
        let pill = gtk::ToggleButton::builder().tooltip_text(tooltip).build();
        pill.add_css_class("asb-filter-pill");
        set_accessible_label(&pill, "Drawer only. The drawer is empty.");
        let drawer = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        drawer.append(&Self::drawer_glyph());
        let dot = gtk::Box::builder().valign(gtk::Align::Center).visible(false).build();
        dot.add_css_class("asb-drawer-dot");
        drawer.append(&dot);
        pill.set_child(Some(&drawer));
        let toggled = self.call(Self::drawer_toggled);
        pill.connect_active_notify(move |_| toggled());
        let peek = gtk::EventControllerMotion::new();
        let set_peek = Rc::new(self.on(|window, is_active| window.set_drawer_peek(is_active)));
        let entered = set_peek.clone();
        peek.connect_enter(move |_, _, _| entered(true));
        peek.connect_leave(move |_| set_peek(false));
        pill.add_controller(peek);
        (pill, dot)
    }

    fn build_filters_pill(&self) -> gtk::Button {
        let pill = gtk::Button::builder().tooltip_text("Show the filter checklist.").build();
        pill.add_css_class("asb-filter-pill");
        pill.update_property(&[
            gtk::accessible::Property::Label("Filters"),
            gtk::accessible::Property::Description("No filters"),
        ]);
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        let funnel = gtk::Image::builder().pixel_size(14).build();
        set_icon(&funnel, Some("asb-filter-symbolic"));
        content.append(&funnel);
        pill.set_child(Some(&content));
        let clicked = self.call(Self::open_filters_popover);
        pill.connect_clicked(move |_| clicked());
        pill
    }

    /// The strip of the cards in its scroll, with their presses and animations.
    fn build_board(&self) -> (SessionStrip, ColumnScroll) {
        let strip = SessionStrip::new(12, None);
        strip.set_margin_start(4);
        strip.set_margin_end(4);
        strip.set_margin_bottom(4);
        let scroll = ColumnScroll::new();
        scroll.set_vexpand(true);
        let base = scroll.upcast_ref::<gtk::ScrolledWindow>();
        base.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        base.set_child(Some(&strip));
        let press = |button: u32| {
            let phase = gtk::PropagationPhase::Capture;
            gtk::GestureClick::builder().button(button).propagation_phase(phase).build()
        };
        let card_press = press(1);
        let pressed = Rc::new(self.on(|window, (x, y)| window.card_pointer_event(x, y)));
        let released = pressed.clone();
        card_press.connect_pressed(move |_, _, x, y| pressed((x, y)));
        card_press.connect_released(move |_, _, x, y| released((x, y)));
        strip.add_controller(card_press);
        let order_press = press(0);
        let pointer = self.call(Self::board_pointer_event);
        order_press.connect_pressed(move |_, _, _, _| pointer());
        let guarded = self.on(|window, (gesture, x, y)| window.order_press_guarded(&gesture, x, y));
        order_press.connect_pressed(move |gesture, _, x, y| guarded((gesture.clone(), x, y)));
        strip.add_controller(order_press);
        let pick_press = press(0);
        let guarded = self.on(|window, (gesture, x, y)| window.pick_press_guarded(&gesture, x, y));
        pick_press.connect_pressed(move |gesture, _, x, y| guarded((gesture.clone(), x, y)));
        self.add_controller(pick_press);
        self.add_animations(&scroll);
        // A press on the scrollbar is a board scroll, as the wheel is; programmatic scrolls keep the numbers.
        let scrollbar_press = gtk::GestureClick::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let hide = self.call(Self::hide_numbers);
        scrollbar_press.connect_pressed(move |_, _, _, _| hide());
        base.hscrollbar().add_controller(scrollbar_press);
        (strip, scroll)
    }

    fn add_animations(&self, scroll: &ColumnScroll) {
        let animation = |from: f64, advance: fn(&Self, f64)| {
            let target = adw::CallbackAnimationTarget::new(self.on(advance));
            adw::SpringAnimation::new(scroll, from, 0.0, adw::SpringParams::new(1.0, 1.0, 400.0), target)
        };
        let scrolling = &self.state().scrolling;
        let _ = scrolling.animation.set(animation(0.0, Self::advance_scroll));
        let _ = scrolling.motion_animation.set(animation(1.0, Self::advance_motion));
        scroll.set_after_layout(self.call(Self::after_layout));
        let unmapped = self.call(Self::cancel_motion);
        scroll.connect_unmap(move |_| unmapped());
        let adjustment = scroll.hadjustment();
        let moved = self.call(Self::scroll_position_changed);
        adjustment.connect_value_changed(move |_| moved());
        let resized = self.call(Self::fill_visible_columns);
        adjustment.connect_page_size_notify(move |_| resized());
        let changed = self.call(Self::cancel_scroll);
        adjustment.connect_changed(move |_| changed());
        let unmapped = self.call(Self::cancel_scroll);
        scroll.connect_unmap(move |_| unmapped());
    }

    /// The wheel, the drag of a divider, and the pointer over the cards. Handlers of one signal run in the order here.
    fn add_board_pointer(&self, strip: &SessionStrip, scroll: &ColumnScroll) {
        let capture = gtk::PropagationPhase::Capture;
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        wheel.set_propagation_phase(capture);
        let scrolled = self.with(glib::Propagation::Proceed, |window, (controller, dx, dy)| {
            window.scroll_horizontal(&controller, dx, dy)
        });
        wheel.connect_scroll(move |controller, dx, dy| scrolled((controller.clone(), dx, dy)));
        scroll.add_controller(wheel);
        let drag = gtk::GestureDrag::builder().button(1).propagation_phase(capture).build();
        let begun = self.on(|window, (gesture, x, y)| window.column_drag_begin(&gesture, x, y));
        drag.connect_drag_begin(move |gesture, x, y| begun((gesture.clone(), x, y)));
        let updated = self.on(|window, offset_x| window.column_drag_update(offset_x));
        drag.connect_drag_update(move |_, offset_x, _| updated(offset_x));
        let ended = self.call(Self::column_drag_end);
        drag.connect_drag_end(move |_, _, _| ended());
        strip.add_controller(drag);
        let motion = gtk::EventControllerMotion::builder().propagation_phase(capture).build();
        let show_cursor = self.on(|window, x| {
            let is_divider = window.state().geometry.is_dragging.get() || window.divider_at(x);
            window.widgets().list_body.set_cursor_from_name(is_divider.then_some("col-resize"));
        });
        motion.connect_motion(move |_, x, _| show_cursor(x));
        let pointed = Rc::new(self.on(|window, (controller, x, y)| window.board_pointer_motion(&controller, x, y)));
        let entered = pointed.clone();
        motion.connect_enter(move |controller, x, y| entered((controller.clone(), x, y)));
        motion.connect_motion(move |controller, x, y| pointed((controller.clone(), x, y)));
        let hovered = self.on(|window, (controller, x, y)| window.hover_motion(&controller, x, y));
        motion.connect_motion(move |controller, x, y| hovered((controller.clone(), x, y)));
        let left = self.call(Self::board_pointer_leave);
        motion.connect_leave(move |_| left());
        let cursor = self.call(|window| window.widgets().list_body.set_cursor_from_name(None));
        motion.connect_leave(move |_| cursor());
        let hover = self.call(|window| window.widgets().list_body.show_hover(None, None));
        motion.connect_leave(move |_| hover());
        strip.add_controller(motion);
    }

    fn add_window_keys(&self) {
        let keys = gtk::EventControllerKey::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let pressed =
            self.with(glib::Propagation::Proceed, |window, (key, modifiers)| window.window_key(key, modifiers));
        keys.connect_key_pressed(move |_, key, _, modifiers| pressed((key, modifiers)));
        let released = self.on(|window, key| window.window_key_released(key));
        keys.connect_key_released(move |_, key, _, _| released(key));
        self.add_controller(keys);
        self.connect_is_active_notify(|window| guard((), || window.active_changed()));
        self.connect_unmap(|window| guard((), || window.hide_numbers()));
    }

    fn apply_saved_theme(&self) {
        match read_theme(&self.fixed().theme_path) {
            Ok(None) => {}
            Ok(Some(colors)) => {
                let _ = self.set_palette(Some(Rc::new(colors.clone())));
                self.pages().theme_mode.set_selected(1);
                self.set_theme_pickers(&colors);
            }
            Err(error) => self.pages().theme_error.set_label(&error.to_string()),
        }
    }

    /// GNOME colors follow the system style; the phone gets them after GTK loads the new style.
    fn follow_style_manager(&self) {
        let manager = adw::StyleManager::default();
        for name in ["dark", "accent-color"] {
            if manager.find_property(name).is_some() {
                let window = self.downgrade();
                manager.connect_notify_local(Some(name), move |_, _| {
                    if let Some(window) = window.upgrade() {
                        when_idle(&window, Self::follow_system_style);
                    }
                });
            }
        }
    }
}
