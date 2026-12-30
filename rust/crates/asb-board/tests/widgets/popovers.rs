//! The popovers with no autohide. Ported from `check_popover_lifetime` and `test_every_dropdown_and_profile_combo_has_no_grab` of
//! test/asb_native_test.py, with the signals of the controllers in place of a real pointer. The Escape key and
//! held clicks are in `real_input.rs`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use asb_board::ui::popover::{InactiveTimer, event_point, non_autohide_choice, non_autohide_popover};
use asb_board::ui::{PopoverChange, on_any_popover};
use gtk::glib;

use crate::harness::{settle, wait_until};
use crate::host::Host;

pub struct Scene {
    pub host: Rc<Host>,
    pub outside: gtk::Button,
    pub popover: gtk::Popover,
    pub anchor: gtk::Widget,
}

/// A window with a popover: of a menu button, or of a card.
pub fn scene(is_menu: bool) -> Scene {
    let host = Host::new(&[], (600, 400));
    let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(200).build();
    let outside = gtk::Button::with_label("Outside");
    let popover = gtk::Popover::new();
    let rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
    rows.append(&gtk::Button::with_label("First"));
    rows.append(&gtk::Button::with_label("Second"));
    popover.set_child(Some(&rows));
    let list = gtk::ListBox::new();
    let anchor: gtk::Widget = if is_menu {
        gtk::MenuButton::builder().label("Menu").popover(&popover).build().upcast()
    } else {
        list.append(&gtk::Label::new(Some("Card")));
        list.row_at_index(0).unwrap().upcast()
    };
    content.append(if is_menu { &anchor } else { list.upcast_ref() });
    content.append(&outside);
    host.window.set_child(Some(&content));
    if !is_menu {
        popover.set_parent(&anchor);
    }
    non_autohide_popover(&host.window, &popover, &anchor);
    host.window.present();
    settle(&host.window);
    Scene { host, outside, popover, anchor }
}

impl Drop for Scene {
    fn drop(&mut self) {
        // The popover of a menu button goes with it.
        if !self.anchor.is::<gtk::MenuButton>() && self.popover.parent().is_some() {
            self.popover.unparent();
        }
        self.host.window.destroy();
    }
}

/// Another window takes the focus. It must stay until the end of the check.
#[must_use]
pub fn leave(window: &gtk::Window) -> gtk::Window {
    let other = gtk::Window::builder().title("Another window").build();
    other.present();
    wait_until(|| !window.is_active());
    other
}

/// The window has the focus.
pub fn activate(window: &gtk::Window) {
    window.present();
    wait_until(|| window.is_active());
}

impl Scene {
    pub fn focus(&self) -> Option<gtk::Widget> {
        gtk::prelude::GtkWindowExt::focus(&self.host.window)
    }

    pub fn open(&self) {
        self.popover.popup();
        settle(&self.host.window);
        assert!(self.popover.is_mapped() && !self.popover.is_autohide());
        assert!(self.focus().unwrap().is_ancestor(&self.popover), "the first row has the focus");
    }

    /// The gesture that `non_autohide_popover` adds to the window
    fn gesture(&self) -> Option<gtk::GestureClick> {
        let controllers = self.host.window.observe_controllers();
        let mut gestures =
            controllers.iter::<glib::Object>().filter_map(|controller| controller.unwrap().downcast().ok());
        gestures.find(|gesture: &gtk::GestureClick| {
            gesture.button() == 0 && gesture.propagation_phase() == gtk::PropagationPhase::Capture
        })
    }

    fn press(&self, (x, y): (f64, f64)) {
        self.gesture().unwrap().emit_by_name::<()>("pressed", &[&1i32, &x, &y]);
    }

    /// The middle of a widget in the window
    fn middle(&self, widget: &impl IsA<gtk::Widget>) -> (f64, f64) {
        let center = widget.compute_bounds(&self.host.window).unwrap().center();
        (center.x().into(), center.y().into())
    }
}

