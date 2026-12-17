//! Recording a run's input as it happens.
//!
//! The recorder sits beside the world, not inside it: it watches the
//! same events the simulation consumes and notes which tick each was
//! delivered before. That is the whole contract — a trace is the
//! external stimulus indexed by simulation tick, and the tick an event
//! carries is the number of steps that had already run when it arrived.
//!
//! It records **every** event the world was given, not the subset that
//! looks like user input. The world counts what it is told, including
//! repaint requests it ignores, and that count reaches the state digest;
//! a recording that quietly filtered would replay into a different
//! world and the digests would disagree with nothing to explain it.

use renew_event::{ExtendedEvent, WindowEvent};
use renew_trace::{Trace, TraceError, TraceHeader};

use crate::convert::{Unencodable, extended_to_trace, to_trace};

/// Collects events against the tick they were delivered before.
#[derive(Debug, Default)]
pub struct Recorder {
    events: Vec<(u64, renew_trace::TraceEvent)>,
    /// The first event this build could not write down. Kept rather than
    /// returned immediately so a recording fails once, at the end, with
    /// the run intact — a refusal mid-frame would abandon a session the
    /// person was in the middle of.
    refused: Option<Unencodable>,
}

impl Recorder {
    /// Note one event, delivered before the step numbered `tick`.
    pub fn event(&mut self, tick: u64, event: WindowEvent) {
        match to_trace(event) {
            Ok(encoded) => self.events.push((tick, encoded)),
            Err(refusal) => {
                self.refused.get_or_insert(refusal);
            }
        }
    }

    /// Note one extended event, delivered before the step numbered
    /// `tick`. Only the pointer leaving the window is input a replay
    /// needs; the others are left out on purpose (see
    /// [`extended_to_trace`]).
    pub fn extended(&mut self, tick: u64, event: ExtendedEvent) {
        if let Some(encoded) = extended_to_trace(event) {
            self.events.push((tick, encoded));
        }
    }

    /// How many events have been recorded so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether nothing has been recorded yet.
    ///
    /// A run that ends with an empty recording is legal — a session in
    /// which nobody touched anything is a real session, and its trace
    /// replays to a world that also did nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Close the recording.
    ///
    /// # Errors
    ///
    /// Returns the trace crate's own refusal when the header or the
    /// event sequence does not satisfy the format — the same check a
    /// reader would apply, run here so a recorder can never write a file
    /// its own reader rejects.
    pub fn finish(self, header: TraceHeader) -> Result<Trace, RecordError> {
        if let Some(refusal) = self.refused {
            return Err(RecordError::Unencodable(refusal));
        }
        Trace::new(header, self.events).map_err(RecordError::Malformed)
    }
}

/// Why a recording could not be closed.
#[derive(Debug)]
pub enum RecordError {
    /// An event arrived that this build has no encoding for.
    Unencodable(Unencodable),
    /// The recorded sequence does not satisfy the format.
    Malformed(TraceError),
}

impl core::fmt::Display for RecordError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Unencodable(refusal) => write!(f, "{refusal}"),
            Self::Malformed(error) => write!(f, "the recording is not a valid trace: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RecordError, Recorder};
    use renew_event::{ExtendedEvent, PointerButton, ScrollDelta, WindowEvent};
    use renew_trace::{TraceEvent, TraceHeader};

    fn header(ticks: u64) -> TraceHeader {
        TraceHeader::new("demo", ticks, 16_666_667, 4).expect("valid header")
    }

    /// A fresh recorder holds nothing, and says so.
    #[test]
    fn a_new_recorder_is_empty() {
        let recorder = Recorder::default();
        assert_eq!(recorder.len(), 0);
        assert_eq!(recorder.len(), 0);
    }

    /// An empty session is a legal trace with no events.
    #[test]
    fn an_empty_recording_closes_into_an_empty_trace() {
        let trace = Recorder::default().finish(header(3)).expect("legal");
        assert_eq!(trace.events(), []);
    }

    /// Events are kept in delivery order against their tick, and every
    /// window event is recorded, repaint requests included.
    #[test]
    fn events_are_recorded_against_their_tick_in_order() {
        let mut recorder = Recorder::default();
        recorder.event(0, WindowEvent::RedrawRequested);
        recorder.event(
            2,
            WindowEvent::PointerButton {
                button: PointerButton::Left,
                pressed: true,
            },
        );
        recorder.event(2, WindowEvent::CloseRequested);
        assert!(!recorder.is_empty());
        assert_eq!(recorder.len(), 3);
        let trace = recorder.finish(header(5)).expect("legal");
        let events = trace.events();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0], (0, TraceEvent::RedrawRequested));
        assert_eq!(events[2], (2, TraceEvent::CloseRequested));
    }

    /// Only the pointer leaving is recorded from the extended vocabulary.
    #[test]
    fn only_the_pointer_leaving_is_recorded_from_extended_events() {
        let mut recorder = Recorder::default();
        recorder.extended(1, ExtendedEvent::CursorEntered);
        recorder.extended(1, ExtendedEvent::Occluded(true));
        recorder.extended(
            1,
            ExtendedEvent::Scroll(ScrollDelta::Lines { x: 0.0, y: 1.0 }),
        );
        assert_eq!(recorder.len(), 0);
        recorder.extended(2, ExtendedEvent::CursorLeft);
        assert_eq!(recorder.len(), 1);
        let trace = recorder.finish(header(2)).expect("legal");
        assert_eq!(trace.events(), &[(2, TraceEvent::CursorLeft)]);
    }

    /// An event the format cannot hold fails the recording at the end,
    /// naming the shape, and does not stop later events being noted.
    #[test]
    fn an_unencodable_event_fails_the_recording_at_finish() {
        let mut recorder = Recorder::default();
        recorder.event(
            0,
            WindowEvent::Wheel {
                dx: f32::NAN,
                dy: 0.0,
            },
        );
        recorder.event(1, WindowEvent::Focused(true));
        assert_eq!(recorder.len(), 1);
        let error = recorder
            .finish(header(2))
            .expect_err("a refused event must fail the recording");
        assert!(matches!(error, RecordError::Unencodable(_)), "{error:?}");
        let shown = error.to_string();
        assert!(shown.contains("no trace encoding"), "{shown}");
    }

    /// The first refusal is the one reported.
    #[test]
    fn the_first_refusal_is_kept() {
        let mut recorder = Recorder::default();
        recorder.event(
            0,
            WindowEvent::Wheel {
                dx: f32::NAN,
                dy: 0.0,
            },
        );
        recorder.event(
            0,
            WindowEvent::ScaleFactorChanged {
                scale: f64::INFINITY,
            },
        );
        let error = recorder
            .finish(header(1))
            .expect_err("a refused event must fail the recording");
        let wheel = renew_event::shape_index(&WindowEvent::Wheel { dx: 0.0, dy: 0.0 });
        assert!(
            matches!(error, RecordError::Unencodable(first) if first.shape == wheel),
            "{error:?}"
        );
    }

    /// A sequence the format refuses (an event past the run's end) is
    /// reported as a malformed recording with the reader's reason.
    #[test]
    fn events_past_the_end_of_the_run_are_a_malformed_recording() {
        let mut recorder = Recorder::default();
        recorder.event(9, WindowEvent::CloseRequested);
        let error = recorder
            .finish(header(2))
            .expect_err("an event past the end must be refused");
        assert!(matches!(error, RecordError::Malformed(_)), "{error:?}");
        assert!(
            error
                .to_string()
                .starts_with("the recording is not a valid trace")
        );
    }
}
