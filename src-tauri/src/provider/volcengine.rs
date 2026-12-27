use super::{
    AsrHintFuture, AsrSessionHints, AudioChunk, AudioStreamInfo, ProviderError,
    StreamingTranscriptionProvider, TranscriptEvent, TranscriptUtterance,
};
use crate::provider_model::VolcengineRequestOptions;
use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::io::{Read, Write};
use std::sync::Arc;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::TcpStream;
use tokio::sync::{mpsc::Receiver, watch};
use tokio::time::{timeout, Duration};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use url::Url;
use uuid::Uuid;

const WEBSOCKET_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const WS_OPCODE_TEXT: u8 = 0x1;
const WS_OPCODE_BINARY: u8 = 0x2;
const WS_OPCODE_CLOSE: u8 = 0x8;
const WS_OPCODE_PING: u8 = 0x9;
const WS_OPCODE_PONG: u8 = 0xa;
const WEBSOCKET_ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HANDSHAKE_BYTES: usize = 64 * 1024;
const MAX_WS_FRAME_PAYLOAD: usize = 1024 * 1024;
const RAW_WS_FRAME_QUEUE_CAPACITY: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolcengineProtocolMode {
    AsyncBidirectional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolcengineAuthMode {
    AppAccess,
    ApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolcengineFixedRequestDefaults {
    pub show_utterances: bool,
    pub enable_nonstream: bool,
    pub end_window_size: u32,
    pub force_to_speech_time: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolcengineRuntimeProfile {
    pub endpoint: String,
    pub protocol_mode: VolcengineProtocolMode,
    pub auth_mode: VolcengineAuthMode,
    pub resource_id: String,
    pub model_name: String,
    pub credential_reference: String,
    pub fixed_request_defaults: VolcengineFixedRequestDefaults,
}

impl VolcengineRuntimeProfile {
    pub fn from_deployment() -> Self {
        Self {
            endpoint: deployment_value(
                "GY_TYPING_ASR_ENDPOINT",
                option_env!("GY_TYPING_ASR_ENDPOINT"),
                "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel_async",
            ),
            protocol_mode: VolcengineProtocolMode::AsyncBidirectional,
            auth_mode: match deployment_value(
                "GY_TYPING_ASR_AUTH_MODE",
                option_env!("GY_TYPING_ASR_AUTH_MODE"),
                "api_key",
            )
            .as_str()
            {
                "api_key" => VolcengineAuthMode::ApiKey,
                _ => VolcengineAuthMode::AppAccess,
            },
            resource_id: deployment_value(
                "GY_TYPING_ASR_RESOURCE_ID",
                option_env!("GY_TYPING_ASR_RESOURCE_ID"),
                "volc.bigasr.sauc.duration",
            ),
            model_name: deployment_value(
                "GY_TYPING_ASR_MODEL",
                option_env!("GY_TYPING_ASR_MODEL"),
                "bigmodel",
            ),
            credential_reference: deployment_value(
                "GY_TYPING_ASR_CREDENTIAL_REFERENCE",
                option_env!("GY_TYPING_ASR_CREDENTIAL_REFERENCE"),
                "windows-credential-manager",
            ),
            fixed_request_defaults: VolcengineFixedRequestDefaults {
                show_utterances: true,
                enable_nonstream: true,
                end_window_size: 800,
                force_to_speech_time: 1000,
            },
        }
    }
}

fn deployment_value(name: &str, built_value: Option<&str>, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| built_value.map(str::to_string))
        .unwrap_or_else(|| fallback.to_string())
}

#[derive(Debug, Clone, Default)]
pub struct VolcengineAuth {
    pub api_key: Option<String>,
    pub app_key: Option<String>,
    pub access_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VolcengineAdapter {
    profile: VolcengineRuntimeProfile,
    options: VolcengineRequestOptions,
    auth: VolcengineAuth,
}

impl VolcengineAdapter {
    pub fn new(
        profile: VolcengineRuntimeProfile,
        options: VolcengineRequestOptions,
        auth: VolcengineAuth,
    ) -> Self {
        Self {
            profile,
            options,
            auth,
        }
    }

    pub async fn probe_connection(&self) -> Result<String, ProviderError> {
        let request_id = Uuid::new_v4().to_string();

        log::info!(
            "probing volcengine asr websocket: endpoint={}, resource_id={}, request_id={}",
            self.profile.endpoint,
            self.profile.resource_id,
            request_id
        );
        let mut connection = connect_raw_websocket(&self.profile, &self.auth, &request_id).await?;
        let logid = connection
            .response
            .header("x-tt-logid")
            .unwrap_or("missing");
        log::info!("volcengine asr websocket probe connected, logid={logid}");

        if let Err(error) = write_ws_frame(&mut connection.stream, WS_OPCODE_CLOSE, &[]).await {
            log::warn!("failed to close volcengine asr websocket probe: {error}");
        }

        Ok(format!(
            "WebSocket 已连接。X-Tt-Logid: {logid}。按住 Ctrl+Alt+Space 可测试真实双向流式识别。"
        ))
    }
}

#[async_trait]
impl StreamingTranscriptionProvider for VolcengineAdapter {
    async fn transcribe_stream(
        &self,
        info: AudioStreamInfo,
        chunks: Receiver<AudioChunk>,
        events: watch::Sender<Option<TranscriptEvent>>,
        session_id: u64,
        hints: Option<AsrHintFuture>,
    ) -> Result<String, ProviderError> {
        let request_id = Uuid::new_v4().to_string();

        log::info!(
            "connecting volcengine asr websocket: endpoint={}, resource_id={}, request_id={}",
            self.profile.endpoint,
            self.profile.resource_id,
            request_id
        );
        let (mut connection, hints) = connect_with_hints(
            connect_raw_websocket(&self.profile, &self.auth, &request_id),
            hints,
        )
        .await?;
        log_websocket_connected(&connection.response);

        let sequence: i32 = 1;
        let full_request = build_full_client_request(
            &self.profile,
            &self.options,
            &info,
            sequence,
            hints.as_ref(),
        )?;
        log::info!(
            "volcengine asr sending full client request: seq={}, sample_rate={}, channels={}, chunk_ms={}, async_mode={}",
            sequence,
            info.sample_rate,
            info.channels,
            info.chunk_duration_ms,
            is_async_bidirectional(&self.profile)
        );
        write_ws_frame(&mut connection.stream, WS_OPCODE_BINARY, &full_request).await?;
        stream_audio(
            &mut connection.stream,
            chunks,
            events,
            session_id,
            &request_id,
        )
        .await
    }
}

async fn stream_audio<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    mut chunks: Receiver<AudioChunk>,
    events: watch::Sender<Option<TranscriptEvent>>,
    session_id: u64,
    request_id: &str,
) -> Result<String, ProviderError> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (raw_frame_tx, mut raw_frame_rx) = tokio::sync::mpsc::channel(RAW_WS_FRAME_QUEUE_CAPACITY);
    // Keep read errors behind frames already received. A peer can send
    // its final result and close the connection in the same read.
    let read_frames = async move {
        loop {
            let frame = read_ws_frame(&mut reader).await;
            let terminal = frame.as_ref().map_or(true, |f| f.opcode == WS_OPCODE_CLOSE);
            if raw_frame_tx.send(frame).await.is_err() || terminal {
                return;
            }
        }
    };
    enum Outgoing {
        Audio(AudioChunk),
        Pong(Vec<u8>),
    }

    let drive_stream = async {
        let mut sequence: i32 = 2;
        let mut sent_final_audio = false;
        let mut sent_audio_chunks = 0usize;
        let mut provider_event_sequence = 0u64;
        let mut outgoing = None;
        loop {
            let packet = outgoing.take();
            let writing = packet.is_some();
            // Preserve a partially written frame while receiving responses.
            // Waiting on write_all alone could fill the inbound queue and
            // prevent the reader from ever observing a server error or EOF.
            let send = async {
                match packet {
                    Some(Outgoing::Audio(chunk)) => {
                        let current_sequence = if chunk.is_final { -sequence } else { sequence };
                        let frame = build_audio_request(&chunk.bytes, current_sequence)?;
                        write_ws_frame(&mut writer, WS_OPCODE_BINARY, &frame).await?;
                        if !chunk.bytes.is_empty() {
                            sent_audio_chunks += 1;
                        }
                        sequence += 1;
                        if chunk.is_final {
                            log::info!(
                                "volcengine asr sent final audio chunk: seq={}, chunks={}, final_ms={}",
                                current_sequence, sent_audio_chunks, chunk.duration_ms
                            );
                        }
                        Ok::<bool, ProviderError>(chunk.is_final)
                    }
                    Some(Outgoing::Pong(payload)) => {
                        write_ws_frame(&mut writer, WS_OPCODE_PONG, &payload).await?;
                        Ok(false)
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(send);
            loop {
                let frame = tokio::select! {
                    biased;
                    sent = &mut send, if writing => {
                        sent_final_audio |= sent?;
                        break;
                    }
                    frame = raw_frame_rx.recv() => frame.ok_or(ProviderError::NoSpeech)??,
                    chunk = chunks.recv(), if !writing && !sent_final_audio => {
                        outgoing = Some(Outgoing::Audio(chunk.unwrap_or_else(|| AudioChunk {
                            bytes: Default::default(),
                            duration_ms: 0,
                            is_final: true,
                        })));
                        break;
                    }
                };
                match frame.opcode {
                    WS_OPCODE_CLOSE => return Err(ProviderError::NoSpeech),
                    WS_OPCODE_PING => {
                        // Only the latest unanswered ping needs a pong.
                        outgoing = Some(Outgoing::Pong(frame.payload));
                        if writing {
                            continue;
                        }
                        break;
                    }
                    WS_OPCODE_PONG => continue,
                    WS_OPCODE_TEXT | WS_OPCODE_BINARY => {}
                    opcode => {
                        log::debug!("volcengine asr ignored websocket opcode={opcode}");
                        continue;
                    }
                }
                let ServerMessage::Transcript {
                    text,
                    is_final,
                    is_last_package,
                    utterances,
                    raw_payload_json,
                } = parse_server_message(&frame.payload)?
                else {
                    continue;
                };
                if is_last_package && !sent_final_audio {
                    return Err(ProviderError::Protocol(
                        "received final transcript before sending all audio".into(),
                    ));
                }
                provider_event_sequence += 1;
                let trace = |stage, kind, value: &str| {
                    crate::provider::diagnostics::log_text(
                        crate::provider::diagnostics::AsrTextTrace {
                            stage,
                            session_id,
                            request_id: Some(request_id),
                            sequence: provider_event_sequence,
                            kind,
                            is_final: Some(is_final),
                            text: value,
                        },
                    );
                };
                trace("provider_raw_payload", "server_json", &raw_payload_json);
                trace("provider_extracted", "transcript_event", &text);
                // A definite utterance can still be a preview. Only the terminal
                // packet supplies the result for processing and delivery.
                if !is_final
                    && events
                        .borrow()
                        .as_ref()
                        .is_some_and(|last| last.text == text)
                {
                    continue;
                }
                let result = is_last_package.then(|| text.clone());
                let _ = events.send(Some(TranscriptEvent {
                    text,
                    is_final,
                    provider_event_sequence,
                    utterances,
                }));
                if let Some(text) = result {
                    trace("provider_final_result", "final_result", &text);
                    return Ok(text);
                }
            }
        }
    };

    tokio::pin!(drive_stream);
    tokio::select! {
        result = &mut drive_stream => result,
        () = read_frames => drive_stream.await,
    }
}

enum ServerMessage {
    Transcript {
        text: String,
        is_final: bool,
        is_last_package: bool,
        utterances: Vec<TranscriptUtterance>,
        raw_payload_json: String,
    },
    Empty,
}

fn log_websocket_connected(response: &HandshakeResponse) {
    if let Some(logid) = response.header("x-tt-logid") {
        log::info!("volcengine asr connected, logid={logid}");
    } else {
        log::info!("volcengine asr connected, X-Tt-Logid header missing");
    }
}

fn map_io_error(context: &str, error: std::io::Error) -> ProviderError {
    log::warn!("volcengine asr websocket raw io error during {context}: {error}");
    ProviderError::Network(format!("{context}: {error}"))
}

struct RawWebSocketConnection {
    stream: BufReader<TlsStream<TcpStream>>,
    response: HandshakeResponse,
}

struct HandshakeResponse {
    status_code: u16,
    status_line: String,
    headers: Vec<(String, String)>,
}

impl HandshakeResponse {
    fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.as_str())
    }
}

struct RawWsFrame {
    opcode: u8,
    payload: Vec<u8>,
}

async fn connect_with_hints<T>(
    connect: impl std::future::Future<Output = Result<T, ProviderError>>,
    hints: Option<AsrHintFuture>,
) -> Result<(T, Option<AsrSessionHints>), ProviderError> {
    let Some(hints) = hints else {
        return Ok((connect.await?, None));
    };
    // The first protocol request needs both results. A failed connection
    // immediately drops the hint future instead of waiting for local I/O.
    tokio::try_join!(connect, async { Ok(hints.await) })
}

async fn connect_raw_websocket(
    config: &VolcengineRuntimeProfile,
    auth: &VolcengineAuth,
    request_id: &str,
) -> Result<RawWebSocketConnection, ProviderError> {
    timeout(
        WEBSOCKET_CONNECT_TIMEOUT,
        connect_raw_websocket_inner(config, auth, request_id),
    )
    .await
    .map_err(|_| ProviderError::Timeout)?
}

async fn connect_raw_websocket_inner(
    config: &VolcengineRuntimeProfile,
    auth: &VolcengineAuth,
    request_id: &str,
) -> Result<RawWebSocketConnection, ProviderError> {
    let url = Url::parse(&config.endpoint).map_err(|error| {
        ProviderError::InvalidConfiguration(format!("invalid websocket URL: {error}"))
    })?;
    if url.scheme() != "wss" {
        return Err(ProviderError::InvalidConfiguration(format!(
            "unsupported websocket URL scheme: {}",
            url.scheme()
        )));
    }

    let host = url.host_str().ok_or_else(|| {
        ProviderError::InvalidConfiguration("websocket URL host is missing".to_string())
    })?;
    let port = url.port_or_known_default().ok_or_else(|| {
        ProviderError::InvalidConfiguration("websocket URL port is missing".to_string())
    })?;
    let path = websocket_request_path(&url);

    let (tcp, tls_config) = tokio::try_join!(
        async {
            TcpStream::connect((host, port))
                .await
                .map_err(|error| map_io_error("connect tcp socket", error))
        },
        prepare_tls_config()
    )?;
    // The last audio packet can follow a full packet immediately on release.
    if let Err(error) = tcp.set_nodelay(true) {
        log::debug!("could not enable TCP_NODELAY for ASR: {error}");
    }
    let mut stream = TlsConnector::from(Arc::new(tls_config))
        .connect(
            ServerName::try_from(host.to_string()).map_err(|error| {
                ProviderError::InvalidConfiguration(format!("invalid TLS server name: {error}"))
            })?,
            tcp,
        )
        .await
        .map_err(|error| map_io_error("connect tls socket", error))?;

    let websocket_key = websocket_key();
    let request =
        build_handshake_request(host, port, &path, &websocket_key, config, auth, request_id)?;
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|error| map_io_error("write websocket handshake", error))?;
    stream
        .flush()
        .await
        .map_err(|error| map_io_error("flush websocket handshake", error))?;

    // Keep this reader for subsequent frames: the TLS record can contain both
    // the end of the HTTP headers and the beginning of a WebSocket frame.
    let mut stream = BufReader::with_capacity(2048, stream);
    let response_bytes = read_handshake_response(&mut stream).await?;
    let response = parse_handshake_response(&response_bytes)?;
    log::info!(
        "volcengine asr handshake parsed: status={}, line={}",
        response.status_code,
        response.status_line
    );

    if response.status_code != 101 {
        let detail = format!("HTTP {}: {}", response.status_code, response.status_line);
        return Err(match response.status_code {
            401 | 403 => ProviderError::AuthenticationRejected(detail),
            429 => ProviderError::QuotaExceeded(detail),
            _ => ProviderError::Protocol(detail),
        });
    }

    let expected_accept = websocket_accept(&websocket_key);
    let actual_accept = response.header("sec-websocket-accept").unwrap_or("");
    if actual_accept.trim() != expected_accept {
        return Err(ProviderError::Protocol(format!(
            "websocket accept mismatch: expected {expected_accept}, got {actual_accept}"
        )));
    }

    Ok(RawWebSocketConnection { stream, response })
}

async fn prepare_tls_config() -> Result<ClientConfig, ProviderError> {
    // Loading the native trust store can block. Bound outstanding loads even
    // when the connection is cancelled while the OS call is still running.
    static LOADER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = LOADER
        .acquire()
        .await
        .map_err(|_| ProviderError::Cancelled)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        tls_client_config()
    })
    .await
    .map_err(|error| ProviderError::Network(format!("load native TLS configuration: {error}")))?
}

