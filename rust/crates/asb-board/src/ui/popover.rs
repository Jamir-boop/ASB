//! Popovers with no autohide. They take no X11 grab, so another app gets its focus and keys while one is open.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib, graphene};

use super::callback::{guard, when_idle};
use super::host;
use crate::logic::cards::INACTIVE_POPOVER_MS;

/// True when a press at (x, y) in window coordinates belongs to the popover: it came on the popover's own surface, or it is
/// inside the visible body (the `contents` node; the shadow margin around it is outside), or the popover has no layout yet.
/// A press on the window surface that belongs to the popover is claimed, so no widget under it gets it.
fn popover_press_inside(
    gesture: &gtk::GestureClick,
    point: &graphene::Point,
    window: &gtk::Window,
    popover: &gtk::Popover,
) -> bool {
    let surface = gesture.current_event().and_then(|event| event.surface());
    if popover.width() != 0 && surface != popover.surface() {
        let mut body = popover.first_child();
        while let Some(child) = body.take_if(|child| child.css_name() != "contents") {
            body = child.next_sibling();
        }
        let bounds = body.as_ref().unwrap_or(popover.upcast_ref()).compute_bounds(window);
        if !bounds.is_some_and(|bounds| bounds.contains_point(point)) {
            return false;
        }
    }
    // Before the popup surface maps, a press in its place must not reach a widget under it.
    if surface.is_some() && surface == window.surface() {
        gesture.set_state(gtk::EventSequenceState::Claimed);
    }
    true
}

fn popover_outside_press(
    gesture: &gtk::GestureClick,
    (x, y): (f64, f64),
    window: &gtk::Window,
    popover: &gtk::Popover,
    anchor: Option<&gtk::Widget>,
) {
    if !popover.get_visible() {
        return;
    }
    // After a widget under a still pointer hides, GTK 4 picks the new pointer target on the window with the popover's
    // surface coordinates, so the next press goes to a board widget; it belongs to the popover.
    if let (Some(host), Some(event)) = (host::of_window(window), gesture.current_event())
        && host.is_panel_misrouted(popover)
        && event.surface() == popover.surface()
    {
        gesture.set_state(gtk::EventSequenceState::Claimed);
        host.panel_press(popover, &event);
        return;
    }
    let point = graphene::Point::new(x as f32, y as f32);
    // A button toggles its popover itself.
    let is_on_button = |anchor: &gtk::Widget| {
        (anchor.is::<gtk::Button>()
            || anchor.is::<gtk::MenuButton>()
            || anchor.is::<gtk::DropDown>()
            || anchor.is::<adw::ComboRow>())
            && anchor.compute_bounds(window).is_some_and(|bounds| bounds.contains_point(&point))
    };
    if !anchor.is_some_and(is_on_button) && !popover_press_inside(gesture, &point, window, popover) {
        popover.popdown();
    }
}

