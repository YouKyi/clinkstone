//! Edge cases of the isolated bench, never included in the image.
#![cfg(target_arch = "wasm32")]
use serde_json::{Value, json};

plugin_sdk::plugin!();

fn describe() -> Value {
    if cfg!(feature = "trap-describe") {
        core::arch::wasm32::unreachable();
    }
    json!({
        "name":"fixture", "version":"1", "source":"fixture",
        "prefixes":["fixture:"], "domains":["radio.test"]
    })
}

fn load(input: Value) -> Value {
    let test = input["identifier"]
        .as_str()
        .unwrap_or_default()
        .strip_prefix("fixture:")
        .unwrap_or_default()
        .split('/')
        .next()
        .unwrap_or_default();
    match test {
        "loop" => loop {
            std::hint::spin_loop()
        },
        "trap" => core::arch::wasm32::unreachable(),
        "memory" => loop {
            std::hint::black_box(core::arch::wasm32::memory_grow::<0>(16));
        },
        "large-output" => return json!({"type":"empty","padding":"a".repeat(1_048_577)}),
        "list" => {
            return json!({"type":"search", "tracks":vec![json!({
            "identifier":"1","title":"a","author":"b","length":1
        }); 501]});
        }
        "log" => {
            for _ in 0..1000 {
                plugin_sdk::log("line\ncontrôle\r\u{1b}");
            }
        }
        "long-log" => plugin_sdk::log(&"x".repeat(257)),
        "pages" | "too-many" => {
            let count = if test == "pages" { 12 } else { 13 };
            for _ in 0..count {
                let request = json!({"url":"http://radio.test:18089/catalogue"});
                if !matches!(plugin_sdk::http(&request), Some((200, _))) {
                    return json!({"type":"error","reason":"network"});
                }
            }
        }
        "config" => {
            let config = plugin_sdk::config().unwrap_or_default();
            if config != json!({"own":true}) {
                core::arch::wasm32::unreachable();
            }
        }
        "cache" => {
            plugin_sdk::cache("key", Some("value"));
            if plugin_sdk::cache("key", None).as_deref() != Some("value") {
                core::arch::wasm32::unreachable();
            }
        }
        "missing" => return json!({"type":"error","reason":"missing"}),
        "direct" | "domain" | "internal" | "outside" | "slow" | "large" | "catalogue" => {
            let url = match test {
                "direct" => "http://127.0.0.1:18089/catalogue".to_owned(),
                "domain" => "http://other.test:18089/catalogue".to_owned(),
                path => format!("http://radio.test:18089/{path}"),
            };
            if !matches!(plugin_sdk::http(&json!({"url":url})), Some((200, _))) {
                return json!({"type":"error","reason":"network"});
            }
        }
        _ => (),
    }
    json!({"type":"empty"})
}

fn open(_: Value) -> Value {
    json!({"type":"url","url":"http://127.0.0.1/","format":"wav"})
}
