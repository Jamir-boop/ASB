//! The Messages window without widgets: its CSS, the open thread with its way back, and the texts of the thread head.

use std::fmt::Write;

use super::buckets::{message_bucket_end, message_buckets, message_time_name};
use super::status_colors::{message_block_surface, message_status_color, message_status_text_color, status_text_on};
use super::strip::StripState;
use super::threads::{Thread, message_status_head, message_thread};
use super::{MESSAGE_THREAD_LIMIT, MessagesReply, MessagesView, Status};
use crate::logic::activity_css::guarded_machine_hue;
use crate::logic::activity_text::{ActivityPalette, MACHINE_HUES, MESSAGE_PERIODS};
use crate::logic::cards::actions::quote;
use crate::logic::py;
use crate::logic::row::BadReply;

/// The newest messages that the engine gives for one thread
pub const MESSAGE_THREAD_MAX: usize = 600;

/// Between a new period and its first reply, 1.26.0 fails in each part that needs the reply. What the window shows then stays the same here.
pub fn no_reply() -> BadReply {
    BadReply("AttributeError: 'NoneType' object has no attribute 'get'".into())
}

/// A size of the design at a text scale, in whole px
pub fn px(scale: f64, size: i32) -> i32 {
    py::round_half_even(scale * f64::from(size)) as i32
}

/// The conditions of the two stacked layouts: with two columns, and with one
pub fn breakpoints(scale: f64) -> [String; 2] {
    [899, 639].map(|width| format!("max-width: {}px", px(scale, width)))
}