/// Close without an X11 grab, so another app gets its focus and keys.
pub fn non_autohide_popover(
    window: &impl IsA<gtk::Window>,
    popover: &impl IsA<gtk::Popover>,
    anchor: &impl IsA<gtk::Widget>,
) {
    let (window, popover) = (window.upcast_ref::<gtk::Window>(), popover.upcast_ref::<gtk::Popover>());
    popover.set_autohide(false);
    popover.connect_map(|popover| {
        popover.child_focus(gtk::DirectionType::TabForward);
    });
    if let Some(button) = anchor.dynamic_cast_ref::<gtk::MenuButton>() {
        button.set_focus_on_click(false);
    }
    let focus = gtk::EventControllerFocus::new();
    let weak_window = window.downgrade();
    focus.connect_leave(move |controller| {
        let window = weak_window.clone();
        let Some(popover) = controller.widget().and_downcast::<gtk::Popover>() else { return };
        // Arrow-key wrapping can leave and re-enter the panel in the same event.
        when_idle(&popover, move |popover| {
            let focus = window.upgrade().and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
            if popover.get_visible() && !focus.is_some_and(|focus| focus.is_ancestor(popover)) {
                popover.popdown();
            }
        });
    });
    popover.add_controller(focus);

    let press = gtk::GestureClick::builder().button(0).propagation_phase(gtk::PropagationPhase::Capture).build();
    let (weak_window, weak_popover) = (window.downgrade(), popover.downgrade());
    let both = move || Some((weak_window.upgrade()?, weak_popover.upgrade()?));
    let released = both.clone();
    let weak_anchor = anchor.upcast_ref::<gtk::Widget>().downgrade();
    press.connect_pressed(move |gesture, _, x, y| {
        guard((), || {
            if let Some((window, popover)) = both() {
                popover_outside_press(gesture, (x, y), &window, &popover, weak_anchor.upgrade().as_ref());
            }
        });
    });
    press.connect_released(move |gesture, _, _, _| {
        guard((), || {
            if let Some((window, popover)) = released()
                && let Some(host) = host::of_window(&window).filter(|host| host.has_panel_forward(&popover))
            {
                host.panel_release(&popover, gesture.current_event().as_ref());
            }
        });
    });
    window.add_controller(press.clone());

    let popdown = popover.downgrade();
    let popdown = move || {
        if let Some(popover) = popdown.upgrade() {
            popover.popdown();
        }
    };
    let (unmapped, closed) = (popdown.clone(), popdown.clone());
    let handlers = [
        window.connect_is_active_notify(move |window| {
            if !window.is_active() {
                popdown();
            }
        }),
        window.connect_unmap(move |_| unmapped()),
        window.connect_close_request(move |_| {
            closed();
            glib::Propagation::Proceed
        }),
    ];
    // Row panels are short lived; do not keep them through the window's handlers.
    let on_window = Cell::new(Some((window.downgrade(), press.downgrade(), handlers)));
    popover.connect_parent_notify(move |popover| {
        if popover.parent().is_some() {
            return;
        }
        if let Some((window, press, handlers)) = on_window.take()
            && let Some(window) = window.upgrade()
        {
            handlers.into_iter().for_each(|handler| window.disconnect(handler));
            if let Some(press) = press.upgrade() {
                window.remove_controller(&press);
            }
        }
    });
}

/// Keep the native choice widget and configure its internal popover.
pub fn non_autohide_choice(window: &impl IsA<gtk::Window>, choice: &impl IsA<gtk::Widget>) {
    fn configure(window: &gtk::Window, choice: &gtk::Widget, widget: &gtk::Widget) {
        let mut next = widget.first_child();
        while let Some(child) = next {
            match child.downcast_ref::<gtk::Popover>() {
                Some(popover) => non_autohide_popover(window, popover, choice),
                None => configure(window, choice, &child),
            }
            next = child.next_sibling();
        }
    }
    configure(window.upcast_ref(), choice.upcast_ref(), choice.upcast_ref());
}

/// The wait of one window before its popovers close
#[derive(Clone, Debug, Default)]
pub struct InactiveTimer(Rc<Cell<bool>>);

impl InactiveTimer {
    /// Run `close` when the window stays inactive. On X11 a popover is its own window: it would stay over the app that the user switched to.
    /// `close` also comes for a window that the user closed during the wait: it does nothing then.
    pub fn close_popovers_when_inactive(&self, window: &impl IsA<gtk::Window>, close: impl FnOnce() + 'static) {
        if window.is_active() || self.0.replace(true) {
            return;
        }
        let (is_waiting, window) = (self.0.clone(), window.upcast_ref::<gtk::Window>().downgrade());
        glib::timeout_add_local_once(Duration::from_millis(INACTIVE_POPOVER_MS.into()), move || {
            is_waiting.set(false);
            // A popover that takes the grab makes its window inactive for a moment.
            if window.upgrade().is_some_and(|window| !window.is_active()) {
                guard((), close);
            }
        });
    }
}

/// Where an event is in the coordinates of a popover. The place of no event is outside of it.
pub fn event_point(popover: &gtk::Popover, event: Option<&gdk::Event>) -> (f64, f64) {
    let Some(event) = event else { return (-1.0, -1.0) };
    let ((x, y), (left, top)) = (event.position().unwrap_or_default(), popover.surface_transform());
    (x - left, y - top)
}
