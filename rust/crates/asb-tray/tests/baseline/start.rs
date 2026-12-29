//! The rules of `scripts/asb-board.py` and the locale of Python, from `BoardLauncherChecks` in test/asb_native_logic_test.py and against the fixture.

use asb_client::logic::program_start::*;
use asb_core::platform::Platform;
use serde_json::json;

#[test]
fn renderer_and_malloc_rules() {
    for row in super::TABLE["rules"].as_array().unwrap() {
        let platform = match row[0].as_str().unwrap() {
            "linux" => Platform::Linux,
            "win32" => Platform::Windows,
            _ => Platform::MacOs,
        };
        let env = |key: &str| row[2][key].as_str().map(Into::into);
        let mut changed = json!({});
        for &(key, value) in renderer_variables(env, platform, || row[1] == true) {
            changed[key] = value.into();
        }
        assert_eq!(changed, row[3], "{row}");
        assert_eq!(limits_malloc_arenas(env, platform), row[4], "{row}");
    }
}

#[test]
fn locale_rules() {
    for row in super::TABLE["locales"].as_array().unwrap() {
        let env = |name: &str| row[0][name].as_str().filter(|v| !v.is_empty());
        let current = env("LC_CTYPE").or_else(|| env("LANG"));
        let changed = utf8_locale(env("LC_ALL").map(AsRef::as_ref), current != Some("C.UTF-8"), |_| true);
        assert_eq!(changed.map(|s| s.to_str().unwrap()).or_else(|| env("LC_CTYPE")).unwrap_or("none"), row[1], "{row}");
    }
}

fn rules(platform: Platform, nvidia: bool, values: &[(&str, &str)]) -> &'static [(&'static str, &'static str)] {
    renderer_variables(|name| values.iter().find(|pair| pair.0 == name).map(|pair| pair.1.into()), platform, || nvidia)
}

#[test]
fn windows_uses_cairo_unless_the_user_chose_a_renderer_or_dcomp() {
    for debug in ["", "events", "dcomp", "events,dcomp", "DComp"] {
        for renderer in ["", "gl", "ngl", "vulkan", "cairo"] {
            let got = rules(Platform::Windows, false, &[("GDK_DEBUG", debug), ("GSK_RENDERER", renderer)]);
            if renderer.is_empty() && !debug.to_lowercase().contains("dcomp") {
                assert_eq!(got, [("GSK_RENDERER", "cairo")]);
            } else {
                assert!(got.is_empty());
            }
        }
    }
}

const X11: &[(&str, &str)] = &[("GSK_RENDERER", "cairo"), ("GDK_DISABLE", "gl,vulkan")];

#[test]
fn x11_uses_cairo_unless_the_user_chose_a_renderer_or_gdk_disable() {
    for backend in ["x11", "x11,wayland", " x11 ,wayland", "*", "", "wayland", "wayland,x11"] {
        for wayland in ["", "wayland-0"] {
            let got = rules(
                Platform::Linux,
                false,
                &[("DISPLAY", ":12"), ("WAYLAND_DISPLAY", wayland), ("GDK_BACKEND", backend)],
            );
            if backend.trim().starts_with("x11") || (wayland.is_empty() && matches!(backend, "" | "*")) {
                assert_eq!(got, X11);
            } else {
                assert!(got.is_empty());
            }
        }
    }
    for key in ["GSK_RENDERER", "GDK_DISABLE"] {
        for value in ["", "gl", "vulkan"] {
            let got = rules(Platform::Linux, false, &[("DISPLAY", ":12"), (key, value)]);
            assert_eq!(got, if value.is_empty() { X11 } else { &[] });
        }
    }
}

#[test]
fn wayland_on_nvidia_uses_vulkan_unless_the_user_chose_a_renderer_or_gdk_disable() {
    let wayland = ("WAYLAND_DISPLAY", "wayland-0");
    for extra in [("DISPLAY", ":12"), ("GDK_BACKEND", "wayland")] {
        assert_eq!(rules(Platform::Linux, true, &[wayland, extra]), [("GSK_RENDERER", "vulkan")]);
    }
    for extra in [("GSK_RENDERER", "ngl"), ("GDK_DISABLE", "vulkan")] {
        assert!(rules(Platform::Linux, true, &[wayland, extra]).is_empty());
    }
    assert!(rules(Platform::Linux, false, &[wayland]).is_empty());
    assert!(rules(Platform::Linux, true, &[]).is_empty());
    assert_eq!(rules(Platform::Linux, true, &[wayland, ("GDK_BACKEND", "x11")]), X11);
}

#[test]
fn other_systems_keep_their_environment() {
    for pair in [("DISPLAY", ""), ("GSK_RENDERER", ""), ("GDK_DEBUG", "events"), ("GSK_RENDERER", "gl")] {
        assert!(rules(Platform::MacOs, false, &[pair]).is_empty());
    }
}

#[test]
fn linux_limits_malloc_arenas_unless_the_user_set_a_rule() {
    for platform in [Platform::Linux, Platform::Windows, Platform::MacOs] {
        assert_eq!(limits_malloc_arenas(|_| None, platform), platform == Platform::Linux);
    }
    for key in ["MALLOC_ARENA_MAX", "GLIBC_TUNABLES"] {
        for value in ["", "4", "glibc.malloc.arena_max=4", "glibc.cpu.hwcaps=-AVX2"] {
            assert!(!limits_malloc_arenas(|k| (k == key).then(|| value.into()), Platform::Linux));
        }
    }
}
