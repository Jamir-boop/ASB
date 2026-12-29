//! The center of the round table without widgets: its lines in each state, and the widths that fit them into the disc.

use super::buckets::message_time_name;
use super::round_table::HighlightState;
use super::threads::{End, Thread, message_end_title, message_next_period, message_status_label, message_thread};
use super::window::{no_reply, period_name, seat_title};
use super::{Message, MessagesReply, MessagesView, Pair, Seat, Status, message_app};
use crate::logic::activity_text::{activity_app_label, format_count, message_time};
use crate::logic::row::BadReply;

/// A line of the center, from the top
#[derive(Debug, PartialEq)]
pub enum Line {
    Text {
        text: String,
        class: &'static str,
        is_dim: bool,
    },
    /// Two names with an arrow between them
    Route(String),
    /// The name of a thread, with the icon of its status
    Head(String, Option<Status>),
    Figures([Figure; 2]),
    Newest {
        when: String,
        label: String,
        status: Status,
    },
    /// `MESSAGE_CENTER_HINT`
    Hint,
    EmptyIcon {
        is_large: bool,
    },
    EmptyTitle {
        text: String,
        is_large: bool,
    },
    EmptyHint,
    /// The button that shows a longer period
    Period {
        text: String,
        period: &'static str,
    },
}

/// A number under its name
#[derive(Debug, PartialEq)]
pub struct Figure {
    pub name: &'static str,
    pub count: String,
    /// `3 not sent`
    pub failed: Option<String>,
}

fn text(text: impl Into<String>, class: &'static str) -> Line {
    Line::Text { text: text.into(), class, is_dim: false }
}

fn dim_text(text: impl Into<String>, class: &'static str) -> Line {
    Line::Text { text: text.into(), class, is_dim: true }
}

fn figure(name: &'static str, count: usize, not_sent: usize) -> Figure {
    Figure { name, count: format_count(count), failed: failure(not_sent) }
}

fn failure(count: usize) -> Option<String> {
    (count > 0).then(|| format!("{} not sent", format_count(count)))
}

/// What the center reads
pub struct Center<'a> {
    pub view: &'a MessagesView,
    /// `None` between a new period and its first reply
    pub reply: Option<&'a MessagesReply>,
    pub period: &'a str,
    /// The time of this PC
    pub clock_ms: f64,
    /// A disc of 520 px or more across gets the larger icon and title.
    pub is_large: bool,
}