/// The rules of the Messages window after the shared rules of the activity windows
pub fn palette_css(scope: &str, scale: f64, palette: &ActivityPalette) -> String {
    let mut css = String::new();
    let surfaces: Vec<_> = (0..MACHINE_HUES.len())
        .map(|index| message_block_surface(palette, &guarded_machine_hue(palette, index)))
        .collect();
    for (index, surface) in surfaces.iter().enumerate() {
        let _ = writeln!(css, "{scope} .asb-msg-bg-{index} {{ background: {surface}; }}");
    }
    for status in Status::ALL {
        let id = status.id();
        let fill = message_status_color(palette, status);
        let text = message_status_text_color(palette, status);
        let word = status_text_on(palette, status, &palette.win);
        let _ = writeln!(css, "{scope} .asb-msg-sw-{id} {{ background: {fill}; }}");
        let _ = writeln!(css, "{scope} .asb-msg-stt-{id} {{ color: {text}; }}");
        let _ = writeln!(css, "{scope} .asb-msg-stw-{id} {{ color: {word}; }}");
    }
    for (index, surface) in surfaces.iter().enumerate() {
        for status in Status::ALL {
            let (id, word) = (status.id(), status_text_on(palette, status, surface));
            let _ = writeln!(css, "{scope} .asb-msg-bg-{index} .asb-msg-stw-{id} {{ color: {word}; }}");
        }
    }
    let ActivityPalette { win, divider, rule, text, accent, dim, .. } = palette;
    let failed = message_status_color(palette, Status::NotSent);
    let failure_text = status_text_on(palette, Status::NotSent, win);
    let size = |n: f64| format!("{}px", py::format_general(n * scale));
    let _ = write!(
        css,
        r#"
{scope} asb-message-proxy {{ outline: none; }}
{scope} .asb-msg-small {{ font-size: {p12}; }}
{scope} .asb-msg-tiny {{ font-size: {p11}; }}
{scope} .asb-msg-ledger {{ background: {win}; }}
{scope} .asb-msg-ledger.asb-msg-edge {{ border-left: 1px solid {divider}; }}
{scope} .asb-msg-stats {{ padding: 16px 18px 28px; }}
{scope} .asb-msg-top {{ padding: 16px 18px 0; }}
{scope} .asb-msg-section-rule {{ margin-top: 18px; padding-top: 18px; border-top: 1px solid {rule}; }}
{scope} .asb-msg-h2 {{ font-size: {p13}; font-weight: 600; margin-bottom: 6px; }}
{scope} .asb-msg-total {{ font-feature-settings: "tnum"; font-size: {p30}; font-weight: 600; min-height: {p42}; }}
{scope} .asb-msg-notsent {{ color: {failed}; min-height: 0; padding: 0 4px; border-radius: 4px; outline: none; }}
{scope} .asb-msg-notsent:hover {{ background: alpha({text}, .06); }}
{scope} .asb-msg-notsent:focus-visible {{ outline: 2px solid {accent}; outline-offset: 0; }}
{scope} .asb-msg-notsent label {{ font-size: {p13}; font-weight: 600; }}
{scope} .asb-msg-swatch {{ min-width: {p8}; min-height: {p8}; border-radius: 2px; }}
{scope} .asb-msg-lrow {{ min-height: {p26}; }}
{scope} .asb-msg-dot {{ min-width: {p7}; min-height: {p7}; }}
{scope} .asb-msg-dot.asb-activity-hollow {{ min-width: {p4}; min-height: {p4}; border-width: {p15half}; }}
{scope} .asb-msg-legend {{ min-height: 0; padding: 0; border-radius: 4px; }}
{scope} .asb-msg-legend:hover {{ background: alpha({text}, .06); }}
{scope} .asb-msg-legend label {{ font-weight: normal; }}
{scope} .asb-msg-cell {{ min-height: {p24}; padding: 0 4px; border-top: 1px solid {rule}; font-feature-settings: "tnum"; font-size: {p12}; }}
{scope} .asb-msg-head {{ min-height: {p24}; padding: 0 4px; }}
{scope} .asb-msg-head.asb-msg-row-head {{ padding-left: 0; }}
{scope} .asb-msg-head.asb-msg-row-head.asb-msg-ruled {{ border-top: 1px solid {rule}; }}
{scope} .asb-msg-recent {{ min-height: {p24}; padding: 0; border-radius: 4px; font-size: {p12}; }}
{scope} .asb-msg-recent:hover {{ background: alpha({text}, .06); }}
{scope} .asb-msg-recent label {{ font-weight: normal; font-size: {p12}; }}
{scope} .asb-msg-thead {{ background: {win}; border-bottom: 2px solid {accent}; padding: 16px 18px 10px; }}
{scope} .asb-msg-back {{ min-width: 28px; min-height: {p28}; padding: 0; }}
{scope} .asb-msg-route {{ font-size: {p13}; font-weight: 600; min-height: {p28}; }}
{scope} .asb-msg-tlist {{ padding: 0 18px {p16}; }}
{scope} .asb-msg-tmore {{ margin-top: 10px; }}
{scope} .asb-msg-tmore label {{ font-size: {p11}; }}
{scope} .asb-msg-older {{ min-height: 0; padding: 2px 8px; font-size: {p11}; }}
{scope} .asb-msg-tday {{ font-size: {p11}; margin: 10px 0 6px; }}
{scope} .asb-msg-block {{ padding: 6px 9px; border-radius: 6px; margin-top: 10px; }}
{scope} .asb-msg-block.asb-msg-run {{ margin-top: 2px; }}
{scope} .asb-msg-block.asb-msg-failed {{ border: 1px solid {failed}; padding: 5px 8px; }}
{scope} .asb-msg-block.asb-msg-first {{ margin-top: 0; }}
{scope} .asb-msg-block.asb-msg-hl {{ outline: 1px solid {accent}; outline-offset: 0; }}
{scope} .asb-msg-who {{ font-size: {p11}; font-weight: 600; color: {text}; }}
{scope} .asb-msg-body {{ font-size: {p13}; }}
{scope} .asb-msg-body.asb-msg-notext {{ font-style: italic; }}
{scope} .asb-msg-reader {{ padding: 0 16px 10px; background: {win}; }}
{scope} .asb-msg-c-route {{ font-size: {p13}; font-weight: 600; }}
{scope} .asb-msg-c-name {{ font-size: {p15}; font-weight: 600; }}
{scope} .asb-msg-c-num {{ font-feature-settings: "tnum"; font-size: {p18}; }}
{scope} .asb-msg-c-dir {{ font-feature-settings: "tnum"; font-size: {p14}; }}
{scope} .asb-msg-c-fail {{ font-size: {p12}; color: {failure_text}; }}
{scope} .asb-msg-empty-title {{ font-size: {p20}; font-weight: 700; }}
{scope} .asb-msg-empty-title.asb-msg-large {{ font-size: {p26}; }}
{scope} .asb-msg-busy {{ min-height: {p26}; }}
{scope} .asb-msg-ledger-row label {{ color: {text}; opacity: 1; }}
{scope} .asb-msg-ledger-row label.asb-dim {{ color: {dim}; opacity: 1; }}
{scope} .asb-msg-ledger-row.asb-msg-notsent label {{ color: {failed}; }}
{scope} .asb-msg-ledger-row {{ opacity: 1; }}
{scope} .asb-msg-ledger-row.asb-msg-recent {{ min-height: {p26}; }}
{scope} .asb-msg-busy-fail {{ min-height: {p11}; }}
{scope} .asb-msg-ledger-row .asb-msg-busy-fail label {{ font-size: {p11}; color: {dim}; }}
{scope} asb-message-strip {{ outline: none; }}
{scope} .asb-msg-route-link {{ min-height: 0; padding: 0; border-radius: 4px; outline: none; }}
{scope} .asb-msg-route-link:focus-visible {{ outline: 2px solid {accent}; outline-offset: 2px; }}
{scope} .asb-msg-route-link:hover label {{ text-decoration-line: underline; text-decoration-color: {text}; }}
{scope} .asb-msg-sticky-day {{ font-size: {p11}; color: {dim}; background: {win}; padding: 6px 0;
  border-bottom: 1px solid {divider}; }}
{scope} .asb-msg-head-tip {{ font-size: {p12}; }}
"#,
        p11 = size(11.0),
        p12 = size(12.0),
        p13 = size(13.0),
        p14 = size(14.0),
        p15 = size(15.0),
        p16 = size(16.0),
        p18 = size(18.0),
        p20 = size(20.0),
        p24 = size(24.0),
        p26 = size(26.0),
        p28 = size(28.0),
        p30 = size(30.0),
        p4 = size(4.0),
        p42 = size(42.0),
        p7 = size(7.0),
        p8 = size(8.0),
        p15half = size(1.5)
    );
    css
}

