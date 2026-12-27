use crate::incident::model::IncidentEvent;
use crate::incident::IncidentSink;
use crate::provider::{AudioChunk, AudioStreamInfo};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::{mpsc::error::TrySendError, mpsc::Sender, Notify};

const PCM_ENCODING: &str = "pcm_s16le";
const TARGET_SAMPLE_RATE: u32 = 16_000;
const TARGET_CHANNELS: u16 = 1;

#[derive(Clone)]
pub struct IncidentAudioTap {
    sink: Arc<dyn IncidentSink>,
    attempt_id: Arc<str>,
    sequence: Arc<AtomicU64>,
}

impl IncidentAudioTap {
    pub fn new(sink: Arc<dyn IncidentSink>, attempt_id: String) -> Self {
        Self {
            sink,
            attempt_id: attempt_id.into(),
            sequence: Arc::new(AtomicU64::new(0)),
        }
    }

    fn emit(&self, chunk: &AudioChunk) {
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let _ = self.sink.try_emit(IncidentEvent::AudioChunk {
            attempt_id: self.attempt_id.clone(),
            sequence,
            bytes: chunk.bytes.clone(),
            duration_ms: chunk.duration_ms,
            is_final: chunk.is_final,
        });
    }
}

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("no default microphone is available")]
    NoInputDevice,
    #[error("failed to read default microphone config: {0}")]
    DefaultConfig(String),
    #[error("failed to create audio input stream: {0}")]
    BuildStream(String),
    #[error("failed to start audio input stream: {0}")]
    PlayStream(String),
    #[error("recording was cancelled during startup")]
    Cancelled,
    #[error("recording buffer is unavailable")]
    CaptureUnavailable,
    #[error("WAV encoding failed: {0}")]
    Encode(String),
    #[error("audio queue overflowed")]
    QueueOverflow,
}

#[derive(Debug, Default)]
pub struct AudioQueueMonitor {
    first_input: OnceLock<Instant>,
    input_closed: OnceLock<Instant>,
    tail_queued: OnceLock<Instant>,
    packets: AtomicU64,
    high_watermark: AtomicUsize,
    overflow: AtomicBool,
    notify: Notify,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CaptureTiming {
    pub first_input: Instant,
    pub input_closed: Instant,
    pub tail_queued: Instant,
}

#[derive(Debug, Clone, Copy)]
pub struct AudioQueueSnapshot {
    pub packets: u64,
    pub high_watermark: usize,
    pub overflow: bool,
}

impl AudioQueueMonitor {
    pub(crate) fn capture_timing(&self) -> Option<CaptureTiming> {
        Some(CaptureTiming {
            first_input: *self.first_input.get()?,
            input_closed: *self.input_closed.get()?,
            tail_queued: *self.tail_queued.get()?,
        })
    }

    // Seal input as soon as the controller accepts Stop, even if the
    // audio actor hasn't received the command to flush the tail yet.
    pub(crate) fn close_input(&self) {
        let _ = self.input_closed.set(Instant::now());
    }

    fn record_sent(&self, sender: &Sender<AudioChunk>) {
        self.packets.fetch_add(1, Ordering::Relaxed);
        let used = sender.max_capacity().saturating_sub(sender.capacity());
        self.high_watermark.fetch_max(used, Ordering::Relaxed);
    }

    fn record_overflow(&self) {
        if !self.overflow.swap(true, Ordering::AcqRel) {
            self.notify.notify_waiters();
        }
    }

    #[cfg(test)]
    pub(crate) fn simulate_overflow(&self) {
        self.record_overflow();
    }

    pub async fn overflowed(&self) {
        let notified = self.notify.notified();
        if self.overflow.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }

