//! The texts of the public address in Preferences > AI accounts.

use asb_board::logic::row::Row;
use asb_board::prefs::connector::{tunnel_plan, tunnel_state};
use serde_json::{Value, json};

fn object(value: &Value) -> Row {
    value.as_object().cloned().unwrap()
}

#[test]
fn tunnel_state_and_step() {
    let mut status = object(&json!({ "platform": "linux", "funnel": "off" }));
    let port = json!(4678);
    assert_eq!(tunnel_state(&status, &port).unwrap(), "Public address: off");
    status.extend(object(&json!({ "funnel": "on", "publicUrl": "https://pc.example.net:8443" })));
    assert_eq!(tunnel_state(&status, &port).unwrap(), "Public address: on (https://pc.example.net:8443)");
    status["publicUrl"] = "https://pc.example.net/mcp/private".into();
    assert!(tunnel_state(&status, &port).is_err());
    let text = "Public address setup works on Linux only. Set up a tunnel to 4678 yourself.";
    assert_eq!(tunnel_state(&object(&json!({ "platform": "unsupported" })), &port).unwrap(), text);
    let commands = json!([["pkexec", "apt-get", "update"], ["pkexec", "apt-get", "install", "tailscale"]]);
    let plan = json!({ "next": "install", "text": "Install Tailscale.", "commands": commands });
    let lines = "pkexec apt-get update\npkexec apt-get install tailscale";
    assert_eq!(tunnel_plan(&object(&plan)).unwrap(), ("Install Tailscale.".into(), lines.into()));
}
