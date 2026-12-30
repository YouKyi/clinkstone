//! Spring Cloud Config import before binding the password and the server options.
use super::{MAX_FILE, Result, Settings, input::Input};
use base64::{Engine, engine::general_purpose::STANDARD};
use hyper::header::{ACCEPT, AUTHORIZATION, HeaderValue, USER_AGENT};
use serde_json::Value;
use sources::http::{Client, Request};
use std::time::Duration;
use tokio::time::timeout;
use url::Url;

const UNAVAILABLE: &str = "Remote configuration unavailable";
const INVALID: &str = "Invalid response from the configuration server";
const MAX_LAYERS: usize = 32;

pub(super) async fn import(data: &mut Input) -> Result<Option<String>> {
    let opts = data.bootstrap()?;
    let import = opts.get("spring.config.import").unwrap_or("");
    let optional = import.starts_with("optional:");
    let addr = import
        .trim_start_matches("optional:")
        .strip_prefix("configserver:");
    if !opts.flag("spring.cloud.config.enabled", false)? {
        return match addr {
            Some(_) if !optional => {
                Err("spring.config.import requires spring.cloud.config.enabled".into())
            }
            None if !import.is_empty() => Ok(Some(
                "Unsupported Spring option (spring.config.import)".into(),
            )),
            _ => Ok(None),
        };
    }
    let addr = addr.ok_or("spring.config.import with configserver: required")?;
    let addr = if addr.is_empty() {
        opts.get("spring.cloud.config.uri")
            .unwrap_or("http://localhost:8888")
    } else {
        addr
    };
    let mut url = Url::parse(addr).map_err(|_| "Invalid configuration server address")?;
    let client = crate::operator_client(&url)?;
    let user = opts
        .get("spring.cloud.config.username")
        .unwrap_or(url.username());
    let password = opts
        .get("spring.cloud.config.password")
        .or_else(|| url.password())
        .unwrap_or("");
    let auth = if !user.is_empty() || !password.is_empty() {
        let cred = STANDARD.encode(format!("{user}:{password}"));
        let mut h = HeaderValue::from_str(&format!("Basic {cred}"))
            .map_err(|_| "Invalid configuration server credentials")?;
        h.set_sensitive(true);
        Some(h)
    } else {
        None
    };
    url.set_username("")
        .map_err(|_| "Invalid configuration address")?;
    url.set_password(None)
        .map_err(|_| "Invalid configuration address")?;
    let fallback = optional && !opts.flag("spring.cloud.config.fail-fast", false)?;
    let result = timeout(
        Duration::from_secs(10),
        fetch(&client, &url, auth, &opts, fallback),
    )
    .await;
    let layers = match result {
        Ok(Ok(layers)) => layers,
        _ if fallback => {
            return Ok(Some(format!(
                "{UNAVAILABLE}, using the local configuration"
            )));
        }
        Ok(Err(message)) => return Err(message),
        Err(_) => return Err(UNAVAILABLE.into()),
    };
    // The first propertySource has priority. The environment and the arguments stay above.
    for layer in layers.into_iter().rev() {
        data.layer(layer)?;
    }
    Ok(None)
}

async fn fetch(
    client: &Client,
    base: &Url,
    auth: Option<HeaderValue>,
    opts: &Settings,
    fallback: bool,
) -> Result<Vec<Value>> {
    let names = match opts.get("spring.cloud.config.name") {
        Some(name) => vec![name],
        None => vec!["application", "Lavalink"],
    };
    let profile = opts.get("spring.cloud.config.profile").unwrap_or("default");
    let label = opts
        .get("spring.cloud.config.label")
        .unwrap_or("")
        .replace('/', "(_)");
    let mut layers = Vec::new();
    // Lavalink initializes two Spring contexts. The second provides the final values.
    for _ in 0..2 {
        layers.clear();
        for name in &names {
            let mut url = base.clone();
            let mut path = url
                .path_segments_mut()
                .map_err(|_| "Invalid configuration path")?;
            path.pop_if_empty().extend([*name, profile]);
            if !label.is_empty() {
                path.push(&label);
            }
            drop(path);
            // On an unavailable optional import, Spring retries up to three times per context.
            for _ in 0..if fallback { 3 } else { 1 } {
                match read(client, &url, auth.as_ref()).await {
                    Ok(mut sources) => {
                        sources.append(&mut layers);
                        layers = sources;
                        break;
                    }
                    Err(_) if fallback => continue,
                    Err(e) => return Err(e),
                }
            }
        }
    }
    if layers.is_empty() {
        return Err(UNAVAILABLE.into());
    }
    Ok(layers)
}