fn tls_client_config() -> Result<ClientConfig, ProviderError> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut roots = RootCertStore::empty();
    let certs = rustls_native_certs::load_native_certs();
    let cert_count = certs.certs.len();
    let error_count = certs.errors.len();
    let (valid_count, invalid_count) = roots.add_parsable_certificates(certs.certs);
    log::debug!(
        "loaded native TLS certificates: raw={}, valid={}, invalid={}, load_errors={}",
        cert_count,
        valid_count,
        invalid_count,
        error_count
    );

    Ok(ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth())
}

fn websocket_request_path(url: &Url) -> String {
    let mut path = if url.path().is_empty() {
        "/".to_string()
    } else {
        url.path().to_string()
    };
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    path
}

fn build_handshake_request(
    host: &str,
    port: u16,
    path: &str,
    websocket_key: &str,
    config: &VolcengineRuntimeProfile,
    auth: &VolcengineAuth,
    request_id: &str,
) -> Result<String, ProviderError> {
    let host_header = if port == 443 {
        host.to_string()
    } else {
        format!("{host}:{port}")
    };

    let mut lines = vec![
        format!("GET {path} HTTP/1.1"),
        format!("Host: {host_header}"),
        "Upgrade: websocket".to_string(),
        "Connection: Upgrade".to_string(),
        "Sec-WebSocket-Version: 13".to_string(),
        format!("Sec-WebSocket-Key: {websocket_key}"),
        format!("X-Api-Resource-Id: {}", config.resource_id),
        format!("X-Api-Request-Id: {request_id}"),
    ];

    if matches!(config.auth_mode, VolcengineAuthMode::ApiKey) {
        let api_key = auth
            .api_key
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                ProviderError::InvalidConfiguration("API credential is not configured".to_string())
            })?;
        lines.push(format!("X-Api-Key: {api_key}"));
    } else {
        let app_key = auth
            .app_key
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                ProviderError::InvalidConfiguration(
                    "application credential is not configured".to_string(),
                )
            })?;
        let access_key = auth
            .access_key
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                ProviderError::InvalidConfiguration(
                    "access credential is not configured".to_string(),
                )
            })?;
        lines.push(format!("X-Api-App-Key: {app_key}"));
        lines.push(format!("X-Api-Access-Key: {access_key}"));
    }

    lines.push("\r\n".to_string());
    Ok(lines.join("\r\n"))
}

