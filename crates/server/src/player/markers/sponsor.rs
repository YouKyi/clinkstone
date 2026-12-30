//! Both services respond off the playback thread.
use super::{Action, Arc, Player, TrackInfo, Weak};
use serde_json::{Value, json};
use sources::http::{Client, Method, Request};
use std::time::Duration;

const LOG: &str = "com.github.topi314.sponsorblock.plugin.SponsorBlockPlugin";

pub(super) async fn load(
    weak: &Weak<Player>,
    key: &Arc<TrackInfo>,
    client: &Client,
    categories: &[String],
    duration: i64,
) {
    let video = &key.identifier;
    let segments = match segments(client, video, categories).await {
        Ok(v) => v,
        Err(cause) => {
            tracing::warn!(target: LOG,"SponsorBlock failed to load segments ({cause})");
            return;
        }
    };
    if !segments.is_empty()
        && let Some(player) = weak.upgrade()
    {
        player.with_hooks(key, |_| {
            player.plugin_event("SegmentsLoaded", json!({"segments":segments}))
        });
    }
    // PC-055. If the POST fails, keep the segments already received.
    let chapters = chapters(client, video, duration)
        .await
        .unwrap_or_else(|cause| {
            tracing::warn!(target: LOG,"SponsorBlock failed to load chapters ({cause})");
            Vec::new()
        });
    if let Some(player) = weak.upgrade() {
        player.with_hooks(key, |h| {
            if !chapters.is_empty() {
                player.plugin_event("ChaptersLoaded", json!({"chapters":chapters}));
            }
            for segment in segments {
                h.pending.push_back((
                    segment["start"].as_u64().unwrap_or_default(),
                    Action::Skip(segment),
                ));
            }
            for chapter in chapters {
                h.pending.push_back((
                    chapter["start"].as_u64().unwrap_or_default(),
                    Action::Chapter(chapter),
                ));
            }
            player.arm(key, h);
        });
    }
}

const INVALID: &str = "invalid response";

async fn segments(client: &Client, id: &str, categories: &[String]) -> Result<Vec<Value>, String> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("videoID", id)
        .append_pair("categories", &json!(categories).to_string())
        .finish();
    let data = request(
        client,
        Request::get(format!("https://sponsor.ajay.app/api/skipSegments?{query}")),
    )
    .await?;
    if data.is_null() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for row in data.as_array().ok_or(INVALID)?.iter().take(1024) {
        let ms = |v: &Value| {
            let time = v.as_f64()? as f32 * 1000.;
            (time.is_finite() && time >= 0. && time < i64::MAX as f32).then_some(time as i64)
        };
        let start = ms(&row["segment"][0]).ok_or(INVALID)?;
        let end = ms(&row["segment"][1]).ok_or(INVALID)?;
        let category = row["category"]
            .as_str()
            .filter(|s| s.len() <= 64)
            .ok_or(INVALID)?;
        if end > start {
            result.push(json!({"category":category,"start":start,"end":end}));
        }
    }
    Ok(result)
}

async fn request(client: &Client, mut req: Request) -> Result<Value, String> {
    req.cookies = false;
    tokio::time::timeout(Duration::from_secs(3), async {
        let response = client.request(req).await.map_err(|_| "connection failed")?;
        if matches!(response.status, 204 | 404) {
            return Ok(Value::Null);
        }
        if !response.success() {
            return Err(format!("HTTP {}", response.status));
        }
        let data = response
            .bytes(1024 * 1024)
            .await
            .map_err(|_| "cannot read")?;
        serde_json::from_slice(&data).map_err(|_| INVALID.to_owned())
    })
    .await
    .map_err(|_| "timed out")?
}

async fn chapters(client: &Client, id: &str, duration: i64) -> Result<Vec<Value>, String> {
    let mut req = Request::get("https://www.youtube.com/youtubei/v1/search?prettyPrint=false");
    req.method = Method::POST;
    req.headers.insert(
        "referer",
        "https://www.youtube.com".parse().map_err(|_| INVALID)?,
    );
    req.headers.insert(
        "content-type",
        "text/plain; charset=ISO-8859-1"
            .parse()
            .map_err(|_| INVALID)?,
    );
    req.body = json!({
        "context": {"client": {"clientName":"WEB","clientVersion":"2.20220502.01.00"}},
        "query": id
    })
    .to_string()
    .into();
    parse(&request(client, req).await?, id, duration).ok_or_else(|| INVALID.to_owned())
}

fn runs(v: &Value) -> Option<String> {
    v["runs"]
        .as_array()?
        .iter()
        .map(|r| r["text"].as_str())
        .collect()
}
fn parse(data: &Value, id: &str, duration: i64) -> Option<Vec<Value>> {
    let sections = data
        .pointer(
            "/contents/twoColumnSearchResultsRenderer/primaryContents/sectionListRenderer/contents",
        )?
        .as_array()?;
    let Some(video) = sections
        .iter()
        .filter_map(|s| s["itemSectionRenderer"]["contents"].as_array())
        .flatten()
        .map(|r| &r["videoRenderer"])
        .find(|r| r["videoId"] == id)
    else {
        return Some(vec![]);
    };
    let Some(cards) = video.pointer(
        "/expandableMetadata/expandableMetadataRenderer/expandedContent/horizontalCardListRenderer/cards",
    ) else {
        return Some(vec![]);
    };
    let mut chapters: Vec<Value> = Vec::new();
    for card in cards.as_array()?.iter().take(1024) {
        let item = &card["macroMarkersListItemRenderer"];
        let name = runs(&item["title"])?;
        let time = runs(&item["timeDescription"])?;
        let start = time
            .split(':')
            .try_fold(0i64, |seconds, part| {
                seconds
                    .checked_mul(60)?
                    .checked_add(part.trim_end().parse::<i64>().ok()?)
            })?
            .checked_mul(1000)?;
        if start < 0 {
            return None;
        }
        if let Some(last) = chapters.last_mut() {
            last["end"] = json!(start);
            last["duration"] = json!(start.checked_sub(last["start"].as_i64()?)?);
        }
        chapters.push(json!({"name":name,"start":start,"end":duration,"duration":duration.checked_sub(start)?}));
    }
    Some(chapters)
}
