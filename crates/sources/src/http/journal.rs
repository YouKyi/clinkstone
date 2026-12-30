//! The replay checks the events before any server filter.
use std::sync::{Arc, Mutex};
use tracing::{
    Metadata, Subscriber,
    span::{Attributes, Id, Record},
};

#[derive(Default, Clone)]
pub(crate) struct Journal(pub(crate) Arc<Mutex<String>>);

impl Subscriber for Journal {
    fn enabled(&self, m: &Metadata<'_>) -> bool {
        m.module_path().is_some_and(|p| {
            p.starts_with("sources::youtube")
                || p.starts_with("sources::rotation")
                || p.starts_with("sources::http")
        })
    }
    fn event(&self, event: &tracing::Event<'_>) {
        use std::fmt::Write;
        let m = event.metadata();
        let mut lines = self.0.lock().expect("journal");
        assert!(lines.len() < 1 << 20);
        assert!(
            m.target().contains('.') && !m.target().contains("::"),
            "Java class expected"
        );
        write!(&mut lines, "{} {} ", m.level(), m.target()).expect("level");
        event.record(
            &mut |_: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                writeln!(&mut lines, "{value:?}").expect("event");
            },
        );
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}