pub fn a_popover_closes_when_the_focus_or_the_window_goes() {
    for is_menu in [true, false] {
        let scene = scene(is_menu);
        if let Some(button) = scene.anchor.downcast_ref::<gtk::MenuButton>() {
            assert!(!button.gets_focus_on_click());
        }
        scene.open();
        // The focus stays in the popover.
        scene.popover.child_focus(gtk::DirectionType::TabForward);
        settle(&scene.host.window);
        assert!(scene.popover.get_visible());
        scene.outside.grab_focus();
        assert!(scene.popover.get_visible(), "the check comes in an idle");
        settle(&scene.host.window);
        assert!(!scene.popover.get_visible());
        assert!(scene.focus().unwrap() == scene.outside);

        activate(&scene.host.window);
        scene.open();
        let other = leave(&scene.host.window);
        assert!(!scene.popover.get_visible());
        other.destroy();

        scene.open();
        scene.host.window.set_visible(false);
        assert!(!scene.popover.get_visible());
        scene.host.window.present();
        settle(&scene.host.window);

        scene.open();
        let popover = scene.popover.clone();
        let is_open = Rc::new(RefCell::new(None));
        let result = is_open.clone();
        // The handler of the popover comes first, and lets the window close.
        scene.host.window.connect_close_request(move |_| {
            result.replace(Some(popover.get_visible()));
            glib::Propagation::Stop
        });
        scene.host.window.close();
        assert_eq!(is_open.take(), Some(false));
    }
}

pub fn a_press_outside_closes_and_a_press_that_belongs_to_the_popover_does_not() {
    for is_menu in [true, false] {
        let scene = scene(is_menu);
        scene.press((1.0, 1.0));
        scene.open();
        let body = scene.popover.first_child().unwrap();
        assert_eq!(body.css_name(), "contents");
        let mut body = Some(body);
        while let Some(part) = body.take_if(|part| part.css_name() != "contents") {
            body = part.next_sibling();
        }
        scene.press(scene.middle(&body.unwrap()));
        assert!(scene.popover.get_visible());
        // A menu button toggles its popover itself; a card does not.
        scene.press(scene.middle(&scene.anchor));
        assert_eq!(scene.popover.get_visible(), is_menu);
        if !is_menu {
            settle(&scene.host.window);
            scene.open();
        }
        scene.press(scene.middle(&scene.outside));
        assert!(!scene.popover.get_visible());
    }
}

pub fn a_press_on_the_shadow_is_outside() {
    let scene = scene(false);
    scene.popover.set_css_classes(&["shadow-test"]);
    let provider = gtk::CssProvider::new();
    provider.load_from_string("popover.shadow-test > contents { box-shadow: 0 0 30px 10px black; }");
    let priority = gtk::STYLE_PROVIDER_PRIORITY_USER + 5;
    gtk::style_context_add_provider_for_display(&scene.popover.display(), &provider, priority);
    settle(&scene.host.window);
    scene.open();
    let body = scene.popover.first_child().unwrap().compute_bounds(&scene.host.window).unwrap();
    let (x, y) = (f64::from(body.x() + body.width() / 2.0), f64::from(body.y() + body.height()));
    scene.press((x, y - 2.0));
    assert!(scene.popover.get_visible());
    scene.press((x, y + 15.0));
    assert!(!scene.popover.get_visible());
    gtk::style_context_remove_provider_for_display(&scene.popover.display(), &provider);
}

pub fn the_handlers_go_with_the_popover() {
    let mut scene = scene(false);
    scene.host.has_forward.set(true);
    scene.gesture().unwrap().emit_by_name::<()>("released", &[&1i32, &1.0, &1.0]);
    assert_eq!(scene.host.take_log(), "release");
    scene.host.has_forward.set(false);
    scene.gesture().unwrap().emit_by_name::<()>("released", &[&1i32, &1.0, &1.0]);
    assert_eq!(scene.host.take_log(), "");
    let gesture = scene.gesture().unwrap().downgrade();
    scene.open();
    scene.popover.unparent();
    assert!(scene.gesture().is_none());
    let popover = std::mem::take(&mut scene.popover).downgrade();
    settle(&scene.host.window);
    assert!(gesture.upgrade().is_none() && popover.upgrade().is_none(), "the popover stays in memory");
    scene.host.window.notify("is-active");
}

pub fn the_window_handlers_go_with_the_popover() {
    let window = gtk::Window::new();
    let handlers = || {
        let signals = [("notify", Some("is-active")), ("unmap", None), ("close-request", None)];
        signals.map(|(signal, detail)| {
            let signal = glib::subclass::SignalId::lookup(signal, gtk::Window::static_type()).unwrap();
            glib::signal::signal_has_handler_pending(&window, signal, detail.map(glib::Quark::from_str), true)
        })
    };
    let (anchor, popover) = (gtk::Button::new(), gtk::Popover::new());
    window.set_child(Some(&anchor));
    popover.set_parent(&anchor);
    assert_eq!(handlers(), [false; 3]);
    non_autohide_popover(&window, &popover, &anchor);
    assert_eq!(handlers(), [true; 3]);
    popover.unparent();
    assert_eq!(handlers(), [false; 3]);
    window.destroy();
}

