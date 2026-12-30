#![cfg(target_arch = "wasm32")]
use serde_json::{Value, json};

plugin_sdk::plugin!();

fn describe() -> Value {
    json!({
        "name":"example", "version":"1.0.0", "source":"example",
        "prefixes":["exsearch:"], "domains":["radio.test"]
    })
}

fn load(input: Value) -> Value {
    let Some(id) = input["identifier"].as_str() else {
        return json!({"type":"pass"});
    };
    let query = id.strip_prefix("exsearch:");
    let request = json!({"url":"http://radio.test:18089/catalogue"});
    let Some((status, body)) = plugin_sdk::http(&request) else {
        return json!({"type":"error","reason":"network"});
    };
    if status != 200 {
        return json!({"type":"error","reason":"unavailable"});
    }
    let Ok(items) = serde_json::from_slice::<Vec<Value>>(&body) else {
        return json!({"type":"error","reason":"changed"});
    };
    let mut tracks = Vec::new();
    for item in items {
        let Some(key) = item["id"].as_str() else {
            continue;
        };
        let uri = format!("http://radio.test:18089/title/{key}");
        let track = json!({
            "identifier":key, "title":item["title"], "author":"Studio",
            "length":item["ms"], "uri":uri, "data":item["file"]
        });
        if let Some(q) = query {
            if track["title"].as_str().is_some_and(|s| s.contains(q)) {
                tracks.push(track);
            }
        } else if uri == id {
            return json!({"type":"track","track":track});
        }
    }
    if tracks.is_empty() {
        return json!({"type":"empty"});
    }
    json!({"type":"search","tracks":tracks})
}

fn open(track: Value) -> Value {
    // An encoded track may come from another client.
    match track["data"].as_str() {
        Some("mirror") => json!({"type":"mirror"}),
        Some(file @ ("hls" | "cut" | "outside" | "internal" | "variant" | "encrypted")) => json!({
            "type":"url", "url":format!("http://radio.test:18089/{file}/master"),
            "headers":{"X-Demo":"example"}, "format":"hls"
        }),
        Some(file @ ("la" | "mi")) => json!({
            "type":"url", "url":format!("http://radio.test:18089/audio/{file}.wav"),
            "headers":{"X-Demo":"example"}, "format":"wav"
        }),
        _ => json!({"type":"error","reason":"missing"}),
    }
}
