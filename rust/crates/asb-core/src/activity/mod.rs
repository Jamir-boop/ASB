//! The messages between the sessions of this machine and of its group (`src/activity-messages.mjs`, `src/claude-messages.mjs`), read-only.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

pub mod claude_messages;
pub mod messages;

/// `left - right` of two times that are no NaN: -0 and 0 are equal.
fn compare_times(left: f64, right: f64) -> Ordering {
    (left + 0.0).total_cmp(&(right + 0.0))
}

/// The part of an app source that the messages need.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivitySource {
    pub enabled: bool,
    pub provider: String,
    pub data_dir: String,
    /// Claude only: the transcript folder; empty for the one of the home folder.
    pub projects_dir: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    In,
    Out,
    /// Both rows of the message are on this machine.
    Both,
}

impl Direction {
    pub fn name(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Both => "both",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::In, Self::Out, Self::Both].into_iter().find(|direction| direction.name() == name)
    }
}

/// Contract 2.1: the status group of a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStatus {
    Accepted,
    Written,
    Held,
    NotSent,
    Unknown,
}

impl MessageStatus {
    pub const ALL: [Self; 5] = [Self::Accepted, Self::Written, Self::Held, Self::NotSent, Self::Unknown];

    pub fn name(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Written => "written",
            Self::Held => "held",
            Self::NotSent => "not-sent",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.name() == name)
    }
}
