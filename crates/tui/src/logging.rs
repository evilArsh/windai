use chrono::{Local, NaiveTime};
use std::collections::VecDeque;
use std::fmt::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::{Event, Level, Subscriber};
use tracing_log::NormalizeEvent;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::{SubscriberInitExt, TryInitError};
use tracing_subscriber::{Layer, Registry, reload};

const CAPACITY: usize = 500;
const MESSAGE_BYTES: usize = 4096;
const MESSAGE_LINES: usize = 64;
const DEFAULT_LEVEL: LevelFilter = LevelFilter::INFO;

pub struct Entry {
    pub time: NaiveTime,
    pub level: Level,
    pub target: String,
    pub message: String,
}

#[derive(Clone)]
pub struct History {
    pub level: LevelFilter,
    pub entries: VecDeque<Arc<Entry>>,
    /// Includes entries evicted from the buffer
    pub total: u64,
}

impl Default for History {
    fn default() -> Self {
        Self {
            level: DEFAULT_LEVEL,
            entries: VecDeque::new(),
            total: 0,
        }
    }
}

impl History {
    fn push(&mut self, entry: Entry) {
        if self.entries.len() == CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(Arc::new(entry));
        self.total += 1;
    }
}

#[derive(Default)]
struct Fields {
    text: String,
    after_message: bool,
    breaks: usize,
    truncated: bool,
}

impl Write for Fields {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.truncated {
            return Err(fmt::Error);
        }
        for ch in text.chars() {
            let ch = match ch {
                '\n' => {
                    self.breaks += 1;
                    '\n'
                }
                '\t' => ' ',
                c if c.is_control() => continue,
                c => c,
            };
            if self.text.len() + ch.len_utf8() > MESSAGE_BYTES || self.breaks >= MESSAGE_LINES {
                self.text.truncate(
                    self.text
                        .floor_char_boundary(MESSAGE_BYTES - '…'.len_utf8()),
                );
                self.text.push('…');
                self.truncated = true;
                return Err(fmt::Error);
            }
            self.text.push(ch);
        }
        Ok(())
    }
}

impl Fields {
    fn field(&mut self, name: &str, value: fmt::Arguments<'_>) -> fmt::Result {
        if name.starts_with("log.") || self.truncated {
            return Ok(());
        }
        if !self.text.is_empty() {
            self.write_char(if self.after_message { '\n' } else { ' ' })?;
        }
        self.after_message = name == "message";
        if !self.after_message {
            write!(self, "{name}=")?;
        }
        if matches!(
            name.to_ascii_lowercase().replace('-', "_").as_str(),
            "api_key"
                | "authorization"
                | "password"
                | "secret"
                | "token"
                | "access_token"
                | "refresh_token"
                | "cookie"
                | "base_url"
                | "url"
                | "headers"
                | "request_body"
                | "response_body"
        ) {
            return self.write_str("[redacted]");
        }
        self.write_fmt(value)
    }
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let _ = self.field(field.name(), format_args!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let _ = self.field(field.name(), format_args!("{value}"));
    }
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<History>>);

impl Capture {
    fn history(&self) -> MutexGuard<'_, History> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let metadata = event.normalized_metadata();
        let metadata = metadata.as_ref().unwrap_or_else(|| event.metadata());
        // Transport debug messages may already contain formatted service URLs or headers
        if *metadata.level() >= Level::DEBUG
            && matches!(
                metadata.target().split("::").next(),
                Some("reqwest" | "hyper" | "hyper_util" | "h2" | "rustls")
            )
        {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let entry = Entry {
            time: Local::now().time(),
            level: *metadata.level(),
            target: metadata
                .target()
                .chars()
                .take(256)
                .filter(|c| !c.is_control())
                .collect(),
            message: fields.text,
        };
        self.history().push(entry);
    }
}

pub struct Logger {
    capture: Capture,
    filter: reload::Handle<LevelFilter, Registry>,
}

impl Logger {
    fn subscriber() -> (impl Subscriber + Send + Sync, Self) {
        let (layer, filter) = reload::Layer::new(DEFAULT_LEVEL);
        let capture = Capture::default();
        let subscriber = Registry::default().with(layer).with(capture.clone());
        (subscriber, Self { capture, filter })
    }

