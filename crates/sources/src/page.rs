//! The resume point describes a provider page and the number of titles already
//! returned in that page. No continuation URL is followed.
use crate::Track;
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
pub struct Cursor {
    pub(crate) offset: usize,
    pub(crate) skip: usize,
    pub(crate) token: Option<String>,
    pub(crate) title: String,
    pub(crate) client: String,
    pub(crate) selected: bool,
}

pub struct Page {
    pub size: usize,
    pub current: Cursor,
    pub next: Option<Cursor>,
}

impl Page {
    pub(crate) fn advance(&mut self, rows: &mut Vec<Track>, count: usize, total: i64) {
        let end = self.current.offset.saturating_add(count);
        self.slice(rows, (count > 0 && (end as i64) < total).then_some(end));
    }

    // A natural page can be larger than the one requested.
    pub(crate) fn slice(&mut self, rows: &mut Vec<Track>, following: Option<usize>) {
        let start = self.current.skip.min(rows.len());
        rows.drain(..start);
        self.next = if rows.len() > self.size {
            rows.truncate(self.size);
            Some(Cursor {
                offset: self.current.offset,
                skip: start + self.size,
                ..Default::default()
            })
        } else {
            following.map(|offset| Cursor {
                offset,
                ..Default::default()
            })
        };
    }
}
