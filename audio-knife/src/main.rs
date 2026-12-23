//! A context switch websocket server that supports the protocol of mod_audio_fork

mod app_error;
mod event_scheduler;
mod mod_audio_fork;
mod selftest;
mod server_event_router;

use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{self, Path, WebSocketUpgrade};
use axum::response::{IntoResponse, Json};
use axum::routing::get;
use axum::serve::ListenerExt;
use base64::Engine as _;
use base64::engine::general_purpose;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use server_event_router::ServerEventRouter;
use tokio::net::TcpListener;
use tokio::sync::mpsc::{Receiver, Sender, UnboundedReceiver, channel, unbounded_channel};
use tokio::{pin, select};
use tracing::{Instrument, Span, debug, error, info, info_span, trace, warn};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::FmtSpan;
use uuid::Uuid;

use context_switch::billing_collector::BillingCollector;
use context_switch::{
    AudioFormat, AudioFrame, BillingId, ClientEvent, ContextSwitch, ConversationId, InputModality,
    ServerEvent, audio,
};

use crate::mod_audio_fork::AudioForkEvent;

const DEFAULT_PORT: u16 = 8123;

/// The WebSocket subprotocol that the C++ mod_audio_fork requests by default.
const AUDIO_FORK_SUBPROTOCOL: &str = "audio.drachtio.org";

#[tokio::main]
async fn main() -> Result<()> {
    let env_path = dotenvy::dotenv_override();

    tracing_subscriber::fmt()
        // With instrument() spans are entered and exited all the time, so we log NEW and CLOSE only
        // for now.
        .with_span_events(FmtSpan::NEW | FmtSpan::CLOSE)
        // The rest is equivalent to fmt::init().
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    info!(
        "Starting {} v{}",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    );

    if let Ok(env_path) = env_path {
        info!("Environment variables loaded from {env_path:?}");
    }

    context_switch::install_tls_crypto_provider();
    selftest::run();

    let addr = {
        match env::var("AUDIO_KNIFE_ADDRESS") {
            Ok(addr) => addr.parse().expect("Failed to parse AUDIO_KNIFE_ADDRESS"),
            Err(_) => SocketAddr::from(([127, 0, 0, 1], DEFAULT_PORT)),
        }
    };

    // ADR: For security reasons, this is an environment variable, and is not passed as playback
    // service parameters to the playback service.
    let local_files = env::var("AUDIO_KNIFE_LOCAL_FILES")
        .map(|path| PathBuf::from(&path))
        .ok();

    let trace_dir = env::var("AUDIO_KNIFE_TRACES")
        .map(|path| PathBuf::from(&path))
        .ok();

    info!("Local files path: {local_files:?}");
    info!("Audio traces: {trace_dir:?}");

    {
        let args = env::args();
        let args: Vec<String> = args.collect();
        if args.len() == 2 && args[1] == "check-health" {
            return check_health(addr).await;
        }
        if args.len() != 1 {
            bail!("No arguments except `check-health` are expected")
        }
    }

    // Channel from context_switch to event_scheduler.
    //
    // Because it's not possible to block audio data that is sent, yet, an unbounded channel is
    // needed.
    let (cs_sender, cs_receiver) = unbounded_channel();

    let server_event_distributor = Arc::new(Mutex::new(ServerEventRouter::default()));

    let registry = {
        let registry = context_switch::registry();

        let playback_service = playback::Playback { local_files };
        registry.add_service("playback", playback_service)
    };

    let billing_collector = Arc::new(Mutex::new(BillingCollector::default()));

    let state = State {
        billing_collector: billing_collector.clone(),
        context_switch: Arc::new(Mutex::new(
            ContextSwitch::new(registry.into(), cs_sender, trace_dir)
                .with_billing_collector(billing_collector),
        )),
        server_event_router: server_event_distributor.clone(),
    };

    let app = axum::Router::new()
        .route("/", get(ws_get))
        .route(
            "/billing-records/{billing_id}/take",
            get(take_billing_records),
        )
        .with_state(state);

    // IMPORTANT: attempt to set `TCP_NODELAY` on every incoming connection.
    // We need to disable the Nagle algorithm to properly support low latency
    // live streaming small audio packets.
    let listener = TcpListener::bind(addr).await?.tap_io(|tcp_stream| {
        if let Err(err) = tcp_stream.set_nodelay(true) {
            error!("failed to set TCP_NODELAY on incoming connection: {err:#}");
        }
    });
    info!("Listening on {:?}", addr);

    select! {
        r = axum::serve(listener, app) => {
            info!("Axum server ended");
            r?
        },
        r = server_event_dispatcher(cs_receiver, server_event_distributor) => {
            info!("Server event dispatcher ended");
            r?
        }
    };

    Ok(())
}

