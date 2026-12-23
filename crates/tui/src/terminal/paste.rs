use crate::ui::InputContext;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use futures::stream::Peekable;
use futures::{Stream, StreamExt, poll};
use std::io;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const INTERVAL: Duration = Duration::from_millis(12);
const MIN_EVENTS: usize = 3;
const MAX_BATCH_BYTES: usize = 64 * 1024;

// Some terminals send clipboard text as individual keys, including bare Enter
#[derive(Default)]
pub(super) struct PasteBurst {
    last: Option<Instant>,
    count: usize,
    carriage_return: bool,
}

fn text_key(event: &Event) -> Option<char> {
    let Event::Key(key) = event else { return None };
    if key.kind != KeyEventKind::Press {
        return None;
    }
    match key.code {
        KeyCode::Enter if key.modifiers.is_empty() => Some('\r'),
        KeyCode::Tab if key.modifiers.is_empty() => Some('\t'),
        // In Unix raw mode a line feed is delivered as Ctrl+J
        KeyCode::Char('j') if key.modifiers == KeyModifiers::CONTROL => Some('\n'),
        KeyCode::Char(c) if (key.modifiers - KeyModifiers::SHIFT).is_empty() => Some(c),
        _ => None,
    }
}

async fn queued_text(
    input: &mut Peekable<impl Stream<Item = io::Result<Event>> + Unpin>,
) -> Option<char> {
    let Poll::Ready(Some(Ok(event))) = poll!(Pin::new(input).peek()) else {
        return None;
    };
    text_key(event)
}

impl PasteBurst {
    pub fn active(&self) -> bool {
        self.count >= MIN_EVENTS
    }

    fn append(&mut self, text: &mut String, ch: char) {
        if ch != '\n' || !self.carriage_return {
            text.push(if ch == '\r' { '\n' } else { ch });
        }
        self.carriage_return = ch == '\r';
    }