    pub fn snapshot(&self) -> AudioQueueSnapshot {
        AudioQueueSnapshot {
            packets: self.packets.load(Ordering::Relaxed),
            high_watermark: self.high_watermark.load(Ordering::Relaxed),
            overflow: self.overflow.load(Ordering::Acquire),
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct AudioBuffer {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration: Duration,
}

type Capture = Arc<Mutex<Option<CaptureBuffer>>>;

// One stream and callback destination per activation. Neither is reused
// across recordings, including after a failed or cancelled start.
pub struct Recorder<S = Stream> {
    _stream: S,
    capture: Capture,
    started_at: Instant,
}

impl Recorder {
    pub fn start_streaming(
        chunk_duration_ms: u16,
        chunk_sender: Sender<AudioChunk>,
        queue_monitor: Arc<AudioQueueMonitor>,
        incident_tap: Option<IncidentAudioTap>,
        cancelled: impl Fn() -> bool,
    ) -> Result<(Self, AudioStreamInfo), AudioError> {
        if cancelled() {
            return Err(AudioError::Cancelled);
        }
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or(AudioError::NoInputDevice)?;
        let supported_config = device
            .default_input_config()
            .map_err(|error| AudioError::DefaultConfig(error.to_string()))?;
        let sample_format = supported_config.sample_format();
        let config = supported_config.config();
        let input_sample_rate = config.sample_rate;
        let input_channels = config.channels as usize;
        if cancelled() {
            return Err(AudioError::Cancelled);
        }
        let capture = Arc::new(Mutex::new(None));

        let stream = match sample_format {
            SampleFormat::F32 => {
                let capture = Arc::clone(&capture);
                device.build_input_stream(
                    config,
                    move |data: &[f32], _| push_f32(data, input_channels, &capture),
                    log_stream_error,
                    None,
                )
            }
            SampleFormat::I16 => {
                let capture = Arc::clone(&capture);
                device.build_input_stream(
                    config,
                    move |data: &[i16], _| push_i16(data, input_channels, &capture),
                    log_stream_error,
                    None,
                )
            }
            SampleFormat::U16 => {
                let capture = Arc::clone(&capture);
                device.build_input_stream(
                    config,
                    move |data: &[u16], _| push_u16(data, input_channels, &capture),
                    log_stream_error,
                    None,
                )
            }
            other => {
                return Err(AudioError::BuildStream(format!(
                    "unsupported sample format: {other:?}"
                )))
            }
        }
        .map_err(|error| AudioError::BuildStream(error.to_string()))?;

        let buffer = CaptureBuffer::new(
            input_sample_rate,
            chunk_duration_ms,
            chunk_sender,
            queue_monitor,
            incident_tap,
        );
        let recorder = Self::activate(stream, capture, buffer, cancelled, |stream| {
            stream
                .play()
                .map_err(|error| AudioError::PlayStream(error.to_string()))
        })?;
        Ok((
            recorder,
            AudioStreamInfo {
                sample_rate: TARGET_SAMPLE_RATE,
                channels: TARGET_CHANNELS,
                encoding: PCM_ENCODING,
                chunk_duration_ms,
            },
        ))
    }
}

impl<S> Recorder<S> {
    #[cfg(test)]
    pub(crate) fn simulated(
        stream: S,
        sender: Sender<AudioChunk>,
        monitor: Arc<AudioQueueMonitor>,
    ) -> Self {
        Self::activate(
            stream,
            Arc::default(),
            CaptureBuffer::new(TARGET_SAMPLE_RATE, 1, sender, monitor, None),
            || false,
            |_| Ok(()),
        )
        .unwrap()
    }

    fn activate(
        stream: S,
        capture: Capture,
        buffer: CaptureBuffer,
        cancelled: impl Fn() -> bool,
        play: impl FnOnce(&S) -> Result<(), AudioError>,
    ) -> Result<Self, AudioError> {
        // Device negotiation may have taken longer than the key press.
        // Attach before play so that even a synchronous first callback counts.
        if cancelled() {
            return Err(AudioError::Cancelled);
        }
        *capture.lock().map_err(|_| AudioError::CaptureUnavailable)? = Some(buffer);
        let started = play(&stream);
        if started.is_err() || cancelled() {
            capture
                .lock()
                .map_err(|_| AudioError::CaptureUnavailable)?
                .take();
            return Err(started.err().unwrap_or(AudioError::Cancelled));
        }
        Ok(Self {
            _stream: stream,
            capture,
            started_at: Instant::now(),
        })
    }

    pub fn stop_streaming(&self) -> Result<Duration, AudioError> {
        let buffer = self
            .capture
            .lock()
            .map_err(|_| AudioError::CaptureUnavailable)?
            .take()
            .ok_or(AudioError::CaptureUnavailable)?;
        // Time waiting in the Stop mailbox must not turn a short tap into
        // a long enough recording to authorize a transcript.
        let duration = buffer
            .monitor
            .input_closed
            .get()
            .copied()
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(self.started_at);
        // The callback can no longer enqueue PCM. Publish the final marker
        // before CPAL tears down its device thread, without holding the lock.
        buffer.finish()?;
        Ok(duration)
    }
}

#[allow(dead_code)]
pub fn encode_wav(buffer: &AudioBuffer) -> Result<Vec<u8>, AudioError> {
    let spec = hound::WavSpec {
        channels: buffer.channels,
        sample_rate: buffer.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(&mut cursor, spec)
        .map_err(|error| AudioError::Encode(error.to_string()))?;
    for sample in &buffer.samples {
        writer
            .write_sample(*sample)
            .map_err(|error| AudioError::Encode(error.to_string()))?;
    }
    writer
        .finalize()
        .map_err(|error| AudioError::Encode(error.to_string()))?;
    Ok(cursor.into_inner())
}

#[allow(dead_code)]
pub fn split_pcm_into_chunks(buffer: &AudioBuffer, chunk_duration_ms: u16) -> Vec<AudioChunk> {
    if buffer.samples.is_empty() || chunk_duration_ms == 0 {
        return Vec::new();
    }

    let samples_per_chunk =
        samples_per_chunk(buffer.sample_rate, buffer.channels, chunk_duration_ms);
    let total_chunks = buffer.samples.chunks(samples_per_chunk).count();

    buffer
        .samples
        .chunks(samples_per_chunk)
        .enumerate()
        .map(|(index, samples)| AudioChunk {
            bytes: samples_to_le_bytes(samples).into(),
            duration_ms: chunk_duration_ms,
            is_final: index + 1 == total_chunks,
        })
        .collect()
}

fn log_stream_error(error: cpal::Error) {
    log::error!("audio input stream error: {error}");
}

fn samples_per_chunk(sample_rate: u32, channels: u16, chunk_duration_ms: u16) -> usize {
    ((sample_rate as u64 * channels as u64 * chunk_duration_ms as u64) / 1000).max(1) as usize
}

fn estimate_duration_ms(sample_count: usize, sample_rate: u32, channels: u16) -> u16 {
    if sample_count == 0 || sample_rate == 0 || channels == 0 {
        return 0;
    }
    ((sample_count as u64 * 1000) / (sample_rate as u64 * channels as u64)) as u16
}

fn samples_to_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

struct CaptureBuffer {
    pending_samples: Vec<i16>,
    resampler: AveragingResampler,
    sender: Sender<AudioChunk>,
    monitor: Arc<AudioQueueMonitor>,
    incident_tap: Option<IncidentAudioTap>,
    samples_per_chunk: usize,
    chunk_duration_ms: u16,
}

impl CaptureBuffer {
    fn new(
        input_sample_rate: u32,
        chunk_duration_ms: u16,
        sender: Sender<AudioChunk>,
        monitor: Arc<AudioQueueMonitor>,
        incident_tap: Option<IncidentAudioTap>,
    ) -> Self {
        let samples_per_chunk =
            samples_per_chunk(TARGET_SAMPLE_RATE, TARGET_CHANNELS, chunk_duration_ms);
        Self {
            pending_samples: Vec::with_capacity(samples_per_chunk),
            resampler: AveragingResampler::new(input_sample_rate, TARGET_SAMPLE_RATE),
            sender,
            monitor,
            incident_tap,
            samples_per_chunk,
            chunk_duration_ms,
        }
    }

    fn push_mono_samples(&mut self, samples: impl Iterator<Item = f32>) {
        if self.monitor.input_closed.get().is_some() {
            return;
        }
        if samples.size_hint().0 > 0 {
            self.monitor.first_input.get_or_init(Instant::now);
        }
        let pending = &mut self.pending_samples;
        for sample in samples {
            self.resampler.push(sample, |pcm| pending.push(pcm));
            if pending.len() >= self.samples_per_chunk {
                emit_ready_chunks(
                    pending,
                    self.samples_per_chunk,
                    self.chunk_duration_ms,
                    &self.sender,
                    &self.monitor,
                    self.incident_tap.as_ref(),
                );
            }
        }
    }

    fn finish(mut self) -> Result<(), AudioError> {
        if let Some(sample) = self.resampler.flush() {
            self.pending_samples.push(sample);
        }
        let chunk = AudioChunk {
            bytes: samples_to_le_bytes(&self.pending_samples).into(),
            duration_ms: estimate_duration_ms(
                self.pending_samples.len(),
                TARGET_SAMPLE_RATE,
                TARGET_CHANNELS,
            ),
            is_final: true,
        };
        if let Some(tap) = self.incident_tap {
            tap.emit(&chunk);
        }
        // A previous overflow still forbids delivery after the queue drains.
        if self.monitor.overflow.load(Ordering::Acquire) {
            return Err(AudioError::QueueOverflow);
        }
        let queued_at = Instant::now();
        match self.sender.try_send(chunk) {
            Ok(()) => {
                let _ = self.monitor.tail_queued.set(queued_at);
                self.monitor.record_sent(&self.sender);
            }
            Err(TrySendError::Full(_)) => {
                self.monitor.record_overflow();
                return Err(AudioError::QueueOverflow);
            }
            Err(TrySendError::Closed(_)) => {}
        }
        Ok(())
    }
}

struct AveragingResampler {
    output_per_input: f64,
    phase: f64,
    sum: f32,
    count: usize,
    last_output: f32,
}

impl AveragingResampler {
    fn new(input_sample_rate: u32, output_sample_rate: u32) -> Self {
        Self {
            output_per_input: output_sample_rate as f64 / input_sample_rate.max(1) as f64,
            phase: 0.0,
            sum: 0.0,
            count: 0,
            last_output: 0.0,
        }
    }

    fn push(&mut self, sample: f32, mut emit: impl FnMut(i16)) {
        self.sum += sample;
        self.count += 1;
        self.phase += self.output_per_input;

        while self.phase + f64::EPSILON >= 1.0 {
            let output_sample = if self.count == 0 {
                self.last_output
            } else {
                self.sum / self.count as f32
            };
            self.last_output = output_sample;
            emit(f32_to_i16(output_sample));
            self.sum = 0.0;
            self.count = 0;
            self.phase -= 1.0;
        }
    }

    fn flush(&mut self) -> Option<i16> {
        if self.count == 0 {
            return None;
        }
        let sample = self.sum / self.count as f32;
        self.last_output = sample;
        self.sum = 0.0;
        self.count = 0;
        self.phase = 0.0;
        Some(f32_to_i16(sample))
    }
}

fn f32_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
}

fn push_f32(data: &[f32], channels: usize, capture: &Capture) {
    if let Ok(mut capture) = capture.lock() {
        if let Some(buffer) = capture.as_mut() {
            buffer.push_mono_samples(mono_f32_frames(data, channels));
        }
    }
}

fn push_i16(data: &[i16], channels: usize, capture: &Capture) {
    if let Ok(mut capture) = capture.lock() {
        if let Some(buffer) = capture.as_mut() {
            buffer.push_mono_samples(mono_i16_frames(data, channels));
        }
    }
}

fn push_u16(data: &[u16], channels: usize, capture: &Capture) {
    if let Ok(mut capture) = capture.lock() {
        if let Some(buffer) = capture.as_mut() {
            buffer.push_mono_samples(mono_u16_frames(data, channels));
        }
    }
}

fn mono_f32_frames(data: &[f32], channels: usize) -> impl Iterator<Item = f32> + '_ {
    let channels = channels.max(1);
    data.chunks_exact(channels)
        .map(move |frame| frame.iter().copied().sum::<f32>() / channels as f32)
}

fn mono_i16_frames(data: &[i16], channels: usize) -> impl Iterator<Item = f32> + '_ {
    let channels = channels.max(1);
    let scale = i16::MAX as f32;
    data.chunks_exact(channels).map(move |frame| {
        frame
            .iter()
            .map(|sample| *sample as f32 / scale)
            .sum::<f32>()
            / channels as f32
    })
}

fn mono_u16_frames(data: &[u16], channels: usize) -> impl Iterator<Item = f32> + '_ {
    let channels = channels.max(1);
    data.chunks_exact(channels).map(move |frame| {
        frame
            .iter()
            .map(|sample| (*sample as f32 - 32_768.0) / 32_768.0)
            .sum::<f32>()
            / channels as f32
    })
}

fn emit_ready_chunks(
    samples: &mut Vec<i16>,
    samples_per_chunk: usize,
    chunk_duration_ms: u16,
    sender: &Sender<AudioChunk>,
    monitor: &AudioQueueMonitor,
    incident_tap: Option<&IncidentAudioTap>,
) {
    while samples.len() >= samples_per_chunk {
        let chunk = AudioChunk {
            bytes: bytes::Bytes::from(samples_to_le_bytes(&samples[..samples_per_chunk])),
            duration_ms: chunk_duration_ms,
            is_final: false,
        };
        samples.drain(..samples_per_chunk);
        if let Some(tap) = incident_tap {
            tap.emit(&chunk);
        }
        match sender.try_send(chunk) {
            Ok(()) => monitor.record_sent(sender),
            Err(TrySendError::Full(_)) => {
                monitor.record_overflow();
                samples.clear();
                break;
            }
            Err(TrySendError::Closed(_)) => {
                samples.clear();
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_wav_writes_riff_header() {
        let buffer = AudioBuffer {
            samples: vec![0, 120, -120],
            sample_rate: 16_000,
            channels: 1,
            duration: Duration::from_millis(500),
        };

        let wav = encode_wav(&buffer).expect("wav should encode");

        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
    }

    #[test]
    fn split_pcm_into_200ms_chunks_marks_last_chunk_final() {
        let buffer = AudioBuffer {
            samples: vec![1; 16_000],
            sample_rate: 16_000,
            channels: 1,
            duration: Duration::from_secs(1),
        };

        let chunks = split_pcm_into_chunks(&buffer, 200);

        assert_eq!(chunks.len(), 5);
        assert!(chunks.iter().take(4).all(|chunk| !chunk.is_final));
        assert!(chunks[4].is_final);
        assert_eq!(chunks[0].duration_ms, 200);
    }

    #[test]
    fn emit_ready_chunks_sends_only_complete_non_final_chunks() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let monitor = AudioQueueMonitor::default();
        let mut samples = vec![1, 2, 3, 4, 5];

        emit_ready_chunks(&mut samples, 2, 200, &sender, &monitor, None);

        let first = receiver.try_recv().unwrap();
        let second = receiver.try_recv().unwrap();
        assert_eq!(first.bytes, vec![1, 0, 2, 0]);
        assert_eq!(second.bytes, vec![3, 0, 4, 0]);
        assert!(!first.is_final);
        assert!(!second.is_final);
        assert_eq!(samples, vec![5]);
        assert!(receiver.try_recv().is_err());
        let snapshot = monitor.snapshot();
        assert_eq!(snapshot.packets, 2);
        assert_eq!(snapshot.high_watermark, 2);
        assert!(!snapshot.overflow);
    }

    #[test]
    fn bounded_audio_queue_marks_overflow_without_dropping_silently() {
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        let monitor = AudioQueueMonitor::default();
        let mut samples = vec![1, 2, 3, 4];

        emit_ready_chunks(&mut samples, 2, 200, &sender, &monitor, None);

        let snapshot = monitor.snapshot();
        assert_eq!(snapshot.packets, 1);
        assert_eq!(snapshot.high_watermark, 1);
        assert!(snapshot.overflow);
    }

    #[test]
    fn stop_rejects_earlier_overflow_even_after_the_consumer_catches_up() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let monitor = Arc::new(AudioQueueMonitor::default());
        let recorder = Recorder::simulated((), sender, monitor.clone());
        push_f32(&[0.25; 32], 1, &recorder.capture);
        assert!(monitor.snapshot().overflow);
        assert!(!receiver.try_recv().unwrap().is_final);
        assert!(matches!(
            recorder.stop_streaming(),
            Err(AudioError::QueueOverflow)
        ));
        assert!(matches!(
            receiver.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
        assert_eq!(monitor.snapshot().packets, 1);
        assert!(recorder.capture.lock().unwrap().is_none());
    }

    #[test]
    fn closed_audio_consumer_is_not_reported_as_overflow() {
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        let monitor = AudioQueueMonitor::default();
        let mut samples = vec![1, 2];
        drop(receiver);

        emit_ready_chunks(&mut samples, 2, 200, &sender, &monitor, None);

        let snapshot = monitor.snapshot();
        assert_eq!(snapshot.packets, 0);
        assert_eq!(snapshot.high_watermark, 0);
        assert!(!snapshot.overflow);
    }

    #[test]
    fn estimate_duration_handles_empty_final_marker() {
        assert_eq!(estimate_duration_ms(0, 16_000, 1), 0);
        assert_eq!(estimate_duration_ms(3_200, 16_000, 1), 200);
    }

    #[test]
    fn cancelled_negotiation_never_plays_or_accepts_audio() {
        let (sender, receiver) = tokio::sync::mpsc::channel(4);
        let capture = Capture::default();
        let buffer = CaptureBuffer::new(48_000, 200, sender, Arc::default(), None);
        let result = Recorder::activate(
            (),
            capture.clone(),
            buffer,
            || true,
            |_| panic!("play must not be called"),
        );
        assert!(matches!(result, Err(AudioError::Cancelled)));
        assert!(capture.lock().unwrap().is_none());
        assert!(receiver.is_closed() && receiver.is_empty());
    }

    #[test]
    fn failed_play_detaches_the_capture_destination() {
        let (sender, receiver) = tokio::sync::mpsc::channel(4);
        let capture = Capture::default();
        let buffer = CaptureBuffer::new(48_000, 200, sender, Arc::default(), None);
        let result = Recorder::activate(
            (),
            capture.clone(),
            buffer,
            || false,
            |_| Err(AudioError::PlayStream("test".into())),
        );
        assert!(matches!(result, Err(AudioError::PlayStream(_))));
        assert!(capture.lock().unwrap().is_none());
        assert!(receiver.is_closed() && receiver.is_empty());
    }

    #[test]
    fn cancellation_during_play_detaches_before_returning() {
        let (sender, receiver) = tokio::sync::mpsc::channel(4);
        let capture = Capture::default();
        let cancelled = AtomicBool::new(false);
        let result = Recorder::activate(
            (),
            capture.clone(),
            CaptureBuffer::new(48_000, 200, sender, Arc::default(), None),
            || cancelled.load(Ordering::Acquire),
            |_| {
                cancelled.store(true, Ordering::Release);
                Ok(())
            },
        );
        assert!(matches!(result, Err(AudioError::Cancelled)));
        assert!(capture.lock().unwrap().is_none());
        assert!(receiver.is_closed() && receiver.is_empty());
    }

    #[test]
    fn delayed_stop_uses_the_first_close_time_for_minimum_duration() {
        let (sender, _receiver) = tokio::sync::mpsc::channel(4);
        let monitor = Arc::new(AudioQueueMonitor::default());
        let mut recorder = Recorder::simulated((), sender, monitor.clone());
        recorder.started_at = Instant::now() - Duration::from_secs(1);
        let short = Duration::from_millis(150);
        monitor
            .input_closed
            .set(recorder.started_at + short)
            .unwrap();
        monitor.close_input();
        assert_eq!(recorder.stop_streaming().unwrap(), short);
        assert!(monitor.capture_timing().is_none());
    }

    #[test]
    fn first_callback_is_kept_but_stopped_and_late_samples_never_cross_sessions() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let monitor = Arc::new(AudioQueueMonitor::default());
        let capture = Capture::default();
        push_f32(&[0.5; 4800], 1, &capture);
        let buffer = CaptureBuffer::new(TARGET_SAMPLE_RATE, 200, sender, monitor.clone(), None);
        let first = Recorder::activate(
            (),
            capture.clone(),
            buffer,
            || false,
            |_| {
                push_f32(&[0.25; 3201], 1, &capture);
                Ok(())
            },
        )
        .unwrap();
        let first_input = *monitor.first_input.get().unwrap();
        monitor.close_input();
        push_f32(&[0.75; 4800], 1, &capture);
        first.stop_streaming().unwrap();
        let timing = monitor.capture_timing().unwrap();
        assert_eq!(timing.first_input, first_input);
        assert!(timing.first_input <= timing.input_closed);
        assert!(timing.input_closed <= timing.tail_queued);
        assert!(capture.lock().unwrap().is_none());
        assert_eq!(
            receiver.try_recv().unwrap().bytes,
            samples_to_le_bytes(&[f32_to_i16(0.25); 3200])
        );
        let tail = receiver.try_recv().unwrap();
        assert!(tail.is_final);
        assert_eq!(tail.bytes.as_ref(), f32_to_i16(0.25).to_le_bytes());
        assert!(receiver.is_closed() && receiver.is_empty());
        let (sender, mut next) = tokio::sync::mpsc::channel(4);
        let second = Recorder::simulated((), sender, Arc::default());
        push_f32(&[0.5; 4800], 1, &capture);
        push_f32(&[-0.25], 1, &second.capture);
        second.stop_streaming().unwrap();
        let only = next.try_recv().unwrap();
        assert!(only.is_final);
        assert_eq!(only.bytes.as_ref(), f32_to_i16(-0.25).to_le_bytes());
        assert!(next.is_closed() && next.is_empty());
    }

    #[test]
    fn downsampling_flushes_only_the_recorded_partial_group() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let mut buffer = CaptureBuffer::new(48_000, 1, sender, Arc::default(), None);
        buffer.push_mono_samples([0.0, 0.75, 0.0, -0.5].into_iter());
        buffer.finish().unwrap();
        assert_eq!(
            receiver.try_recv().unwrap().bytes,
            samples_to_le_bytes(&[0.25, -0.5].map(f32_to_i16))
        );
    }

    #[test]
    fn upsampling_keeps_every_output_sample_across_chunk_boundaries() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let mut buffer = CaptureBuffer::new(8_000, 1, sender, Arc::default(), None);
        buffer.samples_per_chunk = 3;
        buffer.push_mono_samples([0.25, -0.25].into_iter());
        buffer.finish().unwrap();
        let expected = [0.25, 0.25, -0.25].map(f32_to_i16);
        assert_eq!(
            receiver.try_recv().unwrap().bytes,
            samples_to_le_bytes(&expected)
        );
        assert_eq!(
            receiver.try_recv().unwrap().bytes.as_ref(),
            f32_to_i16(-0.25).to_le_bytes()
        );
    }

    #[derive(Default)]
    struct CapturingIncidentSink {
        audio_pointers: std::sync::Mutex<Vec<usize>>,
    }

    impl IncidentSink for CapturingIncidentSink {
        fn try_emit(&self, event: IncidentEvent) -> crate::incident::model::EmitOutcome {
            if let IncidentEvent::AudioChunk { bytes, .. } = event {
                self.audio_pointers
                    .lock()
                    .unwrap()
                    .push(bytes.as_ptr() as usize);
            }
            crate::incident::model::EmitOutcome::Accepted
        }

        fn health_snapshot(&self) -> crate::incident::model::IncidentHealth {
            crate::incident::model::IncidentHealth::default()
        }
    }

    #[test]
    fn incident_audio_tap_shares_pcm_storage_instead_of_copying_it() {
        let sink = Arc::new(CapturingIncidentSink::default());
        let tap = IncidentAudioTap::new(sink.clone(), "attempt-zero-copy".to_string());
        let bytes = bytes::Bytes::from_static(&[1, 2, 3, 4]);
        let original_pointer = bytes.as_ptr() as usize;
        let chunk = AudioChunk {
            bytes,
            duration_ms: 1,
            is_final: false,
        };

        tap.emit(&chunk);

        assert_eq!(
            sink.audio_pointers.lock().unwrap().as_slice(),
            &[original_pointer]
        );
    }
}