async fn read_handshake_response<R>(reader: &mut R) -> Result<Vec<u8>, ProviderError>
where
    R: AsyncBufRead + Unpin,
{
    let mut response = Vec::with_capacity(512);
    let mut limited = reader.take(MAX_HANDSHAKE_BYTES as u64);
    while response.len() < MAX_HANDSHAKE_BYTES {
        let count = limited
            .read_until(b'\n', &mut response)
            .await
            .map_err(|error| map_io_error("read websocket handshake", error))?;
        if count == 0 {
            return Err(ProviderError::Network(
                "incomplete websocket handshake".into(),
            ));
        }
        if response.ends_with(b"\r\n\r\n") {
            return Ok(response);
        }
    }
    Err(ProviderError::Protocol(format!(
        "websocket handshake response too large: limit {MAX_HANDSHAKE_BYTES} bytes"
    )))
}

fn parse_handshake_response(bytes: &[u8]) -> Result<HandshakeResponse, ProviderError> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| ProviderError::Protocol("empty websocket handshake response".to_string()))?
        .to_string();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| {
            ProviderError::Protocol(format!("invalid websocket status line: {status_line}"))
        })?
        .parse::<u16>()
        .map_err(|error| {
            ProviderError::Protocol(format!("invalid websocket status code: {error}"))
        })?;

    let headers = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect();

    Ok(HandshakeResponse {
        status_code,
        status_line,
        headers,
    })
}

fn websocket_key() -> String {
    BASE64.encode(Uuid::new_v4().as_bytes())
}

fn websocket_accept(key: &str) -> String {
    let mut sha1 = Sha1::new();
    sha1.update(key.as_bytes());
    sha1.update(WEBSOCKET_ACCEPT_GUID.as_bytes());
    BASE64.encode(sha1.finalize())
}

async fn read_ws_frame<R>(reader: &mut R) -> Result<RawWsFrame, ProviderError>
where
    R: AsyncRead + Unpin,
{
    let mut header = [0u8; 2];
    reader
        .read_exact(&mut header)
        .await
        .map_err(|error| ProviderError::Network(format!("read websocket frame header: {error}")))?;

    let opcode = header[0] & 0x0f;
    let masked = header[1] & 0x80 != 0;
    let mut payload_len = (header[1] & 0x7f) as u64;

    if payload_len == 126 {
        let mut len = [0u8; 2];
        reader
            .read_exact(&mut len)
            .await
            .map_err(|error| map_io_error("read websocket frame extended length", error))?;
        payload_len = u16::from_be_bytes(len) as u64;
    } else if payload_len == 127 {
        let mut len = [0u8; 8];
        reader
            .read_exact(&mut len)
            .await
            .map_err(|error| map_io_error("read websocket frame extended length", error))?;
        payload_len = u64::from_be_bytes(len);
    }

    if payload_len as usize > MAX_WS_FRAME_PAYLOAD {
        return Err(ProviderError::Protocol(format!(
            "websocket frame payload too large: {payload_len}"
        )));
    }

    let mask = if masked {
        let mut mask = [0u8; 4];
        reader
            .read_exact(&mut mask)
            .await
            .map_err(|error| map_io_error("read websocket frame mask", error))?;
        Some(mask)
    } else {
        None
    };

    let mut payload = vec![0u8; payload_len as usize];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|error| map_io_error("read websocket frame payload", error))?;

    if let Some(mask) = mask {
        apply_websocket_mask(&mut payload, mask);
    }

    Ok(RawWsFrame { opcode, payload })
}