/// `24 hours`, or no text for an unknown period
pub fn period_name(key: &str) -> &'static str {
    MESSAGE_PERIODS.iter().find(|(known, _)| *known == key).map_or("", |(_, name)| name)
}

pub fn seat_title<'a>(view: &'a MessagesView, id: &str) -> &'a str {
    let title = view.seats.get(id).map(|seat| seat.title.as_str());
    title.filter(|title| !title.is_empty()).unwrap_or("Unlisted sessions")
}

/// The sessions of an open pair or session thread: they have a seat at the table, also with few messages.
pub fn selected_ids(thread: Option<&Thread>) -> Vec<String> {
    match thread {
        Some(Thread::Pair((first, second))) => vec![first.clone(), second.clone()],
        Some(Thread::Session(id)) => vec![id.clone()],
        _ => Vec::new(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpenThread {
    pub thread: Thread,
    /// The title of a session that the reply can be without
    pub title: String,
    /// The message that the list scrolls to
    pub target: Option<String>,
    /// How many messages the list asks for
    pub limit: usize,
}

impl OpenThread {
    pub fn new(thread: Thread, title: String, target: Option<String>) -> Self {
        Self { thread, title, target, limit: MESSAGE_THREAD_LIMIT }
    }

    /// A session with no message in the period: the engine has no thread for it.
    pub fn is_missing(&self, view: &MessagesView) -> bool {
        matches!(&self.thread, Thread::Session(id) if !view.seats.contains_key(id))
    }

    /// The route of the messages in a period
    pub fn route(&self, period: &str) -> String {
        let query = match &self.thread {
            Thread::Pair((first, second)) => format!("a={}&b={}", quote(first), quote(second)),
            Thread::Session(id) => format!("seat={}", quote(id)),
            Thread::All => "all=1".into(),
            Thread::Status(status) => format!("status={}", status.id()),
            Thread::Time(start, end) => format!("all=1&from={}&to={}", *start as i64, *end as i64),
        };
        let mut route = format!("/api/activity/thread?period={}&{query}", quote(period));
        if self.limit != MESSAGE_THREAD_LIMIT {
            let _ = write!(route, "&limit={}", self.limit);
        }
        route
    }

    pub fn ask_for_older(&mut self) {
        self.limit = (self.limit + MESSAGE_THREAD_LIMIT).min(MESSAGE_THREAD_MAX);
    }
}

/// Where a reader was in a list
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// The first message in view and the ones after it: the first of them that is still there keeps the place.
    pub ids: Vec<String>,
    /// The top of the first one in the view
    pub y: f64,
}

/// A thread below the open one
#[derive(Clone, Debug)]
pub struct History {
    pub open: OpenThread,
    pub place: Option<Place>,
    /// The scroll of the stacked page
    pub outer: f64,
}

#[derive(Default)]
pub struct Navigation {
    pub current: Option<OpenThread>,
    pub stack: Vec<History>,
    /// The place that the next list gets back
    pub restore: Option<Place>,
    /// Changes with each opened thread, so a late reply of an older one does not count
    pub generation: u64,
}

impl Navigation {
    /// The thread that is open goes on the stack, but not for the same thread again, or when the next one replaces it.
    pub fn open(&mut self, next: OpenThread, replaces: bool, place: Option<Place>, outer: f64) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(open) = self.current.take()
            && open.thread != next.thread
            && !replaces
        {
            self.stack.push(History { open, place, outer });
        }
        self.current = Some(next);
    }

    /// Opens the last thread of the stack at the place of the reader, and gives the scroll of the stacked page.
    pub fn back(&mut self) -> Option<f64> {
        let History { mut open, place, outer } = self.stack.pop()?;
        self.generation = self.generation.wrapping_add(1);
        self.restore = place;
        if let Some(id) = self.restore.as_ref().and_then(|place| place.ids.first()) {
            open.target = Some(id.clone());
        }
        self.current = Some(open);
        Some(outer)
    }

    pub fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.current = None;
    }

    /// A time thread is open or on the stack.
    pub fn has_time(&self) -> bool {
        let below = self.stack.iter().map(|history| &history.open);
        self.current.iter().chain(below).any(|open| matches!(open.thread, Thread::Time(..)))
    }
}