async fn server_event_dispatcher(
    mut receiver: UnboundedReceiver<ServerEvent>,
    distributor: Arc<Mutex<ServerEventRouter>>,
) -> Result<()> {
    loop {
        match receiver.recv().await {
            Some(event) => {
                if let Err(e) = distributor.lock().expect("poisoned").dispatch(event) {
                    // Because of the asynchronous nature of cross-conversation events, events not
                    // reaching their conversations may happen.
                    //
                    // Also in shutdown scenarios, we might not be able to deliver Stopped events.
                    debug!("Ignored failure to deliver server event: {e}")
                }
            }
            None => {
                bail!("Receiver dropped");
            }
        }
    }
}

#[derive(Debug, Clone)]
struct State {
    billing_collector: Arc<Mutex<BillingCollector>>,
    context_switch: Arc<Mutex<ContextSwitch>>,
    server_event_router: Arc<Mutex<ServerEventRouter>>,
}

async fn ws_get(
    axum::extract::State(state): axum::extract::State<State>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    // Some WebSocket clients, such as tungstenite, reject the handshake when the server does not
    // confirm the subprotocol they requested.
    ws.protocols([AUDIO_FORK_SUBPROTOCOL])
        .on_upgrade(move |socket| ws_driver(state.clone(), socket))
}

async fn ws_driver(state: State, websocket: WebSocket) {
    info!("Client connected");
    if let Err(e) = ws(state, websocket).await {
        let chain = e.chain();
        let error = chain
            .into_iter()
            .map(|e| e.to_string())
            .collect::<Vec<String>>()
            .join(": ");

        error!("WebSocket error: {error}")
    }
    info!("Client disconnected");
}

#[derive(Debug)]
struct Pong(Bytes);

async fn ws(state: State, mut websocket: WebSocket) -> Result<()> {
    // Wait for the first message event, assuming this is the start event for the conversation.

    match websocket.recv().await {
        Some(msg) => {
            let msg = msg?;
            let (mut ws_sender, mut ws_receiver) = websocket.split();
            let (session_state, conversation_span, cs_receiver) =
                SessionState::start_session(state, msg, &mut ws_sender, &mut ws_receiver).await?;

            ws_session(session_state, cs_receiver, ws_sender, ws_receiver)
                .instrument(conversation_span)
                .await
        }
        None => {
            info!("WebSocket closed before first message was received");
            Ok(())
        }
    }
}

