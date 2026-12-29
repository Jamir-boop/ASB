//! `test/rollout-writer.mjs`: random Codex logs for the scan tests, byte for byte the same as in the baseline, and the result of a full pass by
//! an independent rule.

use asb_core::codex::rollout::read_tail;
use asb_core::codex::signals::RolloutSignals;
use serde_json::{Value, json};

use super::support::{file_size, iso, ms, parse};

const CALL_IDS: [&str; 3] = ["call_a", "call_b", "call_c"];
const WORDS: [&str; 6] =
    ["plain text", "日本語のテキスト", "émoji 🚀 naïve", "request_user_input in prose", "中文说明", "Ünïcödé ✓"];

pub struct SeededRandom(u32);

impl SeededRandom {
    pub fn new(seed: u32) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6D2B_79F5);
        let state = self.0;
        let mut value = (state ^ (state >> 15)).wrapping_mul(1 | state);
        value = value.wrapping_add((value ^ (value >> 7)).wrapping_mul(61 | value)) ^ value;
        f64::from(value ^ (value >> 14)) / 4_294_967_296.0
    }

    /// `Math.floor(random() * max)`
    pub fn below(&mut self, max: usize) -> usize {
        (self.next() * max as f64) as usize
    }

    pub fn pick<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.below(list.len())]
    }
}

/// Independent of the scan: one pass of the tail and one pass of the whole file, merged by the rule of `readRolloutSignals()`.
pub fn expected_signals(file_path: &str, tail_bytes: u64) -> RolloutSignals {
    let tail = read_tail(file_path, tail_bytes, file_size(file_path)).unwrap();
    let mut expected = parse(&tail.text);
    if tail.start == 0 {
        return expected;
    }
    let whole = parse(&String::from_utf8_lossy(&std::fs::read(file_path).unwrap()));
    expected.questions = whole.questions;
    if expected.lifecycle.agent_running.is_none() {
        expected.lifecycle = whole.lifecycle;
        if expected.lifecycle.agent_running == Some(true) {
            let started = expected.lifecycle.agent_started_at_ms.unwrap_or(0.0);
            expected.lifecycle.agent_activity_at_ms = Some(started.max(expected.latest_event_at_ms.unwrap_or(0.0)));
        }
    }
    expected
}

/// The event kinds in the order of the baseline, with their weights. The weight of the first one is random.
const WEIGHTS: [f64; 15] = [8.0, 5.0, 2.0, 1.0, 4.0, 1.0, 1.0, 3.0, 4.0, 6.0, 6.0, 3.0, 3.0, 2.0, 30.0];

pub struct RolloutWriter {
    pub random: SeededRandom,
    time_ms: i64,
    call_weight: f64,
    crlf_rate: f64,
    /// The bytes of the last line that the last file part does not have.
    rest: Vec<u8>,
}

impl RolloutWriter {
    pub fn new(seed: u32) -> Self {
        let mut random = SeededRandom::new(seed);
        let call_weight = random.pick(&[0.5, 3.0, 10.0]);
        let crlf_rate = random.pick(&[0.0, 0.0, 0.3, 1.0]);
        Self { random, time_ms: ms("2026-10-07T12:00:00Z"), call_weight, crlf_rate, rest: Vec::new() }
    }

    fn text(&mut self, minimum: usize) -> String {
        let mut value = String::new();
        loop {
            value += self.random.pick(&WORDS);
            value.push(' ');
            if value.encode_utf16().count() >= minimum && self.random.next() >= 0.7 {
                return value;
            }
        }
    }

    fn line(&mut self, payload: Value) -> String {
        self.time_ms += 1000;
        let entry = json!({ "type": "event_msg", "timestamp": iso(self.time_ms), "payload": payload });
        entry.to_string()
    }

    pub fn call(&mut self) -> String {
        let prefix = self.random.pick(&["", "functions."]);
        let suffix = self.random.pick(&["", "_async"]);
        let call_id = self.random.pick(&CALL_IDS);
        let questions: Vec<Value> =
            (0..1 + self.random.below(2)).map(|index| json!({ "id": format!("q{index}") })).collect();
        let value = self.line(json!({
            "type": "function_call",
            "name": format!("{prefix}request_user_input{suffix}"),
            "call_id": call_id,
            "arguments": json!({ "questions": questions }).to_string(),
        }));
        if self.random.next() < 0.2 { value.replacen("\"name\":\"", "\"name\" : \"", 1) } else { value }
    }

    pub fn filler(&mut self) -> String {
        let kind = self.random.pick(&["tool_output", "agent_message", "token_count"]);
        let text = self.text(0);
        self.line(json!({ "type": kind, "text": text }))
    }

    pub fn lifecycle(&mut self) -> String {
        let kind = self.random.pick(&["task_started", "task_complete"]);
        self.line(json!({ "type": kind }))
    }