pub fn every_dropdown_and_combo_row_has_no_grab() {
    let host = Host::new(&[], (400, 300));
    let names = ["One", "Two", "Three"];
    let choices: [gtk::Widget; 2] = [
        gtk::DropDown::from_strings(&names).upcast(),
        adw::ComboRow::builder().title("Choice").model(&gtk::StringList::new(&names)).build().upcast(),
    ];
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    choices.iter().for_each(|choice| content.append(choice));
    host.window.set_child(Some(&content));
    choices.iter().for_each(|choice| non_autohide_choice(&host.window, choice));
    host.window.present();
    activate(&host.window);
    settle(&host.window);
    for choice in &choices {
        let popovers = popovers(choice);
        assert_eq!(popovers.len(), 1);
        assert!(!popovers[0].is_autohide());
        popovers[0].popup();
        settle(&host.window);
        assert!(popovers[0].is_mapped());
        let other = leave(&host.window);
        assert!(!popovers[0].get_visible());
        other.destroy();
        activate(&host.window);
    }
    host.window.destroy();
}

fn popovers(widget: &gtk::Widget) -> Vec<gtk::Popover> {
    let (mut found, mut next) = (Vec::new(), widget.first_child());
    while let Some(child) = next {
        next = child.next_sibling();
        match child.downcast::<gtk::Popover>() {
            Ok(popover) => found.push(popover),
            Err(child) => found.extend(popovers(&child)),
        }
    }
    found
}

pub fn the_hook_sees_each_popover_until_it_ends() {
    let scene = scene(false);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let changes = seen.clone();
    let hook = on_any_popover(move |popover, change| changes.borrow_mut().push((popover.clone(), change)));
    scene.open();
    scene.popover.popdown();
    let other = gtk::Popover::builder().child(&gtk::Label::new(Some("Another"))).build();
    other.set_parent(&scene.outside);
    other.popup();
    let popover = &scene.popover;
    let expected = [(popover, PopoverChange::Map), (popover, PopoverChange::Unmap), (&other, PopoverChange::Map)];
    assert_eq!(*seen.borrow(), expected.map(|(popover, change)| (popover.clone(), change)));
    let weak = Rc::downgrade(&seen);
    drop((hook, seen));
    assert!(weak.upgrade().is_none(), "the hook stays in memory");
    other.popdown();
    other.unparent();
}

pub fn popovers_close_once_when_the_window_stays_inactive() {
    let host = Host::new(&[], (200, 100));
    host.window.present();
    settle(&host.window);
    let (timer, seen) = (InactiveTimer::default(), Rc::new(RefCell::new(0)));
    let close = || {
        let seen = seen.clone();
        move || *seen.borrow_mut() += 1
    };
    // An active window closes nothing and does not start the wait.
    activate(&host.window);
    timer.close_popovers_when_inactive(&host.window, close());
    let other = leave(&host.window);
    let start = Instant::now();
    timer.close_popovers_when_inactive(&host.window, close());
    timer.close_popovers_when_inactive(&host.window, close());
    assert_eq!(*seen.borrow(), 0);
    wait_until(|| *seen.borrow() == 1);
    assert!(start.elapsed().as_millis() >= 100);
    // The end of the wait allows the next one.
    timer.close_popovers_when_inactive(&host.window, close());
    wait_until(|| *seen.borrow() == 2);
    // A window that is active again keeps its popovers.
    timer.close_popovers_when_inactive(&host.window, close());
    activate(&host.window);
    let end = Instant::now();
    wait_until(|| end.elapsed().as_millis() > 200);
    assert_eq!(*seen.borrow(), 2);
    let other_again = leave(&host.window);
    other.destroy();
    // A window that is gone closes nothing.
    timer.close_popovers_when_inactive(&host.window, close());
    host.window.destroy();
    drop(host);
    let end = Instant::now();
    wait_until(|| end.elapsed().as_millis() > 200);
    assert_eq!(*seen.borrow(), 2);
    other_again.destroy();
    assert_eq!(event_point(&gtk::Popover::new(), None), (-1.0, -1.0));
}
