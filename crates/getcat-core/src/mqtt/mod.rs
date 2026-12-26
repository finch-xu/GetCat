//! MQTT 3.1.1 & 5.0 client powered by `rumqttc`, reusing GetCat's `rustls` (`aws-lc-rs`) TLS stack.

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::http::tls_config;
use crate::model::{
    ClientCert, MqttQos, MqttSettings, MqttSubscription, MqttVersion, RequestDraft, RequestSettings,
};

const CHANNEL_CAP: usize = 256;
const EVENTLOOP_CAP: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum MqttError {
    #[error("invalid MQTT broker URL: {0}")]
    InvalidUrl(String),
    #[error("connection failed: {0}")]
    Connect(String),
}

/// Direction of a message in the MQTT timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MqttDir {
    Published,
    Received,
}

/// One published or received MQTT message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttMessage<B = Vec<u8>> {
    pub dir: MqttDir,
    pub topic: String,
    pub payload: B,
    pub qos: MqttQos,
    pub retain: bool,
    pub at_ms: u64,
}

/// Outgoing commands sent from the UI to the MQTT session task.
#[derive(Debug, Clone)]
pub enum MqttCmd {
    Subscribe {
        topic: String,
        qos: MqttQos,
    },
    Unsubscribe {
        topic: String,
    },
    Publish {
        topic: String,
        payload: Vec<u8>,
        qos: MqttQos,
        retain: bool,
    },
    Disconnect,
}

/// Events emitted by the MQTT session task back to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MqttEvent {
    Connected { session_present: bool },
    Subscribed { topic: String, qos: MqttQos },
    Unsubscribed { topic: String },
    Message(MqttMessage),
    Disconnected { reason: String },
    Error(String),
}

/// Bidirectional handle to an active MQTT session.
#[derive(Debug)]
pub struct MqttSession {
    pub outgoing: mpsc::Sender<MqttCmd>,
    pub events: mpsc::Receiver<MqttEvent>,
}

/// Parsed broker transport scheme & host/port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MqttTransportKind {
    Tcp,
    Tls,
    Ws,
    Wss,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttEndpoint {
    pub transport: MqttTransportKind,
    pub host: String,
    pub port: u16,
    pub ws_url: String,
}

/// Parameters required to establish an MQTT connection.
#[derive(Debug, Clone)]
pub struct MqttRequest {
    pub url: String,
    pub settings: MqttSettings,
    pub verify_tls: bool,
    pub timeout: Duration,
    pub custom_ca_certs: Vec<PathBuf>,
    pub client_certs: Vec<ClientCert>,
}

/// Returns `true` if the URL uses an explicit `mqtt://` or `mqtts://` scheme.
pub fn is_mqtt_url(url: &str) -> bool {
    let bytes = url.trim_start().as_bytes();
    (bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"mqtt://"))
        || (bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"mqtts://"))
}

pub fn request_from_draft(
    draft: &RequestDraft,
    verify_tls: bool,
    timeout: Duration,
) -> MqttRequest {
    MqttRequest {
        url: draft.url.clone(),
        settings: draft.mqtt.clone(),
        verify_tls,
        timeout,
        custom_ca_certs: Vec::new(),
        client_certs: Vec::new(),
    }
}

/// Builds an [`MqttRequest`] from a resolved draft and workspace [`RequestSettings`], carrying
/// custom Root CA PEMs and host-matched mTLS client certificates.
pub fn request_from_draft_with_settings(
    draft: &RequestDraft,
    settings: &RequestSettings,
    timeout: Duration,
) -> MqttRequest {
    let verify_tls = draft.options.verify_tls.unwrap_or(settings.verify_tls);
    MqttRequest {
        url: draft.url.clone(),
        settings: draft.mqtt.clone(),
        verify_tls,
        timeout,
        custom_ca_certs: settings.custom_ca_certs.clone(),
        client_certs: settings.client_certs.clone(),
    }
}

