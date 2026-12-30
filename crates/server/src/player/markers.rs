use super::*;
use crate::known;
use ::player::MarkerState;
use std::collections::VecDeque;
mod sponsor;

enum Action {
    Line(usize, Value),
    Chapter(Value),
    Skip(Value),
}
#[derive(Default)]
pub(super) struct Hooks {
    pending: VecDeque<(u64, Action)>,
    task: Option<AbortHandle>,
    lyrics_revision: u64,
}
impl Drop for Hooks {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Player {
    pub fn current_track(&self) -> Option<(Arc<TrackInfo>, Arc<EncodedTrack>)> {
        let id = self.engine.status().track?.info;
        let track = lock(&self.metadata)
            .iter()
            .find(|m| m.matches(&id))?
            .track
            .clone();
        Some((id, track))
    }
    fn plugin_event(&self, name: &str, mut data: Value) {
        data["op"] = json!("event");
        data["type"] = json!(name);
        data["guildId"] = json!(self.guild.to_string());
        self.send(data.to_string(), false);
    }
    fn with_hooks(&self, id: &Arc<TrackInfo>, f: impl FnOnce(&mut Hooks)) {
        let mut list = lock(&self.metadata);
        let Some(meta) = list.iter_mut().find(|m| m.matches(id)) else {
            return;
        };
        if *self.removed.borrow()
            || self
                .engine
                .status()
                .track
                .is_none_or(|t| !Arc::ptr_eq(&t.info, id))
        {
            return;
        }
        f(meta.hooks.get_or_insert_with(Default::default));
    }
    fn arm(&self, id: &Arc<TrackInfo>, hooks: &mut Hooks) {
        hooks.pending.make_contiguous().sort_by_key(|(at, _)| *at);
        self.engine
            .marker(id, hooks.pending.front().map(|(at, _)| *at));
    }

    pub(super) fn start_plugins(self: &Arc<Self>, p: &Playing) {
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let Some(settings) = lock(&session)
            .plugins
            .as_ref()
            .and_then(|map| map.get(&self.guild))
            .cloned()
        else {
            return;
        };
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let Some((id, track)) = self
            .current_track()
            .filter(|(id, _)| Arc::ptr_eq(id, &p.info))
        else {
            return;
        };
        let categories = settings
            .categories
            .filter(|_| track.source_name == "youtube");
        if categories.is_none() && settings.lyrics.is_none() {
            return;
        }
        let weak = Arc::downgrade(self);
        let duration = p.duration;
        self.with_hooks(&id, |hooks| {
            let key = id.clone();
            let revision = hooks.lyrics_revision;
            let task = self.runtime.spawn(async move {
                let segments = async {
                    if let Some(categories) = categories
                        && let Some(client) =
                            app.audio.known.as_ref().and_then(|k| k.client.as_ref())
                    {
                        sponsor::load(&weak, &key, client, &categories, duration).await;
                    }
                };
                let lines = async {
                    if let Some(skip) = settings.lyrics
                        && let Ok(result) = known::lyrics(&app, &track, skip).await
                        && let Some(player) = weak.upgrade()
                    {
                        player.loaded_lyrics(&key, revision, result);
                    }
                };
                tokio::join!(segments, lines);
            });
            hooks.task = Some(task.abort_handle());
        });
    }

    pub async fn subscribe(&self, skip: bool) -> Result<()> {
        let Some((id, track)) = self.current_track() else {
            return Ok(());
        };
        let app = self.app.upgrade().ok_or_else(missing)?;
        let mut revision = 0;
        self.with_hooks(&id, |hooks| {
            hooks.lyrics_revision = hooks.lyrics_revision.wrapping_add(1);
            revision = hooks.lyrics_revision;
        });
        let result = known::lyrics(&app, &track, skip).await?;
        self.loaded_lyrics(&id, revision, result);
        Ok(())
    }
    fn loaded_lyrics(&self, id: &Arc<TrackInfo>, revision: u64, result: Option<Value>) {
        self.with_hooks(id, |h| {
            if revision != h.lyrics_revision {
                return;
            }
            let Some(session) = self.session.upgrade() else {
                return;
            };
            if lock(&session)
                .plugins
                .as_ref()
                .and_then(|m| m.get(&self.guild))
                .and_then(|g| g.lyrics)
                .is_none()
            {
                return;
            }
            h.pending
                .retain(|(_, action)| !matches!(action, Action::Line(..)));
            let mut lyrics = result.unwrap_or_default();
            if lyrics["lines"]
                .as_array()
                .is_some_and(|lines| !lines.is_empty())
            {
                self.plugin_event("LyricsFoundEvent", json!({"lyrics":lyrics}));
                if let Value::Array(lines) = lyrics["lines"].take() {
                    for (i, line) in lines.into_iter().enumerate() {
                        let at = line["timestamp"].as_u64().unwrap_or_default();
                        h.pending.push_back((at, Action::Line(i, line)));
                    }
                }
            } else {
                self.plugin_event("LyricsNotFoundEvent", json!({}));
            }
            self.arm(id, h);
        });
    }

    pub(super) fn marker(&self, p: &Playing, state: MarkerState) {
        self.with_hooks(&p.info, |h| {
            let mut skipped = state != MarkerState::Reached;
            while let Some((_, action)) = h.pending.pop_front_if(|(at, _)| *at <= p.position) {
                match action {
                    Action::Skip(segment) => {
                        if let Some(end) = segment["end"].as_i64() {
                            self.engine.seek_for(Some(&p.info), end);
                            self.plugin_event("SegmentSkipped", json!({"segment":segment}));
                        }
                    }
                    Action::Chapter(chapter) => {
                        self.plugin_event("ChapterStarted", json!({"chapter":chapter}))
                    }
                    Action::Line(index, line) => self.plugin_event(
                        "LyricsLineEvent",
                        json!({"lineIndex":index,"line":line,"skipped":skipped}),
                    ),
                }
                skipped = true;
            }
            self.engine
                .marker(&p.info, h.pending.front().map(|(at, _)| *at));
        });
    }
}
