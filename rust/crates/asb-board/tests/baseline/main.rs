mod activity;
mod activity_window;
mod cards;
mod preferences;
// The names of the buckets are in the local time, which only Unix takes from `TZ`.
#[cfg(unix)]
mod message_strip;
mod py;
mod row;
mod text;
mod ui;
mod usage_parts;
mod window;