    pub async fn filter(
        &mut self,
        event: Event,
        now: Instant,
        input: &mut Peekable<impl Stream<Item = io::Result<Event>> + Unpin>,
        context: InputContext,
    ) -> Option<Event> {
        let Some(ch) = text_key(&event) else {
            *self = Self::default();
            return Some(event);
        };
        if self
            .last
            .is_none_or(|last| now.duration_since(last) > INTERVAL)
        {
            *self = Self::default();
        }
        self.last = Some(now);
        self.count += 1;
        if !self.active() {
            let help = context == InputContext::EmptyPrompt && ch == '?';
            if !matches!(ch, '\r' | '\t') && !help {
                return Some(event);
            }
            // Submit an existing draft immediately after a pause
            if self.count == 1 && context == InputContext::Other {
                *self = Self::default();
                return Some(event);
            }
            // An ambiguous Enter must never activate a confirmation button
            let guard = context == InputContext::Confirmation && self.count > 1;
            if !guard
                && !matches!(
                    timeout_at(now + INTERVAL, Pin::new(&mut *input).peek()).await,
                    Ok(Some(Ok(next))) if text_key(next).is_some()
                )
            {
                *self = Self::default();
                return Some(event);
            }
        }
        self.count = MIN_EVENTS;
        let mut text = String::new();
        self.append(&mut text, ch);
        while text.len() < MAX_BATCH_BYTES
            && let Some(next) = queued_text(input).await
        {
            input.next().await;
            self.last = Some(Instant::now().max(now));
            self.append(&mut text, next);
        }
        (!text.is_empty()).then_some(Event::Paste(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Request;
    use crate::ui::{Action, App};
    use crossterm::event::KeyEvent;
    use futures::{StreamExt, stream};

    fn key(c: char) -> Event {
        Event::Key(match c {
            '\r' => KeyCode::Enter.into(),
            '\t' => KeyCode::Tab.into(),
            '\n' => KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            _ => KeyCode::Char(c).into(),
        })
    }

    #[tokio::test]
    async fn rapid_lines_stay_in_the_draft_until_a_separate_enter() {
        for (raw, expected) in [
            ("alpha\rbeta\rgamma", "alpha\nbeta\ngamma"),
            ("a\rb\rc\r", "a\nb\nc\n"),
            ("一\r\n二\r\r\n\t三", "一\n二\n\n    三"),
            ("a\nb\nc", "a\nb\nc"),
            ("/quit\rmore", "/quit\nmore"),
            ("?first\rsecond", "?first\nsecond"),
            ("\r\n\tfirst\rsecond", "\n    first\nsecond"),
            ("\t\rfirst", "    \nfirst"),
        ] {
            let mut app = App::default();
            let mut burst = PasteBurst::default();
            let mut input = stream::iter(raw.chars().map(|c| Ok(key(c)))).peekable();
            let mut now = Instant::now();
            while let Some(event) = input.next().await {
                if let Some(event) = burst
                    .filter(event.unwrap(), now, &mut input, app.input_context())
                    .await
                {
                    assert_eq!(
                        app.event(event),
                        Action::None,
                        "unexpected action for {raw:?}"
                    );
                }
                now += INTERVAL;
            }
            now = now.max(Instant::now()) + Duration::from_millis(13);
            let enter = burst
                .filter(key('\r'), now, &mut input, app.input_context())
                .await
                .unwrap();
            assert_eq!(
                app.event(enter),
                Action::Request(Request::Send(expected.into()))
            );
        }
    }

    #[tokio::test]
    async fn the_next_gap_starts_at_the_last_character_read_during_lookahead() {
        let mut burst = PasteBurst::default();
        let mut input = stream::iter([Ok(key('b'))]).peekable();
        let gap = Duration::from_millis(10);
        let start = Instant::now() - gap * 2;
        let context = InputContext::Other;
        assert_eq!(
            burst.filter(key('a'), start, &mut input, context).await,
            Some(key('a'))
        );
        assert_eq!(
            burst
                .filter(key('\r'), start + gap, &mut input, context)
                .await,
            Some(Event::Paste("\nb".into()))
        );
        assert_eq!(
            burst
                .filter(key('\r'), start + gap * 3, &mut input, context)
                .await,
            Some(Event::Paste("\n".into()))
        );
    }

    #[tokio::test]
    async fn separate_reads_at_the_threshold_preserve_crlf_and_do_not_send() {
        let mut app = App::default();
        let mut burst = PasteBurst::default();
        let mut input = stream::pending().peekable();
        let mut now = Instant::now();
        for c in "ab\r\nc\rd".chars() {
            if let Some(event) = burst
                .filter(key(c), now, &mut input, InputContext::Other)
                .await
            {
                assert_eq!(app.event(event), Action::None);
            }
            now += Duration::from_millis(12);
        }
        now += Duration::from_millis(1);
        let enter = burst
            .filter(key('\r'), now, &mut input, InputContext::Other)
            .await
            .unwrap();
        assert_eq!(
            app.event(enter),
            Action::Request(Request::Send("ab\nc\nd".into()))
        );
    }

    #[tokio::test]
    async fn a_single_character_followed_by_enter_still_submits_after_timeout() {
        let mut app = App::default();
        let mut burst = PasteBurst::default();
        let mut input = stream::pending().peekable();
        let now = Instant::now();
        let first = burst
            .filter(key('y'), now, &mut input, InputContext::Other)
            .await
            .unwrap();
        assert_eq!(app.event(first), Action::None);
        let enter = burst
            .filter(key('\r'), now, &mut input, InputContext::Other)
            .await
            .unwrap();
        assert_eq!(app.event(enter), Action::Request(Request::Send("y".into())));
        assert!(!burst.active());
    }

    #[tokio::test]
    async fn shortcuts_and_bracketed_paste_end_the_burst() {
        for event in [
            Event::Paste("one\r\ntwo".into()),
            Event::Key(KeyCode::Left.into()),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
            Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        ] {
            let mut burst = PasteBurst::default();
            let mut input = stream::pending().peekable();
            let now = Instant::now();
            for ch in "abc".chars() {
                burst
                    .filter(key(ch), now, &mut input, InputContext::Other)
                    .await;
            }
            assert!(burst.active());
            for event in [event, key('\r')] {
                assert_eq!(
                    burst
                        .filter(event.clone(), now, &mut input, InputContext::Other)
                        .await,
                    Some(event)
                );
            }
            assert!(!burst.active());
        }
    }

    #[tokio::test]
    async fn a_non_text_key_after_enter_is_preserved() {
        let mut burst = PasteBurst::default();
        let arrow = Event::Key(KeyCode::Up.into());
        let mut input = stream::iter([Ok(arrow.clone())]).peekable();
        let now = Instant::now();
        for event in [key('x'), key('\r')] {
            assert_eq!(
                burst
                    .filter(event.clone(), now, &mut input, InputContext::Other)
                    .await,
                Some(event)
            );
        }
        assert_eq!(input.next().await.unwrap().unwrap(), arrow);
    }

    #[tokio::test]
    async fn an_ambiguous_enter_cannot_confirm_a_dialog() {
        let mut burst = PasteBurst::default();
        let mut input = stream::empty().peekable();
        let now = Instant::now();
        assert_eq!(
            burst
                .filter(key('a'), now, &mut input, InputContext::Confirmation)
                .await,
            Some(key('a'))
        );
        assert_eq!(
            burst
                .filter(key('\r'), now, &mut input, InputContext::Confirmation)
                .await,
            Some(Event::Paste("\n".into()))
        );
        let later = now + Duration::from_millis(13);
        assert_eq!(
            burst
                .filter(key('\r'), later, &mut input, InputContext::Confirmation)
                .await,
            Some(key('\r'))
        );
    }
}