/// The texts over the messages of a thread
pub struct Head {
    pub route: String,
    pub tooltip: String,
    /// The sentence of a status thread. A no-break space keeps the first two words of each sentence together.
    pub tip: String,
    /// `Back to All messages`
    pub back: String,
    /// The counts as Pango markup
    pub markup: String,
}

fn back_name(previous: Option<&Thread>, view: &MessagesView) -> Result<String, BadReply> {
    Ok(match previous {
        None => "the overview".into(),
        Some(Thread::All) => "All messages".into(),
        Some(Thread::Status(status)) => status.label().into(),
        Some(Thread::Time(start, end)) => message_time_name((*start, *end), None, true)?,
        Some(Thread::Session(id)) => seat_title(view, id).into(),
        Some(Thread::Pair((first, second))) => {
            format!("{} ⇄ {}", seat_title(view, first), seat_title(view, second))
        }
    })
}

/// The counts with the not-sent part in its color. As in 1.26.0, a number with a comma gets no color.
fn counts_markup(counts: &str, color: &str) -> String {
    // Two directions stand in one line, or each in its own.
    let has_directions = counts.contains("   ");
    let parts = counts.split("   ").map(|part| {
        let failed = part.split_once(" · ").filter(|(_, failed)| {
            let number = failed.strip_suffix(" not sent");
            number.is_some_and(|number| number.bytes().all(|byte| byte.is_ascii_digit()))
        });
        let text = match failed {
            Some((sent, failed)) => format!("{sent} · <span foreground=\"{color}\">{failed}</span>"),
            None => part.into(),
        };
        if has_directions { format!("<span allow_breaks=\"false\">{text}</span>") } else { text }
    });
    parts.collect::<Vec<_>>().join("   ")
}

/// `previous` is the thread that Back opens. `color` is the text color of `not sent`.
pub fn thread_head(
    open: &OpenThread,
    previous: Option<&Thread>,
    reply: &MessagesReply,
    view: &MessagesView,
    period: &str,
    color: &str,
) -> Result<Head, BadReply> {
    let header = message_thread(&reply.messages, &view.seats, &open.thread, reply.now_ms)?;
    let mut route = if open.is_missing(view) && !open.title.is_empty() { open.title.clone() } else { header.route };
    if matches!(open.thread, Thread::All | Thread::Status(_)) {
        let _ = write!(route, " · {}", period_name(period));
    }
    let sentence = match open.thread {
        Thread::Status(status) => message_status_head(status, header.total),
        _ => "",
    };
    let tip = sentence.split(". ").map(|part| part.replacen(' ', "\u{a0}", 1)).collect::<Vec<_>>().join(". ");
    Ok(Head {
        tooltip: if sentence.is_empty() { route.clone() } else { sentence.into() },
        route,
        tip,
        back: format!("Back to {}", back_name(previous, view)?),
        markup: counts_markup(&header.counts, color),
    })
}

/// The thread of an hour or a day of the count strip. `None` for one with no message.
pub fn time_thread(reply: &MessagesReply, index: usize) -> Result<Option<Thread>, BadReply> {
    let Some(&start) = reply.starts.get(index) else { return Ok(None) };
    if message_buckets(reply)[index].count == 0 {
        return Ok(None);
    }
    let end = match reply.starts.get(index + 1) {
        Some(end) => *end,
        None => message_bucket_end(reply)?.unwrap_or(start),
    };
    Ok(Some(Thread::Time(start.trunc(), end.trunc())))
}

/// The buckets with messages before and after the open one
pub fn time_steps(strip: &StripState) -> [Option<usize>; 2] {
    let Some(open) = strip.open else { return [None, None] };
    let mut full = strip.buckets.iter().enumerate().filter_map(|(index, bucket)| (bucket.count > 0).then_some(index));
    [full.clone().rfind(|index| *index < open), full.find(|index| *index > open)]
}

/// The tooltip and the accessible name of a step button
pub fn step_text(strip: &StripState, index: Option<usize>, is_up: bool) -> Result<(String, String), BadReply> {
    let unit = if strip.unit == "hour" { "hour" } else { "day" };
    let (side, keys, edge) = if is_up { ("Previous", "Alt+Up", "earlier") } else { ("Next", "Alt+Down", "later") };
    let Some(index) = index else {
        let text = format!("No {edge} {unit} with messages");
        return Ok((text.clone(), text));
    };
    let tip = strip.tip(index)?;
    Ok((format!("{tip} ({keys})"), format!("{side} {unit}: {}", tip.replacen(": ", ", ", 1))))
}