async fn ws_session(
    mut session_state: SessionState,
    cs_receiver: UnboundedReceiver<ServerEvent>,
    ws_sender: SplitSink<WebSocket, Message>,
    mut ws_receiver: SplitStream<WebSocket>,
) -> Result<()> {
    let billing_collector = session_state.state.billing_collector.clone();

    // Channel from event_scheduler to websocket dispatcher. Currently unbounded, because it's not
    // clear in what granularity audio frames and billing records are sent through.
    let (scheduler_sender, scheduler_receiver) = unbounded_channel();

    let (pong_sender, pong_receiver) = channel(4);

    // The event scheduler
    let scheduler = event_scheduler::event_scheduler(cs_receiver, scheduler_sender);
    pin!(scheduler);

    let dispatcher = dispatch_channel_messages(
        &billing_collector,
        session_state.billing_id.clone(),
        pong_receiver,
        scheduler_receiver,
        ws_sender,
    );
    pin!(dispatcher);

    let mut peer_close_received = false;

    loop {
        select! {
            msg = ws_receiver.next() => {
                match msg {
                    Some(Ok(msg)) => {
                        if let Message::Close(_) = &msg {
                            peer_close_received = true;
                        }

                        session_state.process_request(&pong_sender, msg)?;
                    }
                    Some(Err(r)) => {
                        bail!(r);
                    }
                    None => {
                        if peer_close_received {
                            info!("WebSocket stream ended after peer-initiated close handshake");
                        } else {
                            warn!("WebSocket stream ended without a close frame (peer disconnected abruptly)");
                        }
                        return Ok(())
                    }
                }
            }
            r = &mut dispatcher => {
                r.context("Dispatcher")?;
                info!("Dispatcher ended; closing websocket session from server side");
                return Ok(())
            }
            r = &mut scheduler => {
                r.context("Event scheduler")?;
                info!("Event scheduler ended; closing websocket session from server side");
                return Ok(())
            }
        }
    }
}

#[derive(Debug)]
struct SessionState {
    state: State,
    conversation: ConversationId,
    /// The format of the binary messages sent via the websocket from mod_audio_fork.
    input_audio_format: Option<AudioFormat>,
    billing_id: Option<BillingId>,
}

impl Drop for SessionState {
    fn drop(&mut self) {
        // First remove the target, so that - when we send the stop event to ContextSwitch, it's
        // guaranteed that no events are delivered anymore to the client.
        if let Ok(mut distributor) = self.state.server_event_router.lock() {
            if distributor
                .remove_conversation_target(&self.conversation)
                .is_err()
            {
                error!("Internal error: Failed to remove conversation target");
            }
        } else {
            error!("Internal error: Can't lock server event distributor");
        }

        // Now send the stop event to shut down the service gracefully. This happens asynchronously.
        if let Err(e) = self
            .state
            .context_switch
            .lock()
            .expect("Poison error")
            .process(ClientEvent::Stop {
                id: self.conversation.clone(),
            })
        {
            error!("Internal error: Failed to send the final stop event: {e:?}");
        }
    }
}

impl SessionState {
    async fn start_session(
        state: State,
        msg: Message,
        websocket_sender: &mut SplitSink<WebSocket, Message>,
        websocket_receiver: &mut SplitStream<WebSocket>,
    ) -> Result<(Self, Span, UnboundedReceiver<ServerEvent>)> {
        let Message::Text(msg) = msg else {
            // What about Ping?
            bail!("Expecting first WebSocket message to be text");
        };

        // Our start msg may contain additional information to parameterize output redirection.
        // Deserialize to value first so that we parse the JSON only once.
        let json_value = Self::decode_json_value(msg.as_str())?;

        let start_aux: StartEventAuxiliary = serde_json::from_value(json_value.clone())?;
        Self::verify_start(&json_value, &start_aux)?;

        let short_conversation_id = short_conversation_id(&start_aux.id);
        let conversation_span = info_span!("conversation", cid = %short_conversation_id);

        let (session_state, se_receiver) = Self::finish_start_session(
            state,
            json_value,
            start_aux,
            websocket_sender,
            websocket_receiver,
        )
        .instrument(conversation_span.clone())
        .await?;

        Ok((session_state, conversation_span, se_receiver))
    }

