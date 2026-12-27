mod finalize;
mod pending;
mod start;

pub(super) use finalize::spawn_finalization;
pub(super) use pending::spawn_pending_delivery;
pub(super) use start::{spawn_start, StartJob};

use super::contract::{VoiceInternalEvent, VoiceInternalEventSink};
use super::resources::SessionCancellation;
use crate::audio::AudioQueueMonitor;
use std::sync::Arc;
use std::time::Duration;

// Both waits belong to the recording, not the lifetime of the ASR task.
pub(super) async fn watch_recording(
    events: VoiceInternalEventSink,
    session_id: u64,
    queue: Arc<AudioQueueMonitor>,
    stopped: Arc<SessionCancellation>,
    duration: Duration,
) {
    let event = tokio::select! {
        biased;
        _ = stopped.cancelled() => return,
        _ = queue.overflowed() => VoiceInternalEvent::AudioOverflow { session_id },
        _ = tokio::time::sleep(duration) => VoiceInternalEvent::DeadlineReached { session_id },
    };
    tokio::select! {
        biased;
        _ = stopped.cancelled() => {}
        _ = events.send(event) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::contract::ActorMessage;
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn cancelled_recording_deadline_does_not_fire() {
        let (tx, mut rx) = mpsc::channel(1);
        let cancellation = Arc::new(SessionCancellation::default());
        cancellation.cancel();
        watch_recording(
            VoiceInternalEventSink::new(tx.clone()),
            1,
            Arc::default(),
            cancellation,
            Duration::ZERO,
        )
        .await;
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn active_recording_deadline_fires_when_elapsed() {
        let (tx, mut rx) = mpsc::channel(1);
        watch_recording(
            VoiceInternalEventSink::new(tx.clone()),
            8,
            Arc::default(),
            Arc::default(),
            Duration::ZERO,
        )
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(ActorMessage::Internal(
                VoiceInternalEvent::DeadlineReached { session_id: 8 }
            ))
        ));
    }

    #[tokio::test]
    async fn overflow_wins_over_deadline_and_reports_once_for_the_right_session() {
        let (tx, mut rx) = mpsc::channel(2);
        let queue = Arc::new(AudioQueueMonitor::default());
        queue.simulate_overflow();
        watch_recording(
            VoiceInternalEventSink::new(tx.clone()),
            9,
            queue,
            Arc::default(),
            Duration::ZERO,
        )
        .await;
        assert!(matches!(
            rx.try_recv(),
            Ok(ActorMessage::Internal(VoiceInternalEvent::AudioOverflow {
                session_id: 9
            }))
        ));
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn stopping_releases_every_waiting_audio_monitor() {
        let (tx, mut rx) = mpsc::channel(1);
        let sink = VoiceInternalEventSink::new(tx.clone());
        for session_id in 1..=1_000 {
            let queue = Arc::new(AudioQueueMonitor::default());
            let weak = Arc::downgrade(&queue);
            let stopped = Arc::new(SessionCancellation::default());
            let task = tokio::spawn(watch_recording(
                sink.clone(),
                session_id,
                queue,
                stopped.clone(),
                Duration::from_secs(120),
            ));
            tokio::task::yield_now().await;
            stopped.cancel();
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap();
            assert!(weak.upgrade().is_none());
        }
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}
