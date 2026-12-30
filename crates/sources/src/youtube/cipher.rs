//! YouTube scrambles two fields of its protected addresses: the signature and `n`, which sets
//! the throughput. Only its own player script can restore them. `yt-dlp/ejs` finds the two
//! functions in this script, and everything runs in the isolated process.
use super::*;
use std::sync::Once;
use tokio::sync::Semaphore;

const PROGRAM: &str = concat!(
    include_str!("data/ejs/yt.solver.lib.min.js"),
    ";globalThis.require = n => lib.lib[n];globalThis.structuredClone ??= o => ({...o});",
    include_str!("data/ejs/yt.solver.core.min.js"),
    r#"
;(() => {
    const end = input.indexOf("\n");
    const { type, requests } = JSON.parse(input.slice(0, end));
    const code = input.slice(end + 1);
    const result = (jsc.default ?? jsc)(type === "player"
        ? { type, requests, player: code, output_preprocessed: true }
        : { type, requests, preprocessed_player: code });
    return JSON.stringify(result.responses ?? []) + "\n" + (result.preprocessed_player ?? "");
})()"#
);
const BROKEN: Duration = Duration::from_secs(600);
static WAITING: Semaphore = Semaphore::const_new(16);

/// The server names the script it signed for by its timestamp: both must come from the same file.
pub(super) struct Script {
    until: Instant,
    pub stamp: String,
    code: Mutex<Code>,
}
enum Code {
    Raw(String),
    // The analysis takes seconds, and its result serves all the following videos.
    Ready(String),
    Broken,
}
/// The scrambled signature, and the name of the parameter that expects it once restored.
#[derive(Clone)]
pub(super) struct Seal {
    pub name: String,
    pub signature: String,
}

fn unsolved() -> TrackError {
    fail("The player script could not be solved").because(Reason::Changed)
}

#[cfg(not(test))]
use clinkstone_js::evaluate;
// The test program cannot relaunch itself as the isolated process.
#[cfg(test)]
async fn evaluate(program: &'static str, input: &str) -> std::io::Result<String> {
    let input = input.to_owned();
    tokio::task::spawn_blocking(move || clinkstone_js::compute(program, input))
        .await?
        .ok_or_else(|| std::io::Error::other("test"))
}