    async fn finish_start_session(
        state: State,
        mut json_value: Value,
        start_aux: StartEventAuxiliary,
        websocket_sender: &mut SplitSink<WebSocket, Message>,
        websocket_receiver: &mut SplitStream<WebSocket>,
    ) -> Result<(Self, UnboundedReceiver<ServerEvent>)> {
        if start_aux.defer_params {
            let params_request = AudioForkEvent::json(json!({
                "type": "sendParams",
                "id": &start_aux.id,
            }))?;
            mod_audio_fork::dispatch_event(websocket_sender, params_request).await?;
            debug!("Waiting for deferred params WebSocket message");
            let params = Self::receive_deferred_params(&start_aux.id, websocket_receiver).await?;
            debug!("Received deferred params WebSocket message");
            json_value
                .as_object_mut()
                .expect("validated start object")
                .insert("params".into(), params);
        }

        let start_event: ClientEvent = serde_json::from_value(json_value.clone())?;

        let ClientEvent::Start {
            input_modality,
            ref billing_id,
            ..
        } = start_event
        else {
            bail!("Expecting first WebSocket message to be a ClientEvent::Start event");
        };

        let conversation = start_event.conversation_id().clone();

        // If this is a start event with Audio. Use the sample rate from the input modalities for
        // dispatching audio when receiving a binary samples message.
        let input_audio_format = if let InputModality::Audio { format } = input_modality {
            Some(format)
        } else {
            None
        };

        // Output path is unbounded for now.
        let (se_sender, se_receiver) = unbounded_channel();

        state
            .server_event_router
            .lock()
            .expect("Poison error")
            .add_conversation_target(
                conversation.clone(),
                se_sender,
                start_aux.redirect_output_to,
            )?;

        let billing_id = billing_id.clone();

        state
            .context_switch
            .lock()
            .expect("Poison error")
            .process(start_event)?;

        Ok((
            Self {
                state,
                conversation,
                input_audio_format,
                billing_id,
            },
            se_receiver,
        ))
    }

    fn verify_start(start: &Value, start_aux: &StartEventAuxiliary) -> Result<()> {
        let start = start
            .as_object()
            .context("Deferred start must be a JSON object")?;

        if start_aux.r#type != "start" {
            bail!("Expecting first WebSocket message to be a ClientEvent::Start event");
        }
        if start_aux.defer_params && start.contains_key("params") {
            bail!("Deferred start must not contain inline params");
        }

        Ok(())
    }

    async fn receive_deferred_params(
        start_id: &ConversationId,
        websocket: &mut SplitStream<WebSocket>,
    ) -> Result<Value> {
        let text = loop {
            let msg = websocket
                .next()
                .await
                .context("WebSocket closed before deferred params message was received")??;

            if let Some(text) = Self::expect_text_ignoring_other_messages(msg)? {
                break text;
            }
        };

        let deferred: DeferredParamsMessage =
            serde_json::from_value(Self::decode_json_value(text.as_str())?)?;

        if deferred.r#type != "params" {
            bail!("Expecting deferred params WebSocket message to have type `params`");
        }
        if &deferred.id != start_id {
            bail!(
                "Received deferred params for an unexpected conversation: `{}`, expected `{start_id}`",
                deferred.id
            );
        }

        Ok(deferred.params)
    }

    fn expect_text_ignoring_other_messages(msg: Message) -> Result<Option<String>> {
        match msg {
            Message::Text(text) => Ok(Some(text.to_string())),
            Message::Close(_) => bail!("WebSocket closed while waiting for a text message"),
            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) => Ok(None),
        }
    }

    fn process_request(&mut self, pong_sender: &Sender<Pong>, msg: Message) -> Result<()> {
        match msg {
            Message::Text(msg) => {
                let client_event = Self::decode_client_event(msg.as_str())?;
                debug!("Received client event: `{client_event:?}`");

                // Be sure we don't process events for other than the one we got with the first start event.
                {
                    let conversation = client_event.conversation_id();
                    if conversation != &self.conversation {
                        bail!(
                            "Received client event from an unexpected conversation: `{conversation}`, expected `{}`",
                            self.conversation
                        );
                    }
                }

                // We don't expect stop events coming via AudioFork. The only way to stop the
                // conversation is to close the socket.
                //
                // This might change in the future.
                if let ClientEvent::Stop { .. } = client_event {
                    bail!("Internal Error: Unexpected stop event. Just close the socket instead!");
                }

                self.state
                    .context_switch
                    .lock()
                    .expect("Poison error")
                    .process(client_event)
            }
            Message::Binary(samples) => {
                if let Some(audio_format) = self.input_audio_format {
                    let frame = AudioFrame {
                        format: audio_format,
                        samples: audio::from_le_bytes(samples),
                    };
                    self.state
                        .context_switch
                        .lock()
                        .expect("Poison error")
                        .post_audio_frame(&self.conversation, frame)?;
                } else {
                    // Don't log this for now, we may receive audio frames for TTS, for example.
                    // TODO: may add an additional flag to mod_audio_fork to suppress this.
                    // debug!("Audio input ignored (this conversation has no audio input)")
                }
                Ok(())
            }
            Message::Ping(payload) => {
                info!("Received ping message: {payload:02X?}");
                pong_sender
                    .try_send(Pong(payload))
                    .context("Sending pong event")?;
                Ok(())
            }
            Message::Pong(msg) => {
                debug!("Received pong message: {msg:02X?}");
                Ok(())
            }
            Message::Close(msg) => {
                if let Some(msg) = &msg {
                    info!(
                        code = msg.code,
                        reason = %msg.reason,
                        "WebSocket close initiated by peer"
                    );
                } else {
                    info!("WebSocket close initiated by peer (no close details)");
                }
                Ok(())
            }
        }
    }

    fn decode_client_event(msg: &str) -> Result<ClientEvent> {
        let json_value = Self::decode_json_value(msg)?;
        serde_json::from_value(json_value).context("Deserializing client event")
    }

    /// Because the argument parser of mod_audio_fork may ignore JSON with spaces in it, two formats
    /// are currently supported: verbatim json and base64: prefixed base64 json.
    fn decode_json_value(msg: &str) -> Result<Value> {
        if let Some(base64_str) = msg.strip_prefix("base64:") {
            let decoded_bytes = general_purpose::STANDARD
                .decode(base64_str)
                .context("Decoding base64 string")?;

            serde_json::from_slice(&decoded_bytes).context("Deserializing decoded base64 JSON")
        } else {
            serde_json::from_str(msg).context("Deserializing ClientEvent")
        }
    }
}