    fn output(&mut self) -> String {
        let call_id = self.random.pick(&CALL_IDS);
        let text = self.text(0);
        let output = self.random.pick(&[
            "{\"accepted\":true}",
            "{\"accepted\":true}",
            "{\"accepted\":false}",
            "{\"accepted\":true,\"error\":\"closed\"}",
            "not json",
            &text,
        ]);
        self.line(json!({ "type": "function_call_output", "call_id": call_id, "output": output }))
    }

    fn reply(&mut self) -> String {
        let call_id = self.random.pick(&CALL_IDS);
        let item = json!(["request_user_input_async", call_id, self.random.below(2)]).to_string();
        let answers = json!([{ "questionItemId": item, "answer": self.text(0) }]);
        let message = format!("<send_user_message_question_reply>{answers}</send_user_message_question_reply>");
        self.line(json!({ "type": "user_message", "message": message }))
    }

    fn quoted_call(&mut self) -> String {
        let name = self.random.pick(&["request_user_input", "functions.request_user_input_async"]);
        let call =
            json!({ "type": "function_call", "name": name, "call_id": "call_a", "arguments": "{\"questions\":[{}]}" });
        self.line(json!({ "type": "tool_output", "text": call.to_string() }))
    }

    fn event(&mut self) -> String {
        let total = self.call_weight + WEIGHTS.iter().sum::<f64>();
        let mut at = self.random.next() * total;
        let weights = std::iter::once(self.call_weight).chain(WEIGHTS);
        let kind = weights
            .into_iter()
            .position(|weight| {
                at -= weight;
                at < 0.0
            })
            .unwrap();
        match kind {
            0 => self.call(),
            1 => self.output(),
            2 => self.reply(),
            3 => {
                let message = format!("Please continue. {}", self.text(0));
                self.line(json!({ "type": "user_message", "message": message }))
            }
            4 => {
                let content = json!([{ "type": "input_text", "text": format!("Check this again. {}", self.text(0)) }]);
                self.line(json!({ "type": "message", "role": "user", "content": content }))
            }
            5 => {
                let message = format!("<codex_internal_context>{}</codex_internal_context>", self.text(0));
                self.line(json!({ "type": "user_message", "message": message }))
            }
            6 => self.line(json!({ "type": "turn_aborted" })),
            7 => self.line(json!({ "type": "task_complete", "error": { "message": "failed" } })),
            8 => self.line(json!({ "type": "task_complete" })),
            9 => self.line(json!({ "type": "task_started" })),
            10 => {
                let message =
                    format!("Call request_user_input when the name is \"request_user_input\". {}", self.text(0));
                self.line(json!({ "type": "agent_message", "message": message }))
            }
            11 => self.quoted_call(),
            12 => {
                let call_id = self.random.pick(&CALL_IDS);
                let arguments = "{\"cmd\":\"grep request_user_input\"}";
                self.line(json!({ "type": "function_call", "name": "exec_command", "call_id": call_id, "arguments": arguments }))
            }
            13 => {
                let call = self.call();
                call[..call.len() - 1 - self.random.below(40)].to_owned()
            }
            14 => "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"".to_owned(),
            _ => self.filler(),
        }
    }

    pub fn events(&mut self, count: usize) -> Vec<String> {
        (0..count).map(|_| self.event()).collect()
    }

    /// Lines without a lifecycle event that are longer than the tail.
    pub fn quiet(&mut self, bytes: usize) -> Vec<String> {
        let mut lines = Vec::new();
        let mut size = 0;
        while size <= bytes {
            let line = self.filler();
            size += line.encode_utf16().count() + 2;
            lines.push(line);
        }
        lines
    }

    pub fn join(&mut self, lines: &[String]) -> Vec<u8> {
        let mut result = Vec::new();
        for line in lines {
            result.extend_from_slice(line.as_bytes());
            result.extend_from_slice(if self.random.next() < self.crlf_rate { b"\r\n" } else { b"\n" });
        }
        result
    }

    /// Sometimes the result has a last line without a newline. The next call writes the missing bytes first.
    pub fn finish(&mut self, buffer: &[u8]) -> Vec<u8> {
        let length = buffer.len();
        let last_line = buffer[..length - 1].iter().rposition(|byte| *byte == b'\n').map_or(0, |index| index + 1);
        let without_break = length - if buffer[length - 2] == b'\r' { 2 } else { 1 };
        let in_line = last_line + 1 + self.random.below(length - last_line - 1);
        let cut = self.random.pick(&[length, length, without_break, in_line]);
        let mut result = std::mem::take(&mut self.rest);
        result.extend_from_slice(&buffer[..cut]);
        self.rest = buffer[cut..].to_vec();
        result
    }
}
