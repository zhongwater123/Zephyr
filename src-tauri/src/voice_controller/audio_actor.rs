use super::resources::SessionCancellation;
use crate::audio::{AudioQueueMonitor, IncidentAudioTap, Recorder};
use crate::provider::{AudioChunk, AudioStreamInfo};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

const AUDIO_CONTROL_CAPACITY: usize = 4;

struct CaptureRequest {
    chunk_duration_ms: u16,
    chunk_sender: mpsc::Sender<AudioChunk>,
    queue_monitor: Arc<AudioQueueMonitor>,
    incident_tap: Option<IncidentAudioTap>,
    cancellation: Arc<SessionCancellation>,
}

enum AudioCommand {
    Start {
        session_id: u64,
        request: CaptureRequest,
        response: oneshot::Sender<Result<AudioStreamInfo, String>>,
    },
    Stop {
        session_id: u64,
        response: oneshot::Sender<Result<Duration, String>>,
    },
    Cancel {
        session_id: u64,
        response: oneshot::Sender<()>,
    },
    Shutdown {
        response: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
pub(super) struct AudioSessionHandle {
    tx: mpsc::Sender<AudioCommand>,
}

impl AudioSessionHandle {
    pub(super) fn spawn() -> Self {
        let (tx, rx) = mpsc::channel(AUDIO_CONTROL_CAPACITY);
        tauri::async_runtime::spawn(AudioSessionActor { rx }.run(|request| {
            Recorder::start_streaming(
                request.chunk_duration_ms,
                request.chunk_sender,
                request.queue_monitor,
                request.incident_tap,
                || request.cancellation.is_cancelled(),
            )
            .map_err(|error| error.to_string())
        }));
        Self { tx }
    }

    pub(super) async fn start(
        &self,
        session_id: u64,
        chunk_duration_ms: u16,
        chunk_sender: mpsc::Sender<AudioChunk>,
        queue_monitor: Arc<AudioQueueMonitor>,
        incident_tap: Option<IncidentAudioTap>,
        cancellation: Arc<SessionCancellation>,
    ) -> Result<AudioStreamInfo, String> {
        let (response, result) = oneshot::channel();
        self.tx
            .send(AudioCommand::Start {
                session_id,
                request: CaptureRequest {
                    chunk_duration_ms,
                    chunk_sender,
                    queue_monitor,
                    incident_tap,
                    cancellation,
                },
                response,
            })
            .await
            .map_err(|_| "音频执行器不可用".to_string())?;
        result
            .await
            .map_err(|_| "音频执行器未返回启动结果".to_string())?
    }

    pub(super) async fn stop(&self, session_id: u64) -> Result<Duration, String> {
        let (response, result) = oneshot::channel();
        self.tx
            .send(AudioCommand::Stop {
                session_id,
                response,
            })
            .await
            .map_err(|_| "音频执行器不可用".to_string())?;
        result
            .await
            .map_err(|_| "音频执行器未返回停止结果".to_string())?
    }

    pub(super) async fn cancel(&self, session_id: u64) {
        let (response, result) = oneshot::channel();
        if self
            .tx
            .send(AudioCommand::Cancel {
                session_id,
                response,
            })
            .await
            .is_ok()
        {
            let _ = result.await;
        }
    }

    pub(super) fn request_cancel(&self, session_id: u64) -> Result<(), String> {
        let (response, _result) = oneshot::channel();
        self.tx
            .try_send(AudioCommand::Cancel {
                session_id,
                response,
            })
            .map_err(|error| format!("音频取消请求未入队: {error}"))
    }

    pub(super) async fn shutdown(&self) {
        let (response, result) = oneshot::channel();
        if self
            .tx
            .send(AudioCommand::Shutdown { response })
            .await
            .is_ok()
        {
            let _ = result.await;
        }
    }
}

struct AudioSessionActor {
    rx: mpsc::Receiver<AudioCommand>,
}

struct Recording<S> {
    id: u64,
    cancellation: Arc<SessionCancellation>,
    recorder: Recorder<S>,
}

type StopReply = oneshot::Sender<Result<Duration, String>>;

impl<S: Send + 'static> Recording<S> {
    async fn close(self, reply: Option<StopReply>) {
        let result = self
            .recorder
            .stop_streaming()
            .map_err(|error| error.to_string());
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
        // CPAL can join a device thread in Drop. Let ASR proceed immediately,
        // but don't open another microphone until teardown actually completes.
        if let Err(error) = tokio::task::spawn_blocking(move || drop(self.recorder)).await {
            log::error!("audio stream teardown failed: {error}");
        }
    }
}

impl AudioSessionActor {
    async fn run<S: Send + 'static>(
        mut self,
        open: impl Fn(CaptureRequest) -> Result<(Recorder<S>, AudioStreamInfo), String>
            + Clone
            + Send
            + 'static,
    ) {
        let mut active: Option<Recording<S>> = None;
        loop {
            // A full control mailbox cannot prevent token cancellation.
            let command = if let Some(recording) = &active {
                tokio::select! {
                    biased;
                    _ = recording.cancellation.cancelled() => {
                        if let Some(recording) = active.take() {
                            recording.close(None).await;
                        }
                        continue;
                    }
                    command = self.rx.recv() => command,
                }
            } else {
                self.rx.recv().await
            };
            let Some(command) = command else { break };
            match command {
                AudioCommand::Start {
                    session_id,
                    request,
                    response,
                } => {
                    if request.cancellation.is_cancelled() || response.is_closed() {
                        let _ = response.send(Err("录音启动已取消".to_string()));
                        continue;
                    }
                    if active.is_some() {
                        let _ = response.send(Err("已有录音会话占用音频设备".to_string()));
                        continue;
                    }
                    let cancellation = request.cancellation.clone();
                    let open = open.clone();
                    let started = tokio::task::spawn_blocking(move || open(request))
                        .await
                        .map_err(|error| format!("音频执行器启动失败: {error}"))
                        .and_then(|result| result);
                    match started {
                        Ok((recorder, info)) => {
                            let recording = Recording {
                                id: session_id,
                                cancellation,
                                recorder,
                            };
                            if recording.cancellation.is_cancelled() {
                                let _ = response.send(Err("录音启动已取消".to_string()));
                                recording.close(None).await;
                            } else if response.send(Ok(info)).is_err() {
                                recording.close(None).await;
                            } else {
                                active = Some(recording);
                            }
                        }
                        Err(message) => {
                            let _ = response.send(Err(message));
                        }
                    }
                }
                AudioCommand::Stop {
                    session_id,
                    response,
                } => {
                    if let Some(recording) = active.take_if(|r| r.id == session_id) {
                        recording.close(Some(response)).await;
                    } else {
                        let _ = response.send(Err("录音会话已过期".to_string()));
                    }
                }
                AudioCommand::Cancel {
                    session_id,
                    response,
                } => {
                    if let Some(recording) = active.take_if(|r| r.id == session_id) {
                        recording.close(None).await;
                    }
                    let _ = response.send(());
                }
                AudioCommand::Shutdown { response } => {
                    if let Some(recording) = active.take() {
                        recording.close(None).await;
                    }
                    let _ = response.send(());
                    break;
                }
            }
        }
        if let Some(recording) = active {
            recording.close(None).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Device {
        closed: mpsc::UnboundedSender<()>,
        hold: Option<std::sync::mpsc::Receiver<()>>,
    }

    impl Drop for Device {
        fn drop(&mut self) {
            if let Some(hold) = &self.hold {
                let _ = hold.recv_timeout(Duration::from_secs(3));
            }
            let _ = self.closed.send(());
        }
    }

    fn simulated_actor(
        hold: Option<std::sync::mpsc::Receiver<()>>,
    ) -> (AudioSessionHandle, mpsc::UnboundedReceiver<()>) {
        let (tx, rx) = mpsc::channel(AUDIO_CONTROL_CAPACITY);
        let (closed, events) = mpsc::unbounded_channel();
        let hold = Arc::new(std::sync::Mutex::new(hold));
        tokio::spawn(AudioSessionActor { rx }.run(move |request| {
            let device = Device {
                closed: closed.clone(),
                hold: hold.lock().unwrap().take(),
            };
            Ok((
                Recorder::simulated(device, request.chunk_sender, request.queue_monitor),
                AudioStreamInfo {
                    sample_rate: 16000,
                    channels: 1,
                    encoding: "pcm_s16le",
                    chunk_duration_ms: request.chunk_duration_ms,
                },
            ))
        }));
        (AudioSessionHandle { tx }, events)
    }

    async fn start(
        audio: &AudioSessionHandle,
        id: u64,
        token: Arc<SessionCancellation>,
    ) -> Result<mpsc::Receiver<AudioChunk>, String> {
        let (tx, rx) = mpsc::channel(4);
        audio.start(id, 1, tx, Arc::default(), None, token).await?;
        Ok(rx)
    }

    #[tokio::test]
    async fn stale_stop_and_second_start_preserve_the_current_recording() {
        let (audio, mut closed) = simulated_actor(None);
        let mut chunks = start(&audio, 8, Arc::default()).await.unwrap();
        assert!(start(&audio, 9, Arc::default()).await.is_err());
        assert!(audio.stop(7).await.is_err());
        audio.cancel(7).await;
        assert!(closed.try_recv().is_err());
        audio.stop(8).await.unwrap();
        assert!(chunks.try_recv().unwrap().is_final);
        assert!(chunks.recv().await.is_none());
        audio.shutdown().await;
        assert_eq!(closed.try_recv(), Ok(()));
        assert!(closed.try_recv().is_err());
    }

    #[tokio::test]
    async fn stop_and_tail_do_not_wait_for_device_drop_but_next_start_does() {
        let (release, hold) = std::sync::mpsc::channel();
        let (audio, mut closed) = simulated_actor(Some(hold));
        let mut chunks = start(&audio, 1, Arc::default()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), audio.stop(1))
            .await
            .unwrap()
            .unwrap();
        assert!(chunks.try_recv().unwrap().is_final);
        assert!(closed.try_recv().is_err());
        let second = start(&audio, 2, Arc::default());
        tokio::pin!(second);
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut second)
            .await
            .is_err());
        release.send(()).unwrap();
        let _chunks = second.await.unwrap();
        assert_eq!(closed.try_recv(), Ok(()));
        audio.shutdown().await;
        assert_eq!(closed.try_recv(), Ok(()));
    }

    #[tokio::test]
    async fn cancelled_start_releases_a_late_device_even_with_a_full_mailbox() {
        let (tx, rx) = mpsc::channel(AUDIO_CONTROL_CAPACITY);
        let audio = AudioSessionHandle { tx };
        let (opened, mut opening) = mpsc::unbounded_channel();
        let (closed, mut events) = mpsc::unbounded_channel();
        let (resume, hold) = std::sync::mpsc::channel();
        let hold = Arc::new(std::sync::Mutex::new(hold));
        tokio::spawn(AudioSessionActor { rx }.run(move |request| {
            opened.send(()).unwrap();
            hold.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            let device = Device {
                closed: closed.clone(),
                hold: None,
            };
            Ok((
                Recorder::simulated(device, request.chunk_sender, request.queue_monitor),
                AudioStreamInfo {
                    sample_rate: 16000,
                    channels: 1,
                    encoding: "pcm_s16le",
                    chunk_duration_ms: request.chunk_duration_ms,
                },
            ))
        }));
        let token = Arc::new(SessionCancellation::default());
        let task = {
            let handle = audio.clone();
            let token = token.clone();
            tokio::spawn(async move { start(&handle, 1, token).await })
        };
        assert_eq!(opening.recv().await, Some(()));
        for _ in 0..AUDIO_CONTROL_CAPACITY {
            audio.request_cancel(0).unwrap();
        }
        token.cancel();
        assert!(audio.request_cancel(1).is_err());
        resume.send(()).unwrap();
        assert!(task.await.unwrap().is_err());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap(),
            Some(())
        );
        audio.shutdown().await;
    }

    #[tokio::test]
    async fn cancellation_token_alone_releases_device_and_allows_restart() {
        let (audio, mut closed) = simulated_actor(None);
        let token = Arc::new(SessionCancellation::default());
        let _chunks = start(&audio, 1, token.clone()).await.unwrap();
        token.cancel();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), closed.recv())
                .await
                .unwrap(),
            Some(())
        );
        let _next = start(&audio, 2, Arc::default()).await.unwrap();
        audio.cancel(2).await;
        assert_eq!(closed.try_recv(), Ok(()));
        audio.shutdown().await;
    }
}
