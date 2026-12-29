//! The ported tests of the baseline, one module for each baseline test file. One program for all of them keeps the link time short.

mod http;
mod http_certificates;
mod http_client;
mod http_server;
mod part_chat;
mod part_connector;
mod part_gateway;
mod part_group;
mod part_marks;
mod part_programs;
#[cfg(unix)]
mod part_relay;
#[cfg(windows)]
mod part_relay_windows;
mod part_rows;
mod part_server;
mod part_snapshot;
#[cfg(any(target_os = "linux", windows))]
#[path = "part_snapshot/live_watch.rs"]
mod part_snapshot_live_watch;
mod part_usage_service;
#[cfg(target_os = "linux")]
mod part_wiring;
mod runtime;

#[allow(dead_code)]
#[path = "../../../asb-core/tests/baseline/support.rs"]
mod support;