    pub fn init() -> Result<Self, TryInitError> {
        let (subscriber, logger) = Self::subscriber();
        subscriber.try_init()?;
        Ok(logger)
    }

    pub fn set_level(&self, level: LevelFilter) -> Result<(), reload::Error> {
        self.filter.reload(level)?;
        self.capture.history().level = level;
        Ok(())
    }

    pub fn refresh(&self, displayed: &mut History) -> bool {
        let history = self.capture.history();
        if history.total == displayed.total && history.level == displayed.level {
            return false;
        }
        displayed.clone_from(&history);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn emit() {
        tracing::debug!(target: "native", count = 2, "debug value");
        log::debug!(target: "legacy", "debug {}", 3);
        log::warn!(target: "module::store", "cannot load {}", "demo");
        tracing::error!(target: "native", "error value");
    }

    #[test]
    fn filters_tracing_and_log_at_the_same_callsites_after_reload() {
        let (subscriber, logger) = Logger::subscriber();
        let _guard = subscriber.set_default();
        let mut history = History::default();
        assert!(!logger.refresh(&mut history));
        emit();
        assert!(logger.refresh(&mut history));
        assert_eq!(history.total, 2);
        assert_eq!(history.entries[0].target, "module::store");
        assert_eq!(history.entries[0].message, "cannot load demo");
        assert_eq!(history.entries[0].level, Level::WARN);
        assert_eq!(history.entries[1].target, "native");
        logger.set_level(LevelFilter::ERROR).unwrap();
        emit();
        logger.set_level(LevelFilter::OFF).unwrap();
        emit();
        assert!(logger.refresh(&mut history));
        assert_eq!(history.level, LevelFilter::OFF);
        assert_eq!(history.total, 3);
        logger.set_level(LevelFilter::DEBUG).unwrap();
        emit();
        tracing::trace!("hidden");
        logger.refresh(&mut history);
        assert_eq!(history.total, 7);
        assert_eq!(history.entries[3].message, "debug value\ncount=2");
        assert_eq!(history.entries[4].message, "debug 3");
        logger.set_level(LevelFilter::TRACE).unwrap();
        let dispatcher = tracing::dispatcher::get_default(Clone::clone);
        thread::spawn(move || {
            tracing::dispatcher::with_default(&dispatcher, || {
                log::debug!(target: "reqwest::connect", "connecting to https://private.invalid/");
                tracing::trace!(target: "hyper::client", "private address");
                tracing::trace!(
                    api_key = "secret-value",
                    base_url = "https://private.invalid/",
                    "from worker"
                );
                log::trace!("worker log");
            });
        })
        .join()
        .unwrap();
        logger.refresh(&mut history);
        assert_eq!(
            history.entries[7].message,
            "from worker\napi_key=[redacted] base_url=[redacted]"
        );
        assert_eq!(history.entries[8].message, "worker log");
        assert!(!logger.refresh(&mut history));
    }

    #[test]
    fn bounds_both_history_and_individual_messages_without_splitting_unicode() {
        let (subscriber, logger) = Logger::subscriber();
        let _guard = tracing::subscriber::set_default(subscriber);
        for i in 0..CAPACITY {
            tracing::info!(index = i, "entry");
        }
        tracing::warn!("\x1b[31m\t{}\x07", "ＯＫ".repeat(MESSAGE_BYTES));
        tracing::error!("{}", "line\n".repeat(MESSAGE_LINES + 1));
        let mut history = History::default();
        logger.refresh(&mut history);
        assert_eq!(history.entries.len(), CAPACITY);
        assert_eq!(history.entries[0].message, "entry\nindex=2");
        assert_eq!(history.total, CAPACITY as u64 + 2);
        let long = &history.entries[CAPACITY - 2].message;
        assert!(long.len() <= MESSAGE_BYTES && long.ends_with('…'));
        assert!(long.contains("ＯＫ") && !long.contains(char::is_control));
        let multiline = &history.entries[CAPACITY - 1].message;
        assert_eq!(multiline.lines().count(), MESSAGE_LINES);
        assert!(multiline.ends_with('…'));
    }
}