/// Parses `mqtt://`, `mqtts://`, `ws://`, `wss://`, or `host[:port]` into an [`MqttEndpoint`].
pub fn parse_mqtt_endpoint(raw_url: &str) -> Result<MqttEndpoint, MqttError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(MqttError::InvalidUrl("broker URL is empty".to_string()));
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("mqtt://{trimmed}")
    };
    let parsed = url::Url::parse(&normalized).map_err(|e| MqttError::InvalidUrl(e.to_string()))?;
    let host = parsed
        .host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| MqttError::InvalidUrl(trimmed.to_string()))?;

    let (transport, default_port) = match parsed.scheme() {
        "mqtt" | "tcp" => (MqttTransportKind::Tcp, 1883),
        "mqtts" | "ssl" | "tls" => (MqttTransportKind::Tls, 8883),
        "ws" => (MqttTransportKind::Ws, 80),
        "wss" => (MqttTransportKind::Wss, 443),
        other => {
            return Err(MqttError::InvalidUrl(format!(
                "unsupported scheme '{other}'"
            )));
        }
    };
    let port = parsed.port().unwrap_or(default_port);

    Ok(MqttEndpoint {
        transport,
        host,
        port,
        ws_url: normalized,
    })
}

fn to_v3_qos(q: MqttQos) -> rumqttc::QoS {
    match q {
        MqttQos::AtMostOnce => rumqttc::QoS::AtMostOnce,
        MqttQos::AtLeastOnce => rumqttc::QoS::AtLeastOnce,
        MqttQos::ExactlyOnce => rumqttc::QoS::ExactlyOnce,
    }
}

fn from_v3_qos(q: rumqttc::QoS) -> MqttQos {
    match q {
        rumqttc::QoS::AtMostOnce => MqttQos::AtMostOnce,
        rumqttc::QoS::AtLeastOnce => MqttQos::AtLeastOnce,
        rumqttc::QoS::ExactlyOnce => MqttQos::ExactlyOnce,
    }
}

fn to_v5_qos(q: MqttQos) -> rumqttc::v5::mqttbytes::QoS {
    match q {
        MqttQos::AtMostOnce => rumqttc::v5::mqttbytes::QoS::AtMostOnce,
        MqttQos::AtLeastOnce => rumqttc::v5::mqttbytes::QoS::AtLeastOnce,
        MqttQos::ExactlyOnce => rumqttc::v5::mqttbytes::QoS::ExactlyOnce,
    }
}

fn from_v5_qos(q: rumqttc::v5::mqttbytes::QoS) -> MqttQos {
    match q {
        rumqttc::v5::mqttbytes::QoS::AtMostOnce => MqttQos::AtMostOnce,
        rumqttc::v5::mqttbytes::QoS::AtLeastOnce => MqttQos::AtLeastOnce,
        rumqttc::v5::mqttbytes::QoS::ExactlyOnce => MqttQos::ExactlyOnce,
    }
}

fn build_transport(
    ep: &MqttEndpoint,
    verify_tls: bool,
    custom_ca_certs: &[PathBuf],
    client_certs: &[ClientCert],
) -> Result<rumqttc::Transport, MqttError> {
    match ep.transport {
        MqttTransportKind::Tcp => Ok(rumqttc::Transport::Tcp),
        MqttTransportKind::Ws => Ok(rumqttc::Transport::Ws),
        MqttTransportKind::Tls => {
            let identity = tls_config::select_client_identity(&ep.host, client_certs)
                .map_err(MqttError::Connect)?;
            let cfg = tls_config::plain_rustls_config_with(
                verify_tls,
                &[],
                custom_ca_certs,
                identity.as_deref(),
            )
            .map_err(MqttError::Connect)?;
            Ok(rumqttc::Transport::Tls(rumqttc::TlsConfiguration::Rustls(
                cfg,
            )))
        }
        MqttTransportKind::Wss => {
            let identity = tls_config::select_client_identity(&ep.host, client_certs)
                .map_err(MqttError::Connect)?;
            let cfg = tls_config::plain_rustls_config_with(
                verify_tls,
                &[],
                custom_ca_certs,
                identity.as_deref(),
            )
            .map_err(MqttError::Connect)?;
            Ok(rumqttc::Transport::Wss(rumqttc::TlsConfiguration::Rustls(
                cfg,
            )))
        }
    }
}