async fn write_ws_frame<W>(writer: &mut W, opcode: u8, payload: &[u8]) -> Result<(), ProviderError>
where
    W: AsyncWrite + Unpin,
{
    let mask = websocket_mask();
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.push(0x80 | (opcode & 0x0f));

    if payload.len() < 126 {
        frame.push(0x80 | payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }

    frame.extend_from_slice(&mask);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| *byte ^ mask[index % 4]),
    );

    writer
        .write_all(&frame)
        .await
        .map_err(|error| map_io_error("write websocket frame", error))?;
    writer
        .flush()
        .await
        .map_err(|error| map_io_error("flush websocket frame", error))
}

fn websocket_mask() -> [u8; 4] {
    let uuid = Uuid::new_v4();
    let bytes = uuid.as_bytes();
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

fn apply_websocket_mask(payload: &mut [u8], mask: [u8; 4]) {
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[index % 4];
    }
}

fn build_full_client_request(
    config: &VolcengineRuntimeProfile,
    options: &VolcengineRequestOptions,
    info: &AudioStreamInfo,
    sequence: i32,
    hints: Option<&AsrSessionHints>,
) -> Result<Vec<u8>, ProviderError> {
    let audio = json!({
        "format": "pcm",
        "codec": "raw",
        "rate": info.sample_rate,
        "bits": 16,
        "channel": info.channels,
    });

    let mut request = json!({
        "model_name": config.model_name,
        "enable_nonstream": config.fixed_request_defaults.enable_nonstream,
        "enable_itn": options.text_normalization,
        "enable_punc": options.punctuation,
        "enable_ddc": options.semantic_smoothing,
        "enable_accelerate_text": options.fast_first_result,
        "show_utterances": config.fixed_request_defaults.show_utterances,
        "result_type": "full",
        "end_window_size": config.fixed_request_defaults.end_window_size,
        "force_to_speech_time": config.fixed_request_defaults.force_to_speech_time,
    });

    if let Some(context) = hints.and_then(build_corpus_context) {
        request["corpus"] = json!({ "context": context });
    }

    let payload = json!({
        "user": {
            "uid": "gy-typing",
            "platform": "Windows",
            "sdk_version": "gy-typing-0.1.0",
        },
        "audio": audio,
        "request": request
    });

    let bytes =
        serde_json::to_vec(&payload).map_err(|error| ProviderError::Protocol(error.to_string()))?;
    build_protocol_frame(0x1, 0x1, 0x1, sequence, &bytes)
}

fn build_corpus_context(hints: &AsrSessionHints) -> Option<String> {
    const TOKEN_BUDGET: usize = 100;
    let mut used = 0usize;
    let mut hotwords = Vec::new();
    for word in &hints.hotwords {
        let word = word.trim();
        if word.is_empty() {
            continue;
        }
        let cost = estimate_context_tokens(word);
        if used + cost > TOKEN_BUDGET {
            break;
        }
        used += cost;
        hotwords.push(json!({ "word": word }));
    }

    let mut context_data = Vec::new();
    for text in [
        hints.app_context.as_deref(),
        hints.profile_context.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let remaining = TOKEN_BUDGET.saturating_sub(used);
        if remaining == 0 {
            break;
        }
        let text = truncate_context_text(text.trim(), remaining);
        if text.is_empty() {
            continue;
        }
        used += estimate_context_tokens(&text);
        context_data.push(json!({ "text": text }));
    }

    if hotwords.is_empty() && context_data.is_empty() {
        return None;
    }

    let mut context = json!({});
    if !hotwords.is_empty() {
        context["hotwords"] = Value::Array(hotwords);
    }
    if !context_data.is_empty() {
        context["context_type"] = Value::String("dialog_ctx".to_string());
        context["context_data"] = Value::Array(context_data);
    }
    serde_json::to_string(&context).ok()
}

fn estimate_context_tokens(text: &str) -> usize {
    text.chars().filter(|ch| !ch.is_whitespace()).count().max(1)
}

fn truncate_context_text(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn is_async_bidirectional(config: &VolcengineRuntimeProfile) -> bool {
    matches!(
        config.protocol_mode,
        VolcengineProtocolMode::AsyncBidirectional
    )
}

fn build_audio_request(audio: &[u8], sequence: i32) -> Result<Vec<u8>, ProviderError> {
    let flags = if sequence < 0 { 0x3 } else { 0x1 };
    build_protocol_frame(0x2, flags, 0x0, sequence, audio)
}

fn build_protocol_frame(
    message_type: u8,
    flags: u8,
    serialization: u8,
    sequence: i32,
    payload: &[u8],
) -> Result<Vec<u8>, ProviderError> {
    // Both client messages have a sequence and a gzip body. Compress
    // directly behind the header and fill the wire length afterwards.
    const HEADER: usize = 12;
    let mut frame = Vec::with_capacity(HEADER + payload.len() + 32);
    frame.extend_from_slice(&[
        0x11,
        (message_type << 4) | flags,
        (serialization << 4) | 0x01,
        0,
    ]);
    frame.extend_from_slice(&sequence.to_be_bytes());
    frame.resize(HEADER, 0);
    let mut encoder = GzEncoder::new(frame, Compression::default());
    encoder
        .write_all(payload)
        .map_err(|error| ProviderError::Protocol(error.to_string()))?;
    let mut frame = encoder
        .finish()
        .map_err(|error| ProviderError::Protocol(error.to_string()))?;
    let size = (frame.len() - HEADER) as u32;
    frame[8..HEADER].copy_from_slice(&size.to_be_bytes());
    Ok(frame)
}

fn parse_server_message(bytes: &[u8]) -> Result<ServerMessage, ProviderError> {
    if bytes.len() < 4 {
        return Err(ProviderError::Protocol(
            "server frame is too short".to_string(),
        ));
    }

    let header_size = ((bytes[0] & 0x0f) as usize) * 4;
    let message_type = bytes[1] >> 4;
    let flags = bytes[1] & 0x0f;
    let serialization = bytes[2] >> 4;
    let compression = bytes[2] & 0x0f;

    if bytes.len() < header_size {
        return Err(ProviderError::Protocol(
            "invalid server header size".to_string(),
        ));
    }

    match message_type {
        0x9 => parse_transcript_response(bytes, header_size, flags, serialization, compression),
        0xf => parse_error_response(bytes, header_size),
        _ => Ok(ServerMessage::Empty),
    }
}

fn parse_transcript_response(
    bytes: &[u8],
    header_size: usize,
    flags: u8,
    serialization: u8,
    compression: u8,
) -> Result<ServerMessage, ProviderError> {
    let mut offset = header_size;
    let has_sequence = flags & 0x01 != 0;
    let is_last_package = flags & 0x02 != 0;
    let has_event = flags & 0x04 != 0;

    if has_sequence {
        offset += 4;
    }
    if has_event {
        offset += 4;
    }
    if bytes.len() < offset + 4 {
        return Ok(ServerMessage::Empty);
    }

    let payload_size = u32::from_be_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .map_err(|_| ProviderError::Protocol("invalid payload size".to_string()))?,
    ) as usize;
    offset += 4;
    if bytes.len() < offset + payload_size {
        return Err(ProviderError::Protocol(
            "truncated server payload".to_string(),
        ));
    }

    let payload = decode_payload(&bytes[offset..offset + payload_size], compression)?;
    if serialization != 0x1 {
        return Ok(ServerMessage::Empty);
    }

    let raw_payload_json =
        String::from_utf8(payload).map_err(|error| ProviderError::Protocol(error.to_string()))?;
    let (text, utterances, definite) = transcript_fields(&raw_payload_json)?;
    let is_final = is_last_package || definite;
    if text.trim().is_empty() {
        return if is_last_package {
            Err(ProviderError::NoSpeech)
        } else {
            Ok(ServerMessage::Empty)
        };
    }
    Ok(ServerMessage::Transcript {
        text,
        is_final,
        is_last_package,
        utterances,
        raw_payload_json,
    })
}

