//! Optional desktop pacing. Input timing, focus checks and confirmations
//! still run in the dispatch path after any wait.
use std::time::{Duration, Instant};

pub(super) enum Pace {
    Normal,
    Fast(Option<Instant>),
    Careful(Option<Settling>),
}

pub(super) struct Settling {
    action: Instant,
    ready: bool,
    sample: Option<(Instant, Vec<u8>)>,
}

impl Pace {
    pub(super) fn action(&mut self, now: Instant) {
        match self {
            Self::Normal => {}
            Self::Fast(after) => *after = Some(now),
            Self::Careful(wait) => {
                *wait = Some(Settling {
                    action: now,
                    ready: false,
                    sample: None,
                })
            }
        }
    }

    pub(super) fn reset(&mut self) {
        match self {
            Self::Normal => {}
            Self::Fast(after) => *after = None,
            Self::Careful(wait) => *wait = None,
        }
    }

    pub(super) fn watching(&self) -> bool {
        matches!(self, Self::Careful(Some(_)))
    }

    pub(super) fn settling(&self) -> bool {
        matches!(self, Self::Careful(Some(wait)) if !wait.ready)
    }

    pub(super) fn timed_out(&self) -> bool {
        matches!(self, Self::Careful(Some(wait)) if !wait.ready && wait.action.elapsed() >= Duration::from_secs(2))
    }

    pub(super) fn changed(&mut self) {
        if let Self::Careful(Some(wait)) = self {
            wait.ready = false;
            wait.sample = None;
        }
    }

    pub(super) fn interval(&self) -> Duration {
        match self {
            Self::Fast(Some(at)) if at.elapsed() < Duration::from_secs(1) => Duration::from_millis(100),
            _ => Duration::from_millis(250),
        }
    }

    /// Advance the post-action observation and report whether Careful
    /// needs a new baseline for positional commands.
    pub(super) fn new_scene(&mut self, captured: Instant, pixels: &[u8], queued: bool) -> bool {
        match self {
            Self::Fast(Some(at)) if captured > *at => *self = Self::Fast(None),
            Self::Careful(Some(wait)) if captured > wait.action => {
                // Only compare post-mask frames. A repeated buffer cannot
                // advance the quiet interval, even if read on a later tick.
                if let Some((since, previous)) = &wait.sample {
                    if captured <= *since {
                        return false;
                    }
                    if previous == pixels {
                        if captured.duration_since(*since) >= Duration::from_millis(200)
                            && captured.duration_since(wait.action) >= Duration::from_millis(450)
                        {
                            // A later repaint can still invalidate queued
                            // input before the next idle transport poll.
                            if queued {
                                wait.ready = true;
                            } else {
                                *self = Self::Careful(None);
                            }
                        }
                        return false;
                    }
                }
                wait.ready = false;
                wait.sample = Some((captured, pixels.to_vec()));
                return true;
            }
            _ => {}
        }
        false
    }
}