async fn read(client: &Client, url: &Url, auth: Option<&HeaderValue>) -> Result<Vec<Value>> {
    let mut req = Request::get(url.as_str());
    req.cookies = false;
    req.headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/vnd.spring-cloud.config-server.v2+json"),
    );
    req.headers
        .insert(USER_AGENT, HeaderValue::from_static("Java/17.0.21.1"));
    if let Some(auth) = auth {
        req.headers.insert(AUTHORIZATION, auth.clone());
    }
    let resp = client.request(req).await.map_err(|_| UNAVAILABLE)?;
    if resp.status != 200 {
        return Err(UNAVAILABLE.into());
    }
    let bytes = resp.bytes(MAX_FILE as usize).await.map_err(|_| INVALID)?;
    let mut json: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let items = json
        .get_mut("propertySources")
        .and_then(Value::as_array_mut)
        .filter(|a| !a.is_empty() && a.len() <= MAX_LAYERS)
        .ok_or(INVALID)?;
    items
        .iter_mut()
        .map(|item| {
            let mut source = item
                .get_mut("source")
                .filter(|s| s.is_object())
                .ok_or(INVALID)?
                .take();
            if let Value::Object(props) = &mut source {
                // Spring lists are flattened into "name[0].key".
                for k in props
                    .keys()
                    .filter(|k| k.contains('['))
                    .cloned()
                    .collect::<Vec<_>>()
                {
                    if let Some(v) = props.remove(&k) {
                        props.insert(k.replace('[', ".").replace(']', ""), v);
                    }
                }
            }
            Ok(source)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Config, Properties},
        fixture::stub,
    };
    use subtle::ConstantTimeEq;

    #[tokio::test]
    async fn sources_before_file_after_environment() {
        let (url,mut calls)=stub(200,r#"{"propertySources":[
            {"name":"first","source":{"key":"remote","server.port":4567,"plugins.demo.mode":"on","lavalink.server.filters.volume":false}},
            {"name":"last","source":{"key":"other","server.port":1111,"lavalink.plugins[0].dependency":"dummy"}}
        ]}"#).await;
        let yml = format!(
            r#"spring:
  cloud:
    config: {{enabled: true, username: fixture, password: example, name: Demo, profile: node1, label: master}}
  config:
    import: "configserver:{url}/prefix/"
lavalink.server.password: "${{key}}"
lavalink.server.filters.volume: true
server.port: 1234
"#
        );
        let env = Properties::from([("SERVER_PORT".into(), "3333".into())]);
        let config = Config::with_cloud(Input::fixture(&yml, &env).unwrap())
            .await
            .unwrap();
        assert_eq!(config.port, 3333);
        assert!(bool::from(config.password.as_bytes().ct_eq(b"remote")));
        assert!(!config.enabled("volume"));
        assert_eq!(config.plugins[0].dependency.as_deref(), Some("dummy"));
        assert_eq!(config.plugin_config["demo"]["mode"], "on");
        assert_eq!(calls.len(), 2);
        while let Ok(request) = calls.try_recv() {
            assert_eq!(request.method(), "GET");
            assert_eq!(request.uri(), "/prefix/Demo/node1/master");
            assert_eq!(
                request.headers()[ACCEPT],
                "application/vnd.spring-cloud.config-server.v2+json"
            );
            let basic = format!("Basic {}", STANDARD.encode("fixture:example"));
            assert!(bool::from(
                request.headers()[AUTHORIZATION]
                    .as_bytes()
                    .ct_eq(basic.as_bytes())
            ));
        }
    }

    #[tokio::test]
    async fn missing_requires_optional_and_no_fail_fast() {
        for (prefix, fail_fast) in [
            ("", true),
            ("", false),
            ("optional:", true),
            ("optional:", false),
        ] {
            let (url, calls) = stub(500, "{}").await;
            let yml = format!(
                "spring.config.import: '{prefix}configserver:{url}'\nspring.cloud.config: {{enabled: true, name: Demo, fail-fast: {fail_fast}}}\nlavalink.server.password: local"
            );
            let result =
                Config::with_cloud(Input::fixture(&yml, &Properties::new()).unwrap()).await;
            let fallback = !prefix.is_empty() && !fail_fast;
            assert_eq!(result.is_ok(), fallback);
            assert_eq!(calls.len(), if fallback { 6 } else { 1 });
            if let Ok(cfg) = result {
                assert!(cfg.warnings.iter().any(|w| w.contains(UNAVAILABLE)));
            }
        }
    }
}