impl Center<'_> {
    /// An open thread owns the center. Then come the chord and the seat under the pointer or the keyboard, the newest message, and the empty page.
    /// An error keeps the lines before it, as in 1.26.0.
    pub fn add_lines(
        &self,
        thread: Option<&Thread>,
        state: &HighlightState,
        lines: &mut Vec<Line>,
    ) -> Result<(), BadReply> {
        let (chord, seat) = match thread {
            Some(Thread::All) => {
                let head = message_thread(&self.reply()?.messages, &self.view.seats, &Thread::All, None)?;
                lines.extend([Line::Head(head.route, None), text(head.counts, "asb-msg-small")]);
                return Ok(());
            }
            Some(Thread::Time(start, end)) => return self.add_time(*start, *end, lines),
            Some(Thread::Status(status)) => {
                lines.extend(self.status(*status));
                return Ok(());
            }
            Some(Thread::Session(id)) => (None, Some(id)),
            Some(Thread::Pair(key)) => (Some(key), None),
            None => (state.chord.as_ref(), state.seat.as_ref()),
        };
        if let Some(pair) = chord.and_then(|key| self.view.pair(key)) {
            lines.extend(self.pair(pair));
            return Ok(());
        }
        if let Some((id, seat)) =
            seat.and_then(|id| Some((id, self.view.seats.get(id)?))).filter(|(id, _)| !id.is_empty())
        {
            return self.add_session(id, seat, lines);
        }
        match self.view.recent.first() {
            Some(message) => self.add_newest(message, lines),
            None => {
                lines.extend(self.empty());
                Ok(())
            }
        }
    }

    fn reply(&self) -> Result<&MessagesReply, BadReply> {
        self.reply.ok_or_else(no_reply)
    }

    fn add_time(&self, start: f64, end: f64, lines: &mut Vec<Line>) -> Result<(), BadReply> {
        let reply = self.reply()?;
        let is_inside = |message: &&Message| start <= message.at_ms && message.at_ms < end;
        let messages: Vec<Message> = reply.messages.iter().filter(is_inside).cloned().collect();
        let name = message_time_name((start, end), reply.now_ms, true)?;
        let counts = message_thread(&messages, &self.view.seats, &Thread::All, None)?.counts;
        lines.extend([Line::Head(name, None), text(counts, "asb-msg-small")]);
        Ok(())
    }

    fn status(&self, status: Status) -> Vec<Line> {
        let index = status as usize;
        let pairs = self.view.pairs.iter().filter(|pair| pair.by_status[index] > 0).count();
        let figures = [figure("Messages", self.view.by_status[index], 0), figure("Pairs", pairs, 0)];
        vec![Line::Head(status.label().into(), Some(status)), Line::Figures(figures)]
    }

    fn pair(&self, pair: &Pair) -> Vec<Line> {
        let [first, second] = [&pair.key.0, &pair.key.1].map(|id| seat_title(self.view, id));
        let mut lines = vec![Line::Route(format!("{first} ⇄\u{a0}{second}"))];
        let directions = [("→", pair.forward, pair.not_sent_forward), ("←", pair.back, pair.not_sent_back)];
        for (arrow, count, not_sent) in directions {
            // As in 1.26.0, these two counts have no comma.
            lines.push(text(format!("{arrow} {count}"), "asb-msg-c-dir"));
            lines.extend(failure(not_sent).map(|failed| text(failed, "asb-msg-c-fail")));
        }
        lines
    }

    fn add_session(&self, id: &str, seat: &Seat, lines: &mut Vec<Line>) -> Result<(), BadReply> {
        let view = self.view;
        let machine = view.machines.iter().find(|machine| Some(&machine.id) == seat.machine_id.as_ref());
        let machine = machine.map_or("", |machine| &machine.name);
        let app = activity_app_label(message_app(Some(seat)));
        lines.push(text(seat_title(view, id), "asb-msg-c-name"));
        lines.push(dim_text(format!("{app} · {machine}"), "asb-msg-small"));
        let messages = &self.reply()?.messages;
        let not_sent = |end: fn(&Message) -> &String| {
            messages.iter().filter(|message| message.status == Status::NotSent && end(message) == id).count()
        };
        let counts = view.counts.get(id).copied().unwrap_or_default();
        lines.push(Line::Figures([
            figure("Outgoing", counts.sent, not_sent(|message| &message.from)),
            figure("Incoming", counts.received, not_sent(|message| &message.to)),
        ]));
        Ok(())
    }

    fn add_newest(&self, message: &Message, lines: &mut Vec<Line>) -> Result<(), BadReply> {
        let view = self.view;
        let title = |end| message_end_title(message, end, &view.seats);
        lines.push(dim_text("Newest message", "asb-msg-tiny"));
        lines.push(Line::Route(format!("{} →\u{a0}{}", title(End::From), title(End::To))));
        let now_ms = self.reply()?.now_ms.filter(|time| *time != 0.0).unwrap_or(self.clock_ms);
        lines.push(Line::Newest {
            when: message_time(message.at_ms, now_ms, self.period)?,
            label: message_status_label(message, &view.seats, &view.machines),
            status: message.status,
        });
        lines.push(Line::Hint);
        Ok(())
    }

    fn empty(&self) -> Vec<Line> {
        let is_large = self.is_large;
        let title = format!("No messages in the last {}", period_name(self.period));
        let next = message_next_period(self.period)
            .map(|period| Line::Period { text: format!("Show the last {}", period_name(period)), period });
        let lines = [Line::EmptyIcon { is_large }, Line::EmptyTitle { text: title, is_large }, Line::EmptyHint];
        lines.into_iter().chain(next).collect()
    }
}

/// The form of a route that does not fit: it breaks before its first arrow.
pub fn broken_route(route: &str) -> String {
    let arrow = [" →", " ⇄"].iter().filter_map(|arrow| route.find(arrow)).min();
    arrow.map_or_else(|| route.into(), |at| format!("{}\n{}", &route[..at], &route[at + 1..]))
}

/// The disc and the lines in it
pub struct Disc {
    pub radius: f64,
    pub scale: f64,
    pub is_empty: bool,
    /// The space between two lines
    pub gap: i32,
    pub lines: usize,
    /// The line of the empty page that goes nearer to the edge
    pub empty_hint: Option<usize>,
}

impl Disc {
    /// The width of the disc at the height of each line, and if each line fits. `measure` gives the smallest width and the height of each line at
    /// these widths. A narrower line can get higher and move the other ones, so each round measures at the widths of the one before.
    pub fn fit(&self, mut measure: impl FnMut(&[f64]) -> Vec<(i32, i32)>) -> (Vec<f64>, bool) {
        let radius = self.radius - if self.is_empty { 12.0 * self.scale } else { 0.0 };
        let mut widths = vec![2.0 * radius * 0.8 - 16.0; self.lines];
        let mut is_whole = true;
        for _ in 0..4 {
            let sizes = measure(&widths);
            let gaps = f64::from(self.gap) * self.lines.saturating_sub(1) as f64;
            let height = sizes.iter().map(|(_, height)| f64::from(*height)).sum::<f64>() + gaps;
            let mut top = -height / 2.0;
            is_whole = true;
            for (index, (smallest, height)) in sizes.into_iter().enumerate() {
                let far = top.abs().max((top + f64::from(height)).abs());
                let (radius, inset) =
                    if self.empty_hint == Some(index) { (self.radius, 24.0 * self.scale) } else { (radius, 16.0) };
                let chord = if far < radius { 2.0 * (radius * radius - far * far).sqrt() - inset } else { 0.0 };
                widths[index] = chord.max(1.0);
                is_whole &= chord >= f64::from(smallest);
                top += f64::from(height + self.gap);
            }
        }
        (widths, is_whole)
    }
}