fn plain(text: &str, max: usize, extra: &[u8]) -> bool {
    (1..=max).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

// The answers come from a remote script. They only ever become two parameters of an address.
fn answers(output: &str, asked: &[(&str, &str)]) -> Option<Vec<String>> {
    let list: Vec<Value> = serde_json::from_str(output).ok()?;
    if list.len() != asked.len() {
        return None;
    }
    list.iter()
        .zip(asked)
        .map(|(v, (kind, challenge))| {
            let text = v["data"][*challenge].as_str()?;
            let valid = match *kind {
                // The player signals its own failure this way, and the address would be refused.
                "n" => plain(text, 256, b"-_") && !text.starts_with("enhanced_except_"),
                _ => plain(text, 2048, b"-_=.%"),
            };
            (valid && v["type"] == "result").then(|| text.to_owned())
        })
        .collect()
}

impl Session {
    pub async fn script(&self, p: &Profile) -> Result<Arc<Script>, TrackError> {
        let mut cache = self.cache.script.lock().await;
        if let Some(script) = cache.as_ref()
            && script.until > Instant::now()
        {
            return Ok(script.clone());
        }
        let (code, stamp) = self.fetch_script(p).await?;
        let script = Arc::new(Script {
            until: Instant::now() + Duration::from_secs(self.data.api.script_seconds),
            stamp,
            code: Mutex::new(Code::Raw(code)),
        });
        *cache = Some(script.clone());
        Ok(script)
    }

    async fn solve(
        self: &Arc<Self>,
        p: &Profile,
        asked: Vec<(&'static str, String)>,
    ) -> Result<Vec<String>, TrackError> {
        static WARNING: Once = Once::new();
        let permit = WAITING.try_acquire().map_err(|_| unsolved())?;
        let script = self.script(p).await?;
        let session = self.clone();
        // The analysis outlives the track that asked for it: the next one starts at once.
        tokio::spawn(async move {
            let _permit = permit;
            let mut code = script.code.lock().await;
            let (kind, source) = match &*code {
                Code::Raw(s) => ("player", s),
                Code::Ready(s) => ("preprocessed", s),
                Code::Broken => return Err(unsolved()),
            };
            let requests: Vec<_> = asked
                .iter()
                .map(|(kind, challenge)| json!({"type":kind, "challenges":[challenge]}))
                .collect();
            let input = format!("{}\n{source}", json!({"type":kind, "requests":requests}));
            let result = evaluate(PROGRAM, &input).await;
            drop(input);
            if let Err(e) = &result
                && e.kind() == std::io::ErrorKind::Unsupported
            {
                WARNING.call_once(|| {
                    tracing::warn!(target: MANAGER, "Protected addresses are disabled: this system cannot isolate the player script.");
                });
            }
            let asked: Vec<_> = asked.iter().map(|(k, c)| (*k, c.as_str())).collect();
            let solved = result.ok().and_then(|output| {
                let (first, ready) = output.split_once('\n')?;
                let ready = (!ready.is_empty()).then(|| ready.to_owned());
                Some((answers(first, &asked)?, ready))
            });
            match (solved, matches!(*code, Code::Raw(_))) {
                (Some((list, Some(ready))), true) => {
                    *code = Code::Ready(ready);
                    Ok(list)
                }
                (Some((list, _)), false) => Ok(list),
                (_, false) => Err(unsolved()),
                (_, true) => {
                    // Without this pause, each track would pay for the same failed analysis.
                    *code = Code::Broken;
                    let broken = Script {
                        until: Instant::now() + BROKEN,
                        stamp: script.stamp.clone(),
                        code: Mutex::new(Code::Broken),
                    };
                    *session.cache.script.lock().await = Some(Arc::new(broken));
                    Err(unsolved())
                }
            }
        })
        .await
        .map_err(|_| unsolved())?
    }

    pub async fn unseal(
        self: &Arc<Self>,
        p: &Profile,
        format: &mut format::Format,
    ) -> Result<(), TrackError> {
        let mut names = Vec::new();
        let mut asked = Vec::new();
        if let Some((_, n)) = format.url.query_pairs().find(|(k, _)| k == "n") {
            names.push("n".to_owned());
            asked.push(("n", n.into_owned()));
        }
        if let Some(seal) = format.seal.take() {
            names.push(seal.name);
            asked.push(("sig", seal.signature));
        }
        if asked.is_empty() {
            return Ok(());
        }
        if asked.iter().any(|(_, challenge)| challenge.len() > 2048) {
            return Err(unsolved());
        }
        let solved = self.solve(p, asked).await?;
        let params: Vec<_> = names.iter().map(String::as_str).zip(solved).collect();
        playback::set(&mut format.url, &params);
        format.url = format::media_url(format.url.as_str())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    const PLAYER: &str = include_str!("../../reference/youtube/player.js");

    async fn session() -> Arc<Session> {
        let client = Client::new(crate::tls_roots().expect("CA"), Default::default());
        let options = Options {
            clients: Some(vec!["IOS".into()]),
            backup_clients: vec!["TV_SAMSUNG".into()],
            ..Default::default()
        };
        super::super::new(client, options)
            .await
            .expect("source")
            .session()
    }
    async fn install(session: &Session, code: &str) {
        *session.cache.script.lock().await = Some(Arc::new(Script {
            until: Instant::now() + BROKEN,
            stamp: "1".into(),
            code: Mutex::new(Code::Raw(code.into())),
        }));
    }
    fn response(cipher: &str) -> Value {
        json!({"streamingData":{"adaptiveFormats":[{
            "itag":251, "mimeType":"audio/webm; codecs=\"opus\"", "bitrate":1,
            "contentLength":"9", "signatureCipher":cipher}]}})
    }

    #[test]
    fn embedded_solver_is_the_published_one() {
        let versions = include_str!("data/ejs/SHA256SUMS");
        // Renovate proposes the new version there. The files must follow by hand.
        let upstream = include_str!("../../../bench/upstream.txt");
        assert!(versions.starts_with("# yt-dlp/ejs 0.9.0\n"));
        assert!(upstream.contains("\nyt-dlp/ejs 0.9.0 "));
        for (name, text) in [
            (
                "yt.solver.core.min.js",
                include_str!("data/ejs/yt.solver.core.min.js"),
            ),
            (
                "yt.solver.lib.min.js",
                include_str!("data/ejs/yt.solver.lib.min.js"),
            ),
        ] {
            let digest: String = Sha256::digest(text)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert!(versions.contains(&format!("{digest}  {name}")), "{name}");
        }
    }

    #[tokio::test]
    async fn protected_address_is_restored() {
        let s = session().await;
        let p = &s.profiles[1];
        assert!(p.sealed() && p.playable());
        install(&s, PLAYER).await;
        let url = "https%3A%2F%2Frr1.googlevideo.com%2Fvideoplayback%3Fn%3Dabc-1%26itag%3D251";
        let v = response(&format!("s=xx%3D21gis&sp=sig&url={url}"));
        // The first video goes through the analysis, the second uses its result.
        for _ in 0..2 {
            let f = s.select(p, &v, None).await.expect("solved").expect("audio");
            let query: Vec<_> = f.url.query_pairs().into_owned().collect();
            assert!(query.contains(&("n".into(), "1-cba".into())), "{query:?}");
            assert!(
                query.contains(&("sig".into(), "g12=xx".into())),
                "{query:?}"
            );
            assert!(f.seal.is_none());
        }
        // Nobody else receives a format that still has to be restored.
        assert!(s.select(&s.profiles[0], &v, None).await.is_err());

        for cipher in [
            "s=ab&sp=sig&url=https%3A%2F%2Fexample.com%2F",
            "s=ab&sp=SIG%26x&url=https%3A%2F%2Frr1.googlevideo.com%2F",
            "sp=sig&url=https%3A%2F%2Frr1.googlevideo.com%2F",
            "",
        ] {
            assert!(s.select(p, &response(cipher), None).await.is_err());
        }
    }

    #[tokio::test]
    async fn unreadable_script_is_not_analyzed_again() {
        let s = session().await;
        let v = response("s=abcd&url=https%3A%2F%2Frr1.googlevideo.com%2F");
        for code in ["", "var a;", "{", "for (;;", "throw 1"] {
            install(&s, code).await;
            for _ in 0..2 {
                assert!(s.select(&s.profiles[1], &v, None).await.is_err(), "{code}");
                let script = s.script(&s.profiles[1]).await.expect("kept");
                assert!(matches!(*script.code.lock().await, Code::Broken));
            }
        }
    }

    #[test]
    fn answers_are_checked() {
        let one = |kind, text: &str| {
            let v = json!([{"type":"result","data":{"ask":text}}]);
            answers(&v.to_string(), &[(kind, "ask")])
        };
        assert_eq!(one("n", "aZ0-_"), Some(vec!["aZ0-_".into()]));
        assert_eq!(one("sig", "a=.%3D"), Some(vec!["a=.%3D".into()]));
        let long = "a".repeat(2049);
        for (kind, text) in [
            ("n", ""),
            ("n", "a&b"),
            ("n", "é"),
            ("n", "enhanced_except_a"),
            ("n", &long[..257]),
            ("sig", "a b"),
            ("sig", "a#b"),
            ("sig", &long),
        ] {
            assert_eq!(one(kind, text), None, "{kind} {text}");
        }
        for output in [
            "",
            "[]",
            "{}",
            r#"[{"type":"error","error":"ask"}]"#,
            r#"[{"type":"result","data":{"ask":1}}]"#,
            r#"[{"type":"error","data":{"ask":"a"}}]"#,
        ] {
            assert_eq!(answers(output, &[("n", "ask")]), None, "{output}");
        }
    }

    // LVRS_PLAYERS: directory with real players, which do not belong to this repository, and the
    // answers of another engine in expected.json.
    #[tokio::test]
    #[ignore = "real player scripts, to provide"]
    async fn real_players() {
        let dir = std::path::PathBuf::from(std::env::var("LVRS_PLAYERS").expect("directory"));
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).expect("file");
        let expected: Value = serde_json::from_str(&read("expected.json")).expect("JSON");
        for (name, answers) in expected["responses"].as_object().expect("players") {
            let ask = |kind| json!({"type":kind, "requests":expected["requests"]});
            let start = Instant::now();
            let input = format!("{}\n{}", ask("player"), read(name));
            let out = evaluate(PROGRAM, &input).await.expect("analysis");
            let (first, ready) = out.split_once('\n').expect("two parts");
            assert_eq!(
                serde_json::from_str::<Value>(first).expect("JSON"),
                *answers
            );
            let analysis = start.elapsed();
            let start = Instant::now();
            let input = format!("{}\n{ready}", ask("preprocessed"));
            let out = evaluate(PROGRAM, &input).await.expect("computation");
            assert_eq!(out.split_once('\n').expect("two parts").0, first);
            println!("{name} {analysis:?} then {:?}", start.elapsed());
        }
    }
}