fn parse_error_response(bytes: &[u8], header_size: usize) -> Result<ServerMessage, ProviderError> {
    if bytes.len() < header_size + 8 {
        return Err(ProviderError::Protocol(
            "truncated error response".to_string(),
        ));
    }
    let code = u32::from_be_bytes(
        bytes[header_size..header_size + 4]
            .try_into()
            .map_err(|_| ProviderError::Protocol("invalid error code".to_string()))?,
    );
    let size = u32::from_be_bytes(
        bytes[header_size + 4..header_size + 8]
            .try_into()
            .map_err(|_| ProviderError::Protocol("invalid error size".to_string()))?,
    ) as usize;
    let start = header_size + 8;
    let end = (start + size).min(bytes.len());
    let message = String::from_utf8_lossy(&bytes[start..end]).to_string();
    log::warn!("volcengine asr raw error payload: {message}");
    let detail = format!("server error {code}: {message}");
    let normalized = message.to_ascii_lowercase();
    Err(if code == 45_000_002 {
        ProviderError::NoSpeech
    } else if normalized.contains("quota") || normalized.contains("rate limit") {
        ProviderError::QuotaExceeded(detail)
    } else if normalized.contains("auth") || normalized.contains("credential") {
        ProviderError::AuthenticationRejected(detail)
    } else {
        ProviderError::Protocol(detail)
    })
}

fn decode_payload(payload: &[u8], compression: u8) -> Result<Vec<u8>, ProviderError> {
    if compression == 0x1 {
        gunzip(payload)
    } else {
        Ok(payload.to_vec())
    }
}

#[cfg(test)]
fn gzip(payload: &[u8]) -> Result<Vec<u8>, ProviderError> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(payload)
        .map_err(|error| ProviderError::Protocol(error.to_string()))?;
    encoder
        .finish()
        .map_err(|error| ProviderError::Protocol(error.to_string()))
}

fn gunzip(payload: &[u8]) -> Result<Vec<u8>, ProviderError> {
    let mut decoder = GzDecoder::new(payload);
    let mut out = Vec::with_capacity(payload.len().min(8192));
    decoder
        .read_to_end(&mut out)
        .map_err(|error| ProviderError::Protocol(error.to_string()))?;
    Ok(out)
}

// Serde also accepts positional arrays for structs. Here an array of
// results has its own meaning and must never be decoded as one object.
struct Object<T>(T);

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(std::marker::PhantomData<T>);
        impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for OnlyMap<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a transcript object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        input.deserialize_map(OnlyMap(std::marker::PhantomData))
    }
}

fn transcript_fields(raw: &str) -> Result<(String, Vec<TranscriptUtterance>, bool), ProviderError> {
    #[derive(serde::Deserialize)]
    struct Envelope {
        result: Object<Fields>,
    }
    #[derive(serde::Deserialize)]
    struct Fields {
        text: String,
        #[serde(default)]
        utterances: Vec<Object<TranscriptUtterance>>,
    }
    // Full results can include thousands of word-level timestamps. Skip
    // those values while decoding instead of building the entire JSON tree.
    if let Ok(Object(Envelope {
        result: Object(fields),
    })) = serde_json::from_str(raw)
    {
        let definite = fields.utterances.iter().any(|Object(u)| u.definite);
        let utterances = fields
            .utterances
            .into_iter()
            .map(|Object(u)| u)
            .filter(|u| !u.text.trim().is_empty())
            .collect();
        return Ok((fields.text, utterances, definite));
    }
    // Preserve the adapter's tolerant array and irregular-field handling.
    let json: Value =
        serde_json::from_str(raw).map_err(|error| ProviderError::Protocol(error.to_string()))?;
    Ok((
        extract_text(&json),
        extract_utterances(&json),
        extract_definite(&json),
    ))
}

fn extract_text(value: &Value) -> String {
    if let Some(text) = value.pointer("/result/text").and_then(Value::as_str) {
        return text.to_string();
    }

    if let Some(results) = value.get("result").and_then(Value::as_array) {
        return results
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("");
    }

    String::new()
}

fn extract_definite(value: &Value) -> bool {
    value
        .pointer("/result/utterances")
        .and_then(Value::as_array)
        .map(|utterances| {
            utterances
                .iter()
                .any(|utterance| utterance.get("definite").and_then(Value::as_bool) == Some(true))
        })
        .unwrap_or(false)
}