/// Connects to an MQTT 3.1.1 or 5.0 broker and spawns the event-loop driver task.
pub async fn connect(req: MqttRequest) -> Result<MqttSession, MqttError> {
    let ep = parse_mqtt_endpoint(&req.url)?;
    let transport = build_transport(&ep, req.verify_tls, &req.custom_ca_certs, &req.client_certs)?;
    let client_id = if req.settings.client_id.trim().is_empty() {
        let id = ulid::Ulid::generate().to_string();
        format!("getcat-{}", &id[..8.min(id.len())])
    } else {
        req.settings.client_id.trim().to_string()
    };
    let host = match ep.transport {
        MqttTransportKind::Ws | MqttTransportKind::Wss => ep.ws_url.clone(),
        _ => ep.host.clone(),
    };
    let keep_alive = Duration::from_secs(req.settings.keep_alive_secs.max(5) as u64);
    let initial_subs: Vec<MqttSubscription> = req
        .settings
        .subscriptions
        .iter()
        .filter(|s| s.enabled && !s.topic.trim().is_empty())
        .cloned()
        .collect();

    let (cmd_tx, cmd_rx) = mpsc::channel::<MqttCmd>(CHANNEL_CAP);
    let (events_tx, events_rx) = mpsc::channel::<MqttEvent>(CHANNEL_CAP);
    let started = Instant::now();

    match req.settings.version {
        MqttVersion::V311 => {
            let mut opts = rumqttc::MqttOptions::new(client_id, host, ep.port);
            opts.set_keep_alive(keep_alive);
            opts.set_clean_session(req.settings.clean_session);
            opts.set_transport(transport);
            if !req.settings.username.is_empty() || !req.settings.password.is_empty() {
                opts.set_credentials(&req.settings.username, &req.settings.password);
            }
            if !req.settings.will_topic.trim().is_empty() {
                opts.set_last_will(rumqttc::LastWill::new(
                    req.settings.will_topic.trim(),
                    req.settings.will_payload.as_bytes(),
                    to_v3_qos(req.settings.will_qos),
                    req.settings.will_retain,
                ));
            }
            let (client, eventloop) = rumqttc::AsyncClient::new(opts, EVENTLOOP_CAP);
            tokio::spawn(drive_v3(
                client,
                eventloop,
                initial_subs,
                cmd_rx,
                events_tx,
                started,
            ));
        }
        MqttVersion::V5 => {
            let mut opts = rumqttc::v5::MqttOptions::new(client_id, host, ep.port);
            opts.set_keep_alive(keep_alive);
            opts.set_clean_start(req.settings.clean_session);
            opts.set_transport(transport);
            if !req.settings.username.is_empty() || !req.settings.password.is_empty() {
                opts.set_credentials(&req.settings.username, &req.settings.password);
            }
            if !req.settings.will_topic.trim().is_empty() {
                opts.set_last_will(rumqttc::v5::mqttbytes::v5::LastWill::new(
                    req.settings.will_topic.trim(),
                    req.settings.will_payload.as_bytes(),
                    to_v5_qos(req.settings.will_qos),
                    req.settings.will_retain,
                    None,
                ));
            }
            let (client, eventloop) = rumqttc::v5::AsyncClient::new(opts, EVENTLOOP_CAP);
            tokio::spawn(drive_v5(
                client,
                eventloop,
                initial_subs,
                cmd_rx,
                events_tx,
                started,
            ));
        }
    }

    Ok(MqttSession {
        outgoing: cmd_tx,
        events: events_rx,
    })
}