fn short_conversation_id(conversation: &ConversationId) -> String {
    let id = conversation.as_str();
    match Uuid::parse_str(id) {
        Ok(uuid) => {
            let bytes = uuid.as_bytes();
            format!(
                "{:02x}{:02x}{:02x}{:02x}",
                bytes[0], bytes[1], bytes[2], bytes[3]
            )
        }
        Err(_) => id.into(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartEventAuxiliary {
    pub r#type: String,
    pub id: ConversationId,
    /// Optional field to specify the conversation ID to which the output should be redirected.
    pub redirect_output_to: Option<ConversationId>,
    #[serde(default)]
    pub defer_params: bool,
}

#[derive(Deserialize)]
struct DeferredParamsMessage {
    pub r#type: String,
    pub id: ConversationId,
    pub params: Value,
}

/// Dispatches outgoing server events and pongs to the socket's sink.
async fn dispatch_channel_messages(
    billing_collector: &Arc<Mutex<BillingCollector>>,
    billing_id: Option<BillingId>,
    mut pong_receiver: Receiver<Pong>,
    mut server_event_receiver: UnboundedReceiver<ServerEvent>,
    mut socket: SplitSink<WebSocket, Message>,
) -> Result<()> {
    loop {
        select! {
            pong = pong_receiver.recv() => {
                if let Some(Pong(payload)) = pong {
                    debug!("Sending pong: {payload:02X?}");
                    socket.send(Message::Pong(payload)).await?;
                } else {
                    bail!("Pong sender vanished");
                }
            }
            event = server_event_receiver.recv() => {
                if let Some(event) = event {
                    dispatch_server_event(billing_collector, billing_id.as_ref(), &mut socket, event).await?;
                } else {
                    bail!("Context switch event sender vanished");
                }
            }
        }
    }
}

async fn dispatch_server_event(
    billing_collector: &Arc<Mutex<BillingCollector>>,
    billing_id: Option<&BillingId>,
    socket: &mut SplitSink<WebSocket, Message>,
    event: ServerEvent,
) -> Result<()> {
    // Everything besides Audio and ClearAudio gets pushed to FreeSWITCH via the json type.
    match event {
        ServerEvent::Audio { samples, .. } => {
            mod_audio_fork::dispatch_audio(socket, samples.into()).await
        }
        ServerEvent::ClearAudio { .. } => {
            mod_audio_fork::dispatch_event(socket, AudioForkEvent::kill_audio()).await
        }
        ServerEvent::BillingRecords {
            service,
            scope,
            records,
            ..
        } => {
            if let Some(billing_id) = billing_id {
                billing_collector
                    .lock()
                    .unwrap()
                    .record(billing_id, &service, scope, records)
            } else {
                // A inband billing record without an billing id is currently not supported and a hard error.
                bail!(
                    "Internal error: Received a ServerEvent::BillingRecords but without a billing id."
                );
            }
        }
        event => mod_audio_fork::dispatch_json(socket, event).await,
    }
}

/// We implement the healthcheck directly in the executable for two reasons:
///
/// - Pulling in `curl` increases the image size too much
/// - The semantics of a health check should be defined by the application and not in the
///   `Dockerfile`.
async fn check_health(address: SocketAddr) -> Result<()> {
    let uri = format!("http://{address}");
    let status = reqwest::get(uri).await?.status();
    if status != StatusCode::OK {
        bail!("Healthcheck failed with status code {}", status)
    }
    Ok(())
}

/// Takes billing records by ID
async fn take_billing_records(
    extract::State(state): extract::State<State>,
    Path(billing_id): Path<String>,
) -> impl IntoResponse {
    let billing_id = BillingId::from(billing_id);

    // Get billing records from the context_switch instance
    let records = state
        .billing_collector
        .lock()
        .expect("poisoned lock")
        .collect(&billing_id);

    match records.len() {
        0 => trace!("Took 0 billing records for ID: {billing_id}"),
        count => info!("Took {count} billing records for ID: {billing_id}"),
    }

    // Return the records as JSON - if the billing_id doesn't exist, this will be an empty array
    Json(records).into_response()
}

#[cfg(test)]
mod tests {
    use axum::body::Bytes;
    use axum::extract::ws::Message;
    use serde_json::json;

    use super::{SessionState, StartEventAuxiliary};

    #[test]
    fn accepts_deferred_start_without_inline_params() {
        let start = json!({
            "type": "start",
            "id": "conversation-id",
            "deferParams": true,
        });
        let auxiliary: StartEventAuxiliary = serde_json::from_value(start.clone()).unwrap();

        SessionState::verify_start(&start, &auxiliary).unwrap();
    }

    #[test]
    fn rejects_non_start_before_receiving_deferred_params() {
        let start = json!({
            "type": "text",
            "id": "conversation-id",
            "deferParams": true,
        });
        let auxiliary: StartEventAuxiliary = serde_json::from_value(start.clone()).unwrap();

        let error = SessionState::verify_start(&start, &auxiliary).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Expecting first WebSocket message to be a ClientEvent::Start event")
        );
    }

    #[test]
    fn rejects_deferred_start_with_inline_params() {
        let start = json!({
            "type": "start",
            "id": "conversation-id",
            "deferParams": true,
            "params": {},
        });
        let auxiliary: StartEventAuxiliary = serde_json::from_value(start.clone()).unwrap();

        let error = SessionState::verify_start(&start, &auxiliary).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("Deferred start must not contain inline params")
        );
    }

    #[test]
    fn text_expectation_ignores_non_text_messages() {
        for message in [
            Message::Binary(Bytes::new()),
            Message::Ping(Bytes::new()),
            Message::Pong(Bytes::new()),
        ] {
            assert!(
                SessionState::expect_text_ignoring_other_messages(message)
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn text_expectation_rejects_close() {
        let error =
            SessionState::expect_text_ignoring_other_messages(Message::Close(None)).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("WebSocket closed while waiting for a text message")
        );
    }
}