fn extract_utterances(value: &Value) -> Vec<TranscriptUtterance> {
    value
        .pointer("/result/utterances")
        .and_then(Value::as_array)
        .map(|utterances| {
            utterances
                .iter()
                .filter_map(|utterance| {
                    let text = utterance.get("text")?.as_str()?.to_string();
                    if text.trim().is_empty() {
                        return None;
                    }

                    Some(TranscriptUtterance {
                        text,
                        start_time: json_u32(utterance.get("start_time")),
                        end_time: json_u32(utterance.get("end_time")),
                        definite: utterance
                            .get("definite")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn json_u32(value: Option<&Value>) -> Option<u32> {
    value
        .and_then(Value::as_u64)
        .and_then(|number| u32::try_from(number).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_info() -> AudioStreamInfo {
        AudioStreamInfo {
            sample_rate: 16_000,
            channels: 1,
            encoding: "pcm_s16le",
            chunk_duration_ms: 200,
        }
    }

    fn provider_config() -> VolcengineRuntimeProfile {
        VolcengineRuntimeProfile::from_deployment()
    }

    #[tokio::test]
    async fn hint_lookup_and_connection_can_each_start_before_the_other_finishes() {
        let (connecting, started) = tokio::sync::oneshot::channel();
        let (reading, ready) = tokio::sync::oneshot::channel();
        let connect = async move {
            connecting.send(()).unwrap();
            ready.await.unwrap();
            Ok(42)
        };
        let hints = Box::pin(async move {
            reading.send(()).unwrap();
            started.await.unwrap();
            Some(AsrSessionHints {
                hotwords: vec!["Zephyr".into()],
                ..Default::default()
            })
        });
        let (connection, hints) = timeout(
            Duration::from_secs(1),
            connect_with_hints(connect, Some(hints)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(connection, 42);
        assert_eq!(hints.unwrap().hotwords, ["Zephyr"]);
    }

    #[tokio::test]
    async fn connection_error_drops_pending_hint_lookup() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let hints = Box::pin(async move { rx.await.unwrap() });
        let connect = async { Err::<(), _>(ProviderError::Timeout) };
        let error = timeout(
            Duration::from_secs(1),
            connect_with_hints(connect, Some(hints)),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(error, ProviderError::Timeout);
        assert!(tx.is_closed());
    }

    fn behavior_config() -> VolcengineRequestOptions {
        VolcengineRequestOptions {
            punctuation: true,
            text_normalization: true,
            semantic_smoothing: false,
            fast_first_result: true,
        }
    }

    fn error_frame(code: u32, message: &str) -> Vec<u8> {
        let mut frame = vec![0x11, 0xf0, 0x00, 0x00];
        frame.extend_from_slice(&code.to_be_bytes());
        frame.extend_from_slice(&(message.len() as u32).to_be_bytes());
        frame.extend_from_slice(message.as_bytes());
        frame
    }

    #[test]
    fn full_client_request_matches_sauc_demo_framing() {
        let frame = build_full_client_request(
            &provider_config(),
            &behavior_config(),
            &stream_info(),
            1,
            None,
        )
        .unwrap();

        assert_eq!(&frame[0..4], &[0x11, 0x11, 0x11, 0x00]);
        assert_eq!(i32::from_be_bytes(frame[4..8].try_into().unwrap()), 1);

        let payload_size = u32::from_be_bytes(frame[8..12].try_into().unwrap()) as usize;
        assert_eq!(frame.len(), 12 + payload_size);
        let payload: Value = serde_json::from_slice(&gunzip(&frame[12..]).unwrap()).unwrap();

        assert_eq!(
            payload.pointer("/audio/format").and_then(Value::as_str),
            Some("pcm")
        );
        assert_eq!(
            payload
                .pointer("/request/model_name")
                .and_then(Value::as_str),
            Some("bigmodel")
        );
        assert_eq!(
            payload
                .pointer("/request/enable_ddc")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            payload
                .pointer("/request/enable_nonstream")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            payload
                .pointer("/request/enable_accelerate_text")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            payload
                .pointer("/request/end_window_size")
                .and_then(Value::as_u64),
            Some(800)
        );
        assert_eq!(
            payload
                .pointer("/request/force_to_speech_time")
                .and_then(Value::as_u64),
            Some(1000)
        );
    }

    #[test]
    fn full_client_request_uses_provider_model_options() {
        let behavior = VolcengineRequestOptions {
            text_normalization: false,
            punctuation: false,
            semantic_smoothing: true,
            fast_first_result: false,
        };
        let frame =
            build_full_client_request(&provider_config(), &behavior, &stream_info(), 1, None)
                .unwrap();
        let payload_size = u32::from_be_bytes(frame[8..12].try_into().unwrap()) as usize;
        let payload: Value =
            serde_json::from_slice(&gunzip(&frame[12..12 + payload_size]).unwrap()).unwrap();

        assert_eq!(
            payload
                .pointer("/request/enable_itn")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            payload
                .pointer("/request/enable_punc")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            payload
                .pointer("/request/enable_ddc")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            payload
                .pointer("/request/enable_accelerate_text")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            payload
                .pointer("/request/enable_nonstream")
                .and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn full_client_request_includes_hotword_context_when_hints_present() {
        let hints = AsrSessionHints {
            hotwords: vec!["Zephyr".to_string(), "火山引擎".to_string()],
            profile_context: Some("用户经常讨论云端语音输入。".to_string()),
            app_context: Some("当前在代码编辑器中输入技术方案。".to_string()),
        };
        let frame = build_full_client_request(
            &provider_config(),
            &behavior_config(),
            &stream_info(),
            1,
            Some(&hints),
        )
        .unwrap();
        let payload_size = u32::from_be_bytes(frame[8..12].try_into().unwrap()) as usize;
        let payload: Value =
            serde_json::from_slice(&gunzip(&frame[12..12 + payload_size]).unwrap()).unwrap();
        let context = payload
            .pointer("/request/corpus/context")
            .and_then(Value::as_str)
            .expect("corpus context should be present");
        let context_json: Value = serde_json::from_str(context).unwrap();

        assert_eq!(
            context_json
                .pointer("/hotwords/0/word")
                .and_then(Value::as_str),
            Some("Zephyr")
        );
        assert!(context_json
            .pointer("/context_data/0/text")
            .and_then(Value::as_str)
            .unwrap()
            .contains("代码编辑器"));
    }

    #[test]
    fn audio_request_uses_positive_and_negative_sequences() {
        let frame = build_audio_request(&[1, 2, 3], 2).unwrap();

        assert_eq!(&frame[0..4], &[0x11, 0x21, 0x01, 0x00]);
        assert_eq!(i32::from_be_bytes(frame[4..8].try_into().unwrap()), 2);
        assert_eq!(gunzip(&frame[12..]).unwrap(), vec![1, 2, 3]);

        let final_frame = build_audio_request(&[], -3).unwrap();

        assert_eq!(&final_frame[0..4], &[0x11, 0x23, 0x01, 0x00]);
        assert_eq!(
            i32::from_be_bytes(final_frame[4..8].try_into().unwrap()),
            -3
        );
        assert!(gunzip(&final_frame[12..]).unwrap().is_empty());
    }

    #[test]
    fn compressed_audio_size_and_body_match_the_original_pcm() {
        for n in [0, 2, 1274, 6400] {
            let pcm: Vec<u8> = (0..n).map(|i| (i * 31) as u8).collect();
            let packet = build_audio_request(&pcm, -17).unwrap();
            assert_eq!(
                u32::from_be_bytes(packet[8..12].try_into().unwrap()) as usize,
                packet.len() - 12
            );
            assert_eq!(&packet[12..], gzip(&pcm).unwrap());
        }
    }

    #[test]
    fn server_response_parser_skips_sequence_and_event_fields() {
        let payload = gzip(r#"{"result":{"text":"hello"}}"#.as_bytes()).unwrap();
        let mut frame = vec![0x11, 0x95, 0x11, 0x00];
        frame.extend_from_slice(&2_i32.to_be_bytes());
        frame.extend_from_slice(&7_i32.to_be_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);

        match parse_server_message(&frame).unwrap() {
            ServerMessage::Transcript {
                text,
                is_final,
                utterances,
                ..
            } => {
                assert_eq!(text, "hello");
                assert!(!is_final);
                assert!(utterances.is_empty());
            }
            ServerMessage::Empty => panic!("expected transcript"),
        }
    }

    #[test]
    fn positional_arrays_are_not_transcript_objects() {
        for json in [
            r#"{"result":["not a transcript",[]]}"#,
            r#"[{"text":"not a transcript"}]"#,
        ] {
            let (text, _, _) = transcript_fields(json).unwrap();
            assert!(text.is_empty());
        }
        assert!(transcript_fields(r#"{"result":{"text":"incomplete""#).is_err());
    }

    #[test]
    fn result_metadata_and_alternate_shapes_do_not_change_confirmed_text() {
        for (json, expected, definite, count) in [
            (
                r#"{"result":{"text":" 你🌹 ","utterances":[{"start_time":7,"text":"你🌹","words":[{"extra":5}]}]}}"#,
                " 你🌹 ",
                false,
                1,
            ),
            (
                r#"{"result":{"text":"原文","utterances":[{"text":" ","definite":true},{"text":"原文","start_time":-1}]}}"#,
                "原文",
                true,
                1,
            ),
            (
                r#"{"result":[{"text":"A"},{"metadata":1},{"text":"B"}]}"#,
                "AB",
                false,
                0,
            ),
        ] {
            let frame = server_text_frame(json.as_bytes(), false);
            let ServerMessage::Transcript {
                text,
                is_final,
                is_last_package,
                utterances,
                raw_payload_json,
            } = parse_server_message(&frame[2..]).unwrap()
            else {
                panic!("missing transcript")
            };
            assert_eq!(text, expected);
            assert_eq!(raw_payload_json, json);
            assert_eq!(is_final, definite);
            assert!(!is_last_package);
            assert_eq!(utterances.len(), count);
        }
    }

    #[test]
    fn server_response_parser_extracts_definite_utterances() {
        let payload = gzip(
            r#"{"result":{"text":"hello.","utterances":[{"text":"hello.","start_time":0,"end_time":860,"definite":true}]}}"#
                .as_bytes(),
        )
        .unwrap();
        let mut frame = vec![0x11, 0x91, 0x11, 0x00];
        frame.extend_from_slice(&2_i32.to_be_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);

        match parse_server_message(&frame).unwrap() {
            ServerMessage::Transcript {
                text,
                is_final,
                is_last_package,
                utterances,
                ..
            } => {
                assert_eq!(text, "hello.");
                assert!(is_final);
                assert!(!is_last_package);
                assert_eq!(utterances.len(), 1);
                assert_eq!(utterances[0].text, "hello.");
                assert_eq!(utterances[0].start_time, Some(0));
                assert_eq!(utterances[0].end_time, Some(860));
                assert!(utterances[0].definite);
            }
            ServerMessage::Empty => panic!("expected transcript"),
        }
    }

    #[tokio::test]
    async fn buffered_handshake_preserves_coalesced_first_frame_and_split_headers() {
        let header = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(&[0x82, 3, 1, 2, 3]);
        for capacity in [1, 7, header.len() - 1, 2048] {
            let mut reader = BufReader::with_capacity(capacity, bytes.as_slice());
            let response = read_handshake_response(&mut reader).await.unwrap();
            assert_eq!(response, header);
            let frame = read_ws_frame(&mut reader).await.unwrap();
            assert_eq!(frame.opcode, WS_OPCODE_BINARY);
            assert_eq!(frame.payload, [1, 2, 3]);
        }
    }

    #[tokio::test]
    async fn handshake_reader_bounds_unterminated_lines_and_detects_eof() {
        let mut oversized = vec![b'x'; MAX_HANDSHAKE_BYTES + 1];
        let mut reader = oversized.as_slice();
        assert!(matches!(
            read_handshake_response(&mut reader).await,
            Err(ProviderError::Protocol(_))
        ));
        assert_eq!(reader.len(), 1);
        oversized.truncate(MAX_HANDSHAKE_BYTES - 4);
        oversized.extend_from_slice(b"\r\n\r\n");
        assert_eq!(
            read_handshake_response(&mut oversized.as_slice())
                .await
                .unwrap(),
            oversized
        );
        let mut truncated = &b"HTTP/1.1 101 Switching Protocols\r\n"[..];
        assert!(matches!(
            read_handshake_response(&mut truncated).await,
            Err(ProviderError::Network(_))
        ));
    }

    #[tokio::test]
    #[ignore = "offline timing comparison with a simulated 20 ms connection"]
    async fn measure_connection_preparation() {
        use std::time::Instant;
        let mut times = [Vec::new(), Vec::new()];
        for i in 0..30 {
            for mode in [i % 2, 1 - i % 2] {
                let start = Instant::now();
                let connect = tokio::time::sleep(Duration::from_millis(20));
                let config = if mode == 0 {
                    connect.await;
                    tls_client_config().unwrap()
                } else {
                    tokio::join!(connect, prepare_tls_config()).1.unwrap()
                };
                times[mode].push(start.elapsed());
                drop(config);
            }
        }
        for (mode, mut samples) in ["serial", "overlapped"].into_iter().zip(times) {
            samples.sort_unstable();
            eprintln!("{mode} p50={:?} p95={:?}", samples[14], samples[28]);
        }
    }

    fn server_text_frame(json: &[u8], last: bool) -> Vec<u8> {
        assert!(json.len() + 8 < 126);
        let mut bytes = vec![
            0x82,
            (8 + json.len()) as u8,
            0x11,
            if last { 0x92 } else { 0x90 },
            0x10,
            0,
        ];
        bytes.extend_from_slice(&(json.len() as u32).to_be_bytes());
        bytes.extend_from_slice(json);
        bytes
    }

    async fn finish_with_server_bytes(
        bytes: Vec<u8>,
    ) -> (Result<String, ProviderError>, Option<TranscriptEvent>) {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.try_send(AudioChunk {
            bytes: vec![1, 2].into(),
            duration_ms: 1,
            is_final: true,
        })
        .unwrap();
        let (events, preview) = watch::channel(None);
        let peer = async move {
            let tail = read_ws_frame(&mut server).await.unwrap();
            assert_eq!(&tail.payload[..4], &[0x11, 0x23, 0x01, 0x00]);
            server.write_all(&bytes).await.unwrap();
            server.shutdown().await.unwrap();
        };
        let (result, ()) = tokio::join!(stream_audio(&mut client, rx, events, 1, "local"), peer);
        let last_event = preview.borrow().clone();
        (result, last_event)
    }

    #[tokio::test]
    async fn final_result_before_eof_is_delivered() {
        let frame = server_text_frame(br#"{"result":{"text":"complete"}}"#, true);
        let (result, preview) = finish_with_server_bytes(frame).await;
        assert_eq!(result, Ok("complete".into()));
        assert_eq!(preview.unwrap().text, "complete");
    }

    #[tokio::test]
    async fn definite_preview_without_terminal_packet_cannot_be_delivered() {
        let partial = server_text_frame(
            br#"{"result":{"text":"partial","utterances":[{"text":"partial","definite":true}]}}"#,
            false,
        );
        let (result, preview) = finish_with_server_bytes(partial).await;
        assert!(matches!(result, Err(ProviderError::Network(_))));
        assert!(preview.unwrap().is_final);
    }

    #[tokio::test]
    async fn burst_larger_than_read_queue_keeps_last_result_before_close() {
        let mut bytes = Vec::new();
        for n in 0..8 {
            let packet = json!({"result":{"text":n.to_string()}}).to_string();
            bytes.extend(server_text_frame(packet.as_bytes(), false));
        }
        bytes.extend(server_text_frame(br#"{"result":{"text":"all"}}"#, true));
        bytes.extend([0x88, 0]);
        let (result, preview) = finish_with_server_bytes(bytes).await;
        assert_eq!(result, Ok("all".into()));
        assert_eq!(preview.unwrap().provider_event_sequence, 9);
    }

    #[tokio::test]
    async fn a_result_before_the_audio_tail_cannot_authorize_incomplete_text() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        let (events, _) = watch::channel(None);
        server
            .write_all(&server_text_frame(
                br#"{"result":{"text":"too early"}}"#,
                true,
            ))
            .await
            .unwrap();
        let result = timeout(
            Duration::from_secs(1),
            stream_audio(&mut client, rx, events, 1, "local"),
        )
        .await
        .unwrap();
        assert!(
            matches!(result, Err(ProviderError::Protocol(_))),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn partial_audio_write_survives_previews_and_ping_without_replaying_bytes() {
        let (mut client, mut server) = tokio::io::duplex(2);
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.try_send(AudioChunk {
            bytes: vec![1, 2, 3, 4].into(),
            duration_ms: 1,
            is_final: true,
        })
        .unwrap();
        let (events, preview) = watch::channel(None);
        let peer = async {
            let first = server.read_u8().await.unwrap();
            for _ in 0..8 {
                server
                    .write_all(&server_text_frame(
                        br#"{"result":{"text":"partial"}}"#,
                        false,
                    ))
                    .await
                    .unwrap();
            }
            server.write_all(&[0x89, 1, 42]).await.unwrap();
            let prefix = [first];
            let mut stream = AsyncReadExt::chain(prefix.as_slice(), &mut server);
            let tail = read_ws_frame(&mut stream).await.unwrap();
            assert_eq!(tail.opcode, WS_OPCODE_BINARY);
            assert_eq!(
                i32::from_be_bytes(tail.payload[4..8].try_into().unwrap()),
                -2
            );
            assert_eq!(gunzip(&tail.payload[12..]).unwrap(), [1, 2, 3, 4]);
            let pong = read_ws_frame(&mut stream).await.unwrap();
            assert_eq!((pong.opcode, pong.payload), (WS_OPCODE_PONG, vec![42]));
            server
                .write_all(&server_text_frame(br#"{"result":{"text":"full"}}"#, true))
                .await
                .unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(stream_audio(&mut client, rx, events, 1, "local"), peer)
        })
        .await
        .unwrap();
        assert_eq!(result, Ok("full".into()));
        assert_eq!(
            preview.borrow().as_ref().unwrap().provider_event_sequence,
            9
        );
    }

    #[tokio::test]
    async fn peer_eof_during_a_blocked_audio_write_does_not_hang() {
        for previews in [0, 8] {
            timeout(Duration::from_secs(1), blocked_write_then_eof(previews))
                .await
                .expect("reading must progress independently of a blocked write");
        }
    }

    async fn blocked_write_then_eof(previews: usize) {
        let (mut client, mut server) = tokio::io::duplex(2);
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        tx.try_send(AudioChunk {
            bytes: vec![1, 2].into(),
            duration_ms: 1,
            is_final: true,
        })
        .unwrap();
        let (events, _) = watch::channel(None);
        let peer = async {
            server.read_u8().await.unwrap();
            for _ in 0..previews {
                server
                    .write_all(&server_text_frame(
                        br#"{"result":{"text":"preview"}}"#,
                        false,
                    ))
                    .await
                    .unwrap();
            }
            server.shutdown().await.unwrap();
        };
        let (result, ()) = tokio::join!(stream_audio(&mut client, rx, events, 1, "local"), peer);
        assert!(matches!(result, Err(ProviderError::Network(_))));
    }

    #[tokio::test]
    async fn empty_last_packet_ends_without_waiting_for_a_socket_close() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(tx);
        let (events, _preview) = watch::channel(None);
        let peer = async {
            read_ws_frame(&mut server).await.unwrap();
            server
                .write_all(&server_text_frame(br#"{"result":{"text":""}}"#, true))
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(
            timeout(
                Duration::from_secs(1),
                stream_audio(&mut client, rx, events, 1, "local")
            ),
            peer
        );
        assert_eq!(result.unwrap(), Err(ProviderError::NoSpeech));
    }

    #[tokio::test]
    async fn websocket_audio_frames_use_binary_opcode() {
        let payload = build_audio_request(&[1, 2, 3], 2).unwrap();
        let (mut client, mut server) = tokio::io::duplex(1024);

        write_ws_frame(&mut client, WS_OPCODE_BINARY, &payload)
            .await
            .unwrap();

        let mut header = [0u8; 2];
        server.read_exact(&mut header).await.unwrap();

        assert_eq!(header[0] & 0x0f, WS_OPCODE_BINARY);
    }

    #[test]
    fn handshake_request_uses_credentials_for_selected_auth_mode() {
        let mut config = provider_config();
        config.auth_mode = VolcengineAuthMode::ApiKey;
        let api_key_request = build_handshake_request(
            "example.com",
            443,
            "/asr?mode=stream",
            "websocket-key",
            &config,
            &VolcengineAuth {
                api_key: Some("api-secret".to_string()),
                ..VolcengineAuth::default()
            },
            "request-id",
        )
        .unwrap();
        assert!(api_key_request.contains("GET /asr?mode=stream HTTP/1.1"));
        assert!(api_key_request.contains("Host: example.com\r\n"));
        assert!(api_key_request.contains("X-Api-Key: api-secret\r\n"));
        assert!(!api_key_request.contains("X-Api-App-Key"));

        config.auth_mode = VolcengineAuthMode::AppAccess;
        let app_access_request = build_handshake_request(
            "example.com",
            8443,
            "/asr",
            "websocket-key",
            &config,
            &VolcengineAuth {
                app_key: Some("app-key".to_string()),
                access_key: Some("access-key".to_string()),
                ..VolcengineAuth::default()
            },
            "request-id",
        )
        .unwrap();
        assert!(app_access_request.contains("Host: example.com:8443\r\n"));
        assert!(app_access_request.contains("X-Api-App-Key: app-key\r\n"));
        assert!(app_access_request.contains("X-Api-Access-Key: access-key\r\n"));
        assert!(!app_access_request.contains("X-Api-Key"));
    }

    #[test]
    fn handshake_request_rejects_missing_credentials() {
        let mut config = provider_config();
        config.auth_mode = VolcengineAuthMode::ApiKey;
        assert!(matches!(
            build_handshake_request(
                "example.com",
                443,
                "/asr",
                "key",
                &config,
                &VolcengineAuth::default(),
                "request-id",
            ),
            Err(ProviderError::InvalidConfiguration(message))
                if message.contains("API credential")
        ));

        config.auth_mode = VolcengineAuthMode::AppAccess;
        assert!(matches!(
            build_handshake_request(
                "example.com",
                443,
                "/asr",
                "key",
                &config,
                &VolcengineAuth {
                    app_key: Some("app-key".to_string()),
                    ..VolcengineAuth::default()
                },
                "request-id",
            ),
            Err(ProviderError::InvalidConfiguration(message))
                if message.contains("access credential")
        ));
    }

    #[tokio::test]
    #[ignore = "requires live Volcengine credentials and network access"]
    async fn live_deployment_api_key_completes_raw_websocket_handshake() {
        let api_key = option_env!("GY_TYPING_ASR_API_KEY")
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .or_else(|| std::env::var("GY_TYPING_ASR_API_KEY").ok())
            .expect("GY_TYPING_ASR_API_KEY must be available");
        let adapter = VolcengineAdapter::new(
            VolcengineRuntimeProfile::from_deployment(),
            behavior_config(),
            VolcengineAuth {
                api_key: Some(api_key),
                ..VolcengineAuth::default()
            },
        );

        adapter.probe_connection().await.unwrap();
    }

    #[test]
    fn server_error_response_maps_provider_failure_categories() {
        let cases = [
            (45_000_002, "silence", "no_speech"),
            (429, "rate limit reached", "quota_exceeded"),
            (403, "credential rejected", "authentication_rejected"),
            (500, "unexpected failure", "protocol"),
        ];

        for (code, message, expected_reason) in cases {
            let error = match parse_server_message(&error_frame(code, message)) {
                Err(error) => error,
                Ok(_) => panic!("expected provider error for code {code}"),
            };
            assert_eq!(error.cancel_reason(), expected_reason);
        }
    }

    #[test]
    fn server_response_rejects_truncated_payloads() {
        assert!(matches!(
            parse_server_message(&[0x11, 0x91, 0x11]),
            Err(ProviderError::Protocol(message)) if message.contains("too short")
        ));

        let mut frame = vec![0x11, 0x91, 0x01, 0x00];
        frame.extend_from_slice(&1_i32.to_be_bytes());
        frame.extend_from_slice(&5_u32.to_be_bytes());
        frame.extend_from_slice(&[1, 2]);
        assert!(matches!(
            parse_server_message(&frame),
            Err(ProviderError::Protocol(message)) if message.contains("truncated")
        ));
    }

    #[test]
    fn corpus_context_ignores_blanks_and_respects_token_budget() {
        let hotword = "a".repeat(99);
        let context = build_corpus_context(&AsrSessionHints {
            hotwords: vec!["   ".to_string(), hotword.clone(), "overflow".to_string()],
            app_context: Some("应用上下文".to_string()),
            profile_context: Some("用户上下文".to_string()),
        })
        .expect("non-empty hotword should produce context");
        let value: Value = serde_json::from_str(&context).unwrap();

        assert_eq!(
            value.pointer("/hotwords/0/word").and_then(Value::as_str),
            Some(hotword.as_str())
        );
        assert_eq!(
            value
                .pointer("/context_data/0/text")
                .and_then(Value::as_str),
            Some("应")
        );
        assert!(value.pointer("/context_data/1").is_none());
    }
}
