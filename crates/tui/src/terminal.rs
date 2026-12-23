mod clipboard;
mod paste;

use crate::backend::{Backend, Request, Update};
use crate::logging::Logger;
use crate::ui::{Action, App, is_interrupt};
use crossterm::cursor::Show;
#[cfg(windows)]
use crossterm::event::EnableMouseCapture;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, Event, EventStream,
    KeyEventKind, MouseEvent, MouseEventKind,
};
#[cfg(unix)]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
#[cfg(unix)]
use crossterm::style::Print;
use crossterm::terminal::EndSynchronizedUpdate;
use crossterm::{SynchronizedUpdate, execute};
use futures::future::ready;
use futures::stream::FuturesUnordered;
use futures::{Stream, StreamExt};
use ratatui::DefaultTerminal;
use ratatui::text::Line;
use std::collections::VecDeque;
use std::io::{self, Write, stdout};
use std::panic;
use std::sync::Once;
use std::time::Duration;
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until, timeout};

struct Restore;

#[cfg(unix)]
const MOUSE_BUTTONS_AND_DRAG: &str = "\x1b[?1003l\x1b[?1002h\x1b[?1006h";

fn enable_input(mut output: impl Write) -> io::Result<()> {
    #[cfg(unix)]
    execute!(
        output,
        Print(MOUSE_BUTTONS_AND_DRAG),
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
        EnableBracketedPaste
    )?;
    #[cfg(windows)]
    execute!(output, EnableMouseCapture, EnableBracketedPaste)?;
    Ok(())
}

fn disable_input() {
    static DISABLE: Once = Once::new();
    DISABLE.call_once(|| {
        let _ = execute!(
            stdout(),
            EndSynchronizedUpdate,
            DisableMouseCapture,
            DisableBracketedPaste,
            Show
        );
        #[cfg(unix)]
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    });
}

impl Drop for Restore {
    fn drop(&mut self) {
        disable_input();
        ratatui::restore();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Exit {
    Normal,
    Forced,
}

#[cfg(unix)]
async fn exit_signal() -> io::Result<()> {
    let mut hangup = signal(SignalKind::hangup())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut quit = signal(SignalKind::quit())?;
    tokio::select! {
        _ = hangup.recv() => (),
        _ = interrupt.recv() => (),
        _ = terminate.recv() => (),
        _ = quit.recv() => (),
    }
    Ok(())
}

#[cfg(windows)]
async fn exit_signal() -> io::Result<()> {
    tokio::signal::ctrl_c().await
}

pub async fn run(backend: Backend, logger: Logger) -> io::Result<Exit> {
    let _restore = Restore;
    let mut terminal = ratatui::try_init()?;
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        disable_input();
        previous(info);
    }));
    enable_input(stdout())?;
    let mut input = EventStream::new();
    let (requests, commands) = mpsc::channel(32);
    let (updates, events) = mpsc::channel(8);
    let worker = tokio::spawn(backend.run(commands, updates));
    let result = tokio::select! {
        result = run_app(&mut terminal, &mut input, requests, events, logger) => result,
        signal = exit_signal() => signal,
    };
    let wait = async {
        tokio::select! {
            result = shutdown(worker, &mut input) => result,
            signal = exit_signal() => signal.map(|()| Exit::Forced),
        }
    };
    tokio::pin!(wait);
    let exit = match timeout(Duration::from_millis(150), &mut wait).await {
        Ok(exit) => exit?,
        Err(_) => {
            let _ = terminal.draw(|frame| {
                let mut row = frame.area();
                row.y += row.height / 2;
                row.height = 1;
                frame.render_widget(Line::from("Exiting…").centered(), row);
            });
            wait.await?
        }
    };
    if exit == Exit::Forced {
        return Ok(exit);
    }
    result.map(|()| exit)
}

async fn shutdown(
    mut worker: JoinHandle<()>,
    input: &mut (impl Stream<Item = io::Result<Event>> + Unpin),
) -> io::Result<Exit> {
    loop {
        tokio::select! {
            result = &mut worker => {
                result.map_err(io::Error::other)?;
                return Ok(Exit::Normal);
            }
            event = input.next() => match event {
                Some(Ok(Event::Key(key))) if is_interrupt(key) && key.kind != KeyEventKind::Release => {
                    worker.abort();
                    return Ok(Exit::Forced);
                }
                Some(Ok(_)) => (),
                _ => {
                    worker.await.map_err(io::Error::other)?;
                    return Ok(Exit::Normal);
                }
            },
        }
    }
}

