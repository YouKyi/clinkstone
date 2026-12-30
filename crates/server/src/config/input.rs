use super::{MAX_FILE, Properties, Result, Settings, compact, flatten};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::Path,
};

const DEPTH: usize = 32;
pub(super) const MAX_PROPERTIES: usize = 32768;
const MAX_FILES: usize = 32;

#[derive(Default)]
pub(super) struct Input {
    pub file: Properties,
    env: Properties,
    args: Properties,
    plugins: Value,
}

impl Input {
    pub fn local() -> Result<Self> {
        let env = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let args = std::env::args_os()
            .skip(1)
            .filter_map(|x| x.into_string().ok())
            .filter_map(|x| {
                let option = x.strip_prefix("--")?;
                let (k, v) = option.split_once('=').unwrap_or((option, ""));
                Some((k.to_owned(), v.to_owned()))
            })
            .collect();
        Self::read(Path::new("."), env, args)
    }

    fn read(root: &Path, env: Properties, args: Properties) -> Result<Self> {
        let mut input = Self {
            env,
            args,
            ..Self::default()
        };
        let locations = input
            .args
            .get("spring.config.location")
            .or_else(|| input.env.get("SPRING_CONFIG_LOCATION"))
            .cloned()
            .unwrap_or_else(|| "optional:./,optional:./config/".into());
        let mut count = 0;
        let mut total = 0;
        for raw in locations.split([',', ';']).map(str::trim) {
            let path = raw.strip_prefix("optional:").unwrap_or(raw);
            let path = path.strip_prefix("file:").unwrap_or(path);
            if path.is_empty()
                || path.contains("://")
                || path.starts_with("//") && !path.starts_with("///")
            {
                return Err("A local configuration location is required".into());
            }
            let directory = path.ends_with('/');
            let mut found = false;
            for extension in if directory {
                &["application.yaml", "application.yml"][..]
            } else {
                &[""][..]
            } {
                count += 1;
                if count > MAX_FILES {
                    return Err("Too many configuration files".into());
                }
                let mut file = root.join(path);
                if directory {
                    file.push(extension)
                }
                let mut txt = String::new();
                match File::open(file) {
                    Ok(f) => {
                        f.take(MAX_FILE + 1 - total)
                            .read_to_string(&mut txt)
                            .map_err(|_| "Cannot read the configuration")?;
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(_) => return Err("Cannot open the configuration".into()),
                }
                found = true;
                total += txt.len() as u64;
                if total > MAX_FILE {
                    return Err("Configuration too long".into());
                }
                input.yaml(&txt)?;
            }
            if !found && !raw.starts_with("optional:") {
                return Err("Configuration location not found".into());
            }
        }
        Ok(input)
    }
    pub fn yaml(&mut self, txt: &str) -> Result<()> {
        if txt.trim().is_empty() {
            return Ok(());
        }
        let value =
            serde_saphyr::from_str::<Value>(txt).map_err(|_| "Cannot read application.yml")?;
        self.layer(value)
    }

    pub(super) fn layer(&mut self, mut value: Value) -> Result<()> {
        if let Some(root) = value.as_object_mut() {
            if let Some(tree) = root.remove("plugins") {
                merge(&mut self.plugins, tree, 0)?;
            }
            // Even dotted forms must keep their numbers, lists and booleans.
            let dotted: Vec<_> = root
                .keys()
                .filter(|k| k.starts_with("plugins."))
                .cloned()
                .collect();
            for key in dotted {
                if let Some(val) = root.remove(&key) {
                    overlay(&mut self.plugins, &key["plugins.".len()..], val, 0)?;
                }
            }
        }
        let mut layer = Properties::new();
        flatten(&mut layer, "", value, 0)?;
        let names: std::collections::BTreeSet<_> = layer.keys().map(|k| compact(k)).collect();
        self.file.retain(|k, _| !names.contains(&compact(k)));
        self.file.extend(layer);
        Ok(())
    }

    // The other properties can still point to a remote value.
    pub(super) fn bootstrap(&self) -> Result<Settings> {
        let mut raw = Settings::raw(self.file.clone(), &self.env, self.args.clone());
        plugin_references(&mut raw, &self.plugins)?;
        let mut options = Properties::new();
        for key in [
            "spring.config.import",
            "spring.cloud.config.enabled",
            "spring.cloud.config.uri",
            "spring.cloud.config.name",
            "spring.cloud.config.profile",
            "spring.cloud.config.label",
            "spring.cloud.config.fail-fast",
            "spring.cloud.config.username",
            "spring.cloud.config.password",
        ] {
            if let Some(value) = raw.get(key) {
                options.insert(
                    key.into(),
                    expand(value, &raw, &self.env, &mut Vec::new(), &mut 4096)?,
                );
            }
        }
        Ok(Settings::raw(
            options,
            &Properties::new(),
            Properties::new(),
        ))
    }

    pub fn bind(self) -> Result<Settings> {
        let mut raw = Settings::raw(self.file, &self.env, self.args);
        plugin_references(&mut raw, &self.plugins)?;
        let mut plugins = if self.plugins.is_null() {
            json!({})
        } else {
            self.plugins
        };
        let mut budget = MAX_FILE as usize;
        let mut resolve = |v: &str| {
            let out = if v.contains("${") {
                let mut refs = 4096;
                expand(v, &raw, &self.env, &mut Vec::new(), &mut refs)?
            } else {
                v.to_owned()
            };
            budget = budget
                .checked_sub(out.len())
                .ok_or("Expanded configuration too long")?;
            Ok::<_, String>(out)
        };
        expand_tree(&mut plugins, &mut resolve, 0)?;
        let mut plugin_file = Properties::new();
        flatten(&mut plugin_file, "plugins", plugins.clone(), 0)?;
        let mut props = Vec::new();
        for layer in [&raw.file, &raw.environment, &raw.args] {
            let mut output = Properties::new();
            for (key, value) in layer {
                let v = resolve(value)?;
                if let Some(name) = key.strip_prefix("plugins.") {
                    if let Some(path) = name.strip_prefix("lavasrc.") {
                        let path = super::plugins::lavasrc_path(&plugins["lavasrc"], path);
                        overlay(
                            &mut plugins,
                            &format!("lavasrc.{path}"),
                            Value::String(v.clone()),
                            0,
                        )?;
                    } else {
                        overlay(&mut plugins, name, Value::String(v.clone()), 0)?;
                    }
                }
                output.insert(key.clone(), v);
            }
            props.push(output);
        }
        let mut iter = props.into_iter();
        raw.file = iter.next().unwrap_or_default();
        raw.file.extend(plugin_file);
        raw.environment = iter.next().unwrap_or_default();
        raw.args = iter.next().unwrap_or_default();
        raw.values = raw
            .file
            .iter()
            .map(|(k, v)| (compact(k), v.clone()))
            .collect();
        raw.plugins = plugins;
        Ok(raw)
    }
    #[cfg(any(test, fuzzing))]
    pub fn fixture(yml: &str, env: &Properties) -> Result<Self> {
        let mut data = Self {
            env: env.clone(),
            ..Self::default()
        };
        data.yaml(yml)?;
        Ok(data)
    }
}

fn plugin_references(raw: &mut Settings, plugins: &Value) -> Result<()> {
    let mut props = Properties::new();
    flatten(&mut props, "plugins", plugins.clone(), 0)?;
    raw.values
        .extend(props.into_iter().map(|(k, v)| (compact(&k), v)));
    Ok(())
}

fn merge(dest: &mut Value, source: Value, depth: usize) -> Result<()> {
    if depth > 64 {
        return Err("plugins tree too deep".into());
    }
    if let Value::Object(right) = source {
        if !dest.is_object() {
            *dest = json!({});
        }
        for (k, v) in right {
            merge(&mut dest[k], v, depth + 1)?
        }
    } else {
        *dest = source
    }
    Ok(())
}
fn overlay(dest: &mut Value, path: &str, value: Value, depth: usize) -> Result<()> {
    if depth > 64 {
        return Err("Plugin path too deep".into());
    }
    let (key, rest) = path.split_once('.').unwrap_or((path, ""));
    let next = if let Ok(index) = key.parse::<usize>() {
        if index >= 1024 {
            return Err("Plugin index too large".into());
        }
        if !dest.is_array() {
            *dest = json!([])
        }
        let items = dest.as_array_mut().ok_or("Invalid plugin list")?;
        if index > items.len() {
            return Err("Non-contiguous plugin list".into());
        }
        if index == items.len() {
            items.push(Value::Null)
        }
        &mut items[index]
    } else {
        if !dest.is_object() {
            *dest = json!({});
        }
        &mut dest[key]
    };
    if rest.is_empty() {
        *next = value;
        Ok(())
    } else {
        overlay(next, rest, value, depth + 1)
    }
}
fn expand_tree(
    v: &mut Value,
    resolve: &mut impl FnMut(&str) -> Result<String>,
    depth: usize,
) -> Result<()> {
    if depth > 64 {
        return Err("plugins tree too deep".into());
    }
    match v {
        Value::Array(a) => {
            for item in a {
                expand_tree(item, resolve, depth + 1)?
            }
        }
        Value::Object(o) => {
            for item in o.values_mut() {
                expand_tree(item, resolve, depth + 1)?
            }
        }
        Value::String(s) => *s = resolve(s)?,
        _ => (),
    }
    Ok(())
}

fn expand(
    s: &str,
    props: &Settings,
    env: &Properties,
    chain: &mut Vec<String>,
    refs: &mut usize,
) -> Result<String> {
    if chain.len() >= DEPTH {
        return Err("Maximum substitution depth exceeded".into());
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, tail)) = rest.split_once("${") {
        *refs = refs.checked_sub(1).ok_or("Too many substitutions")?;
        out.push_str(before);
        let mut depth = 0;
        let end = tail
            .char_indices()
            .find_map(|(i, c)| {
                match c {
                    '{' => depth += 1,
                    '}' if depth == 0 => return Some(i),
                    '}' => depth -= 1,
                    _ => (),
                }
                None
            })
            .ok_or("Incomplete variable")?;
        let expr = &tail[..end];
        let (key, default) = expr
            .split_once(':')
            .map_or((expr, None), |(key, v)| (key, Some(v)));
        if key == "LOG_FILE" && default.is_none() && !env.contains_key(key) {
            out.push_str("${LOG_FILE}");
        } else {
            let val = props.get(key).or_else(|| env.get(key).map(String::as_str));
            if val.is_some() && chain.iter().any(|k| k == key) {
                return Err("Property substitution loop".into());
            }
            let text = val.or(default).ok_or("Variable or property missing")?;
            chain.push(key.to_owned());
            let expanded = expand(text, props, env, chain, refs)?;
            chain.pop();
            if out.len() + expanded.len() > MAX_FILE as usize {
                return Err("Value too long".into());
            }
            out.push_str(&expanded);
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

pub(super) fn check(settings: &Settings) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    for key in settings
        .file
        .keys()
        .chain(settings.environment.keys())
        .chain(settings.args.keys())
    {
        let lower = compact(key);
        let prefix = lower.split('.').next().unwrap_or_default();
        if !matches!(
            prefix,
            "server" | "spring" | "management" | "security" | "logging" | "ssl"
        ) {
            continue;
        }
        let name = lower.replace('.', "");
        if lower.starts_with("logging.level.")
            || matches!(
                name.as_str(),
                "serveraddress"
                    | "serverport"
                    | "serverhttp2enabled"
                    | "springconfiglocation"
                    | "springconfigimport"
                    | "springcloudconfigenabled"
                    | "springcloudconfiguri"
                    | "springcloudconfigname"
                    | "springcloudconfigprofile"
                    | "springcloudconfiglabel"
                    | "springcloudconfigfailfast"
                    | "springcloudconfigusername"
                    | "springcloudconfigpassword"
                    | "loggingfilepath"
                    | "loggingfilename"
                    | "loggingstructuredformatconsole"
                    | "loggingstructuredformatfile"
                    | "loggingrequestenabled"
                    | "loggingrequestincludeclientinfo"
                    | "loggingrequestincludeheaders"
                    | "loggingrequestincludequerystring"
                    | "loggingrequestincludepayload"
                    | "loggingrequestmaxpayloadlength"
                    | "loggingrequestbeforerequest"
                    | "logginglogbackrollingpolicymaxfilesize"
                    | "logginglogbackrollingpolicymaxhistory"
                    | "logginglogbackrollingpolicyfilenamepattern"
                    | "logginglogbackrollingpolicycleanhistoryonstart"
                    | "logginglogbackrollingpolicytotalsizecap"
            )
        {
            continue;
        }
        let key: String = key
            .chars()
            .filter(|c| c.is_alphanumeric() || ".-_".contains(*c))
            .take(256)
            .collect();
        if [
            "ssl",
            "tls",
            "security",
            "clientauth",
            "forward",
            "remoteip",
            "cors",
            "csrf",
            "authentication",
            "oauth",
            "sessioncookie",
            "keystore",
            "truststore",
            "password",
            "secret",
            "credential",
            "token",
            "https",
            "proxyprotocol",
        ]
        .iter()
        .any(|s| name.contains(s))
        {
            return Err(format!("Unsupported Spring security option ({key})"));
        }
        warnings.push(format!("Unsupported Spring option ({key})"));
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::fs;
    #[test]
    fn placeholders_and_plugins() {
        let mut env = Properties::from([
            ("PORT".into(), "3333".into()),
            ("PLUGINS_DEMO_USERS_0_NAME".into(), "example".into()),
        ]);
        let yaml = r#"
lavalink.server.password: unit
server.port: "${A:${PORT:2333}}"
autre.propriété: "${server.port}"
plugins:
  demo:
    users: [{name: fallback, enabled: true}]
    options: [12, "${autre.propriété}"]
    slots: []
plugins.demo.limit: 42
plugins.demo.enabled: false
server.address: "${plugins.demo.users.0.name}"
"#;
        let c = Config::parse(yaml, &env).unwrap();
        assert_eq!(c.port, 3333);
        assert_eq!(c.address, "example");
        assert_eq!(
            c.plugin_config,
            json!({"demo":{"users":[{"name":"example","enabled":true}],"options":[12,"3333"],"slots":[],"limit":42,"enabled":false}})
        );
        env.remove("PORT");
        assert_eq!(Config::parse(yaml, &env).unwrap().port, 2333);
        env.insert("A".into(), "1234".into());
        assert_eq!(Config::parse(yaml, &env).unwrap().port, 1234);
        let cycle = "a: \"${b}\"\nb: \"${a}\"";
        assert!(Config::parse(cycle, &env).err().unwrap().contains("loop"));
        let deep = format!("a: \"{}e{}\"", "${B:".repeat(34), "}".repeat(34));
        assert!(Config::parse(&deep, &env).err().unwrap().contains("depth"));
    }
    #[test]
    fn spring_priority() {
        let dir = std::env::temp_dir().join(format!("lvrs-config-{}", std::process::id()));
        fs::create_dir_all(dir.join("config")).unwrap();
        let mut env = Properties::from([("LAVALINK_SERVER_PASSWORD".into(), "unit".into())]);
        let load = |env: &Properties, args| {
            Config::from_settings(
                Input::read(&dir, env.clone(), args)
                    .unwrap()
                    .bind()
                    .unwrap(),
            )
            .unwrap()
            .logging
            .max_payload_length
        };
        for (path, size) in [
            ("application.yaml", 2),
            ("application.yml", 1),
            ("config/application.yaml", 4),
            ("config/application.yml", 3),
        ] {
            fs::write(
                dir.join(path),
                format!("logging.request.maxPayloadLength: {size}"),
            )
            .unwrap();
            assert_eq!(load(&env, Properties::new()), size);
        }
        fs::write(
            dir.join("special.yml"),
            "logging.request.maxPayloadLength: 5",
        )
        .unwrap();
        env.insert("SPRING_CONFIG_LOCATION".into(), "file:special.yml".into());
        assert_eq!(load(&env, Properties::new()), 5);
        env.insert("LOGGING_REQUEST_MAXPAYLOADLENGTH".into(), "6".into());
        assert_eq!(load(&env, Properties::new()), 6);
        assert_eq!(
            load(
                &env,
                Properties::from([("logging.request.maxPayloadLength".into(), "7".into())])
            ),
            7
        );
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unsupported_spring_options() {
        let env = Properties::from([("LAVALINK_SERVER_PASSWORD".into(), "unit".into())]);
        let cfg = Config::parse("server.compression.enabled: hiddenValue", &env).unwrap();
        assert_eq!(cfg.warnings.len(), 1);
        assert!(cfg.warnings[0].contains("server.compression.enabled"));
        assert!(!cfg.warnings[0].contains("hiddenValue"));
        for key in [
            "server.ssl.enabled",
            "spring.security.user.name",
            "server.forward-headers-strategy",
            "management.server.ssl.key-store",
        ] {
            let error = Config::parse(&format!("{key}: hiddenValue"), &env)
                .err()
                .unwrap();
            assert!(error.contains(key) && !error.contains("hiddenValue"));
        }
    }
}