async fn drive_v3(
    client: rumqttc::AsyncClient,
    mut eventloop: rumqttc::EventLoop,
    initial_subs: Vec<MqttSubscription>,
    mut cmd_rx: mpsc::Receiver<MqttCmd>,
    events_tx: mpsc::Sender<MqttEvent>,
    started: Instant,
) {
    let at = || started.elapsed().as_millis() as u64;
    let mut connected_once = false;
    loop {
        tokio::select! {
            ev = eventloop.poll() => {
                match ev {
                    Ok(rumqttc::Event::Incoming(rumqttc::Incoming::ConnAck(ack))) => {
                        if !connected_once {
                            connected_once = true;
                            for sub in &initial_subs {
                                let _ = client.subscribe(sub.topic.trim(), to_v3_qos(sub.qos)).await;
                                let _ = events_tx.send(MqttEvent::Subscribed {
                                    topic: sub.topic.trim().to_string(),
                                    qos: sub.qos,
                                }).await;
                            }
                        }
                        if events_tx.send(MqttEvent::Connected { session_present: ack.session_present }).await.is_err() {
                            let _ = client.disconnect().await;
                            return;
                        }
                    }
                    Ok(rumqttc::Event::Incoming(rumqttc::Incoming::Publish(p))) => {
                        let msg = MqttMessage {
                            dir: MqttDir::Received,
                            topic: p.topic,
                            payload: p.payload.to_vec(),
                            qos: from_v3_qos(p.qos),
                            retain: p.retain,
                            at_ms: at(),
                        };
                        if events_tx.send(MqttEvent::Message(msg)).await.is_err() {
                            let _ = client.disconnect().await;
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let _ = events_tx.send(MqttEvent::Error(e.to_string())).await;
                        return;
                    }
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(MqttCmd::Subscribe { topic, qos }) => {
                        let t = topic.trim().to_string();
                        if t.is_empty() {
                            continue;
                        }
                        match client.subscribe(&t, to_v3_qos(qos)).await {
                            Ok(()) => {
                                let _ = events_tx.send(MqttEvent::Subscribed { topic: t, qos }).await;
                            }
                            Err(e) => {
                                let _ = events_tx.send(MqttEvent::Error(e.to_string())).await;
                            }
                        }
                    }
                    Some(MqttCmd::Unsubscribe { topic }) => {
                        let t = topic.trim().to_string();
                        if t.is_empty() {
                            continue;
                        }
                        match client.unsubscribe(&t).await {
                            Ok(()) => {
                                let _ = events_tx.send(MqttEvent::Unsubscribed { topic: t }).await;
                            }
                            Err(e) => {
                                let _ = events_tx.send(MqttEvent::Error(e.to_string())).await;
                            }
                        }
                    }
                    Some(MqttCmd::Publish { topic, payload, qos, retain }) => {
                        let t = topic.trim().to_string();
                        if t.is_empty() {
                            continue;
                        }
                        match client.publish(&t, to_v3_qos(qos), retain, payload.clone()).await {
                            Ok(()) => {
                                let _ = events_tx.send(MqttEvent::Message(MqttMessage {
                                    dir: MqttDir::Published,
                                    topic: t,
                                    payload,
                                    qos,
                                    retain,
                                    at_ms: at(),
                                })).await;
                            }
                            Err(e) => {
                                let _ = events_tx.send(MqttEvent::Error(e.to_string())).await;
                            }
                        }
                    }
                    Some(MqttCmd::Disconnect) | None => {
                        let _ = client.disconnect().await;
                        let _ = events_tx.send(MqttEvent::Disconnected { reason: "Disconnected".into() }).await;
                        return;
                    }
                }
            }
        }
    }
}

async fn drive_v5(
    client: rumqttc::v5::AsyncClient,
    mut eventloop: rumqttc::v5::EventLoop,
    initial_subs: Vec<MqttSubscription>,
    mut cmd_rx: mpsc::Receiver<MqttCmd>,
    events_tx: mpsc::Sender<MqttEvent>,
    started: Instant,
) {
    let at = || started.elapsed().as_millis() as u64;
    let mut connected_once = false;
    loop {
        tokio::select! {
            ev = eventloop.poll() => {
                match ev {
                    Ok(rumqttc::v5::Event::Incoming(rumqttc::v5::Incoming::ConnAck(ack))) => {
                        if !connected_once {
                            connected_once = true;
                            for sub in &initial_subs {
                                let _ = client.subscribe(sub.topic.trim(), to_v5_qos(sub.qos)).await;
                                let _ = events_tx.send(MqttEvent::Subscribed {
                                    topic: sub.topic.trim().to_string(),
                                    qos: sub.qos,
                                }).await;
                            }
                        }
                        if events_tx.send(MqttEvent::Connected { session_present: ack.session_present }).await.is_err() {
                            let _ = client.disconnect().await;
                            return;
                        }
                    }
                    Ok(rumqttc::v5::Event::Incoming(rumqttc::v5::Incoming::Publish(p))) => {
                        let topic = String::from_utf8_lossy(&p.topic).into_owned();
                        let msg = MqttMessage {
                            dir: MqttDir::Received,
                            topic,
                            payload: p.payload.to_vec(),
                            qos: from_v5_qos(p.qos),
                            retain: p.retain,
                            at_ms: at(),
                        };
                        if events_tx.send(MqttEvent::Message(msg)).await.is_err() {
                            let _ = client.disconnect().await;
                            return;
                        }
                    }
                    Ok(rumqttc::v5::Event::Incoming(rumqttc::v5::Incoming::Disconnect(_))) => {
                        let _ = events_tx.send(MqttEvent::Disconnected { reason: "Broker disconnected".into() }).await;
                        return;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let _ = events_tx.send(MqttEvent::Error(e.to_string())).await;
                        return;
                    }
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(MqttCmd::Subscribe { topic, qos }) => {
                        let t = topic.trim().to_string();
                        if t.is_empty() {
                            continue;
                        }
                        match client.subscribe(&t, to_v5_qos(qos)).await {
                            Ok(()) => {
                                let _ = events_tx.send(MqttEvent::Subscribed { topic: t, qos }).await;
                            }
                            Err(e) => {
                                let _ = events_tx.send(MqttEvent::Error(e.to_string())).await;
                            }
                        }
                    }
                    Some(MqttCmd::Unsubscribe { topic }) => {
                        let t = topic.trim().to_string();
                        if t.is_empty() {
                            continue;
                        }
                        match client.unsubscribe(&t).await {
                            Ok(()) => {
                                let _ = events_tx.send(MqttEvent::Unsubscribed { topic: t }).await;
                            }
                            Err(e) => {
                                let _ = events_tx.send(MqttEvent::Error(e.to_string())).await;
                            }
                        }
                    }
                    Some(MqttCmd::Publish { topic, payload, qos, retain }) => {
                        let t = topic.trim().to_string();
                        if t.is_empty() {
                            continue;
                        }
                        match client.publish(&t, to_v5_qos(qos), retain, payload.clone()).await {
                            Ok(()) => {
                                let _ = events_tx.send(MqttEvent::Message(MqttMessage {
                                    dir: MqttDir::Published,
                                    topic: t,
                                    payload,
                                    qos,
                                    retain,
                                    at_ms: at(),
                                })).await;
                            }
                            Err(e) => {
                                let _ = events_tx.send(MqttEvent::Error(e.to_string())).await;
                            }
                        }
                    }
                    Some(MqttCmd::Disconnect) | None => {
                        let _ = client.disconnect().await;
                        let _ = events_tx.send(MqttEvent::Disconnected { reason: "Disconnected".into() }).await;
                        return;
                    }
                }
            }
        }
    }
}