async fn run_app(
    terminal: &mut DefaultTerminal,
    input: &mut EventStream,
    requests: Sender<Request>,
    mut updates: Receiver<Update>,
    logger: Logger,
) -> io::Result<()> {
    let mut app = App::default();
    logger.refresh(&mut app.logs);
    let mut input = input
        .filter(|event| {
            ready(match event {
                Ok(Event::Key(key)) => key.kind != KeyEventKind::Release,
                Ok(Event::Mouse(mouse)) => mouse.kind != MouseEventKind::Moved,
                _ => true,
            })
        })
        .peekable();
    let mut burst = paste::PasteBurst::default();
    let mut pending = VecDeque::new();
    let mut copies = FuturesUnordered::new();
    let mut ticks = interval(Duration::from_millis(55));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        let next_frame = Instant::now() + Duration::from_millis(16);
        let logs_visible = app.logs_visible();
        if logs_visible {
            logger.refresh(&mut app.logs);
        }
        stdout().sync_update(|_| terminal.draw(|frame| app.draw(frame)))??;
        let mut redraw_pending = false;
        loop {
            tokio::select! {
                _ = sleep_until(next_frame), if redraw_pending => break,
                event = input.next() => {
                    let Some(event) = event else {return Ok(())};
                    let event = burst.filter(event?, Instant::now(), &mut input, app.input_context()).await;
                    let Some(event) = event else { continue };
                    let motion = matches!(&event, Event::Mouse(MouseEvent {
                            kind: MouseEventKind::ScrollUp | MouseEventKind::ScrollDown | MouseEventKind::Drag(_),
                            ..
                        }));
                    match app.event(event) {
                        Action::Quit => return Ok(()),
                        Action::Request(request) => pending.push_back(request),
                        Action::Copy(text) => {
                            copies.clear();
                            copies.push(async move { clipboard::copy(&text).await });
                        }
                        Action::LogLevel(level) => match logger.set_level(level) {
                            Ok(()) => {
                                logger.refresh(&mut app.logs);
                            }
                            Err(error) => app.error(error.to_string()),
                        },
                        Action::None if motion || burst.active() => {
                            redraw_pending = true;
                            continue;
                        }
                        Action::None => (),
                    }
                }
                permit = requests.reserve(), if !pending.is_empty() => {
                    let permit = permit.map_err(|_| io::Error::other("Session service stopped"))?;
                    if let Some(request) = pending.pop_front() {
                        permit.send(request);
                    }
                    continue;
                }
                Some(copied) = copies.next(), if !copies.is_empty() => match copied {
                    Ok(()) => continue,
                    Err(error) => app.error(error.to_string()),
                },
                update = updates.recv() => {
                    let Some(update) = update else {return Err(io::Error::other("Session service stopped"))};
                    app.update(update);
                    while let Ok(update) = updates.try_recv() { app.update(update); }
                }
                _ = ticks.tick() => {
                    let changed = logs_visible && logger.refresh(&mut app.logs);
                    if !app.tick() && !changed {continue;}
                }
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use futures::{future, stream};

    #[tokio::test]
    async fn shutdown_waits_for_the_worker_after_regular_keys_and_end_of_input() {
        let worker = tokio::spawn(async { tokio::task::yield_now().await });
        let mut events = stream::iter([
            Ok(Event::Key(KeyCode::Esc.into())),
            Ok(Event::Key(KeyCode::Char('c').into())),
            Ok(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                KeyEventKind::Release,
            ))),
        ]);
        assert_eq!(shutdown(worker, &mut events).await.unwrap(), Exit::Normal);
    }

    #[tokio::test]
    async fn one_more_interrupt_forces_exit_during_shutdown() {
        let worker = tokio::spawn(future::pending::<()>());
        let mut events = stream::iter([
            Ok(Event::Key(KeyCode::Enter.into())),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            ))),
        ]);
        let result = timeout(Duration::from_secs(1), shutdown(worker, &mut events)).await;
        assert_eq!(result.unwrap().unwrap(), Exit::Forced);
    }
}
