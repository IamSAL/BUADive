//! The two WebSockets: what Dive is doing, and the live screen.
use super::pair::Visitor;
use super::{Answer, App, Reply, Request, Site};
use anyhow::{Context, Result};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use serde_json::json;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error, Message};

const EVERY: Duration = Duration::from_millis(250);
const PING: Duration = Duration::from_secs(20);
/// Browsers answer pings by themselves, so a phone this quiet is gone.
const SILENCE: Duration = Duration::from_secs(60);
const SEND: Duration = Duration::from_secs(20);
const SHARING_OFF: u16 = 4001;
const MAX_MESSAGE: usize = 1024 * 1024;

pub(super) fn wanted(request: &Request) -> bool {
    request.method == "GET" && matches!(request.path.as_str(), "/api/events" | "/api/vnc")
}

/// Upgrades the connection and stays until either side leaves. An `Err` still has to be sent.
pub(super) async fn open<A: App, S: AsyncRead + AsyncWrite + Unpin + Send>(
    stream: &mut S, request: &Request, rest: Vec<u8>, visitor: &Visitor, site: &Site<A>,
) -> Result<(), Answer> {
    let accept = accept(request)?;
    let live = request.path == "/api/vnc";
    let screen = if live {
        timeout(Duration::from_secs(3), TcpStream::connect(site.screen_sharing)).await.ok().and_then(Result::ok)
    } else {
        None
    };
    if let Some(screen) = &screen { let _ = screen.set_nodelay(true); }
    let head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
    if !matches!(timeout(SEND, stream.write_all(head.as_bytes())).await, Ok(Ok(()))) { return Ok(()); }
    let limits = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let (mut to_phone, mut from_phone) =
        WebSocketStream::from_partially_read(stream, rest, Role::Server, Some(limits)).await.split();
    match screen {
        // A page cannot see why an upgrade was refused, only why a socket was closed.
        None if live => {
            let _ = send(&mut to_phone, Message::Close(Some(CloseFrame { code: SHARING_OFF.into(), reason: "Screen Sharing is off".into() }))).await;
            return Ok(());
        }
        None => tokio::select! {
            _ = events(&mut to_phone, &site.app) => {}
            _ = async { while next(&mut from_phone).await.is_some() {} } => {}
            () = site.access.gone(visitor) => {}
        },
        Some(screen) => {
            let (from_screen, to_screen) = screen.into_split();
            tokio::select! {
                _ = picture(from_screen, &mut to_phone) => {}
                _ = input(&mut from_phone, to_screen) => {}
                () = site.access.gone(visitor) => {}
            }
        }
    }
    let _ = timeout(Duration::from_secs(1), to_phone.close()).await;
    Ok(())
}

fn accept(request: &Request) -> Result<String, Answer> {
    let has = |name: &str, value: &str| request.headers.get(name)
        .is_some_and(|v| v.split(',').any(|v| v.trim().eq_ignore_ascii_case(value)));
    match request.headers.get("sec-websocket-key") {
        Some(key) if has("upgrade", "websocket") && has("connection", "upgrade") && has("sec-websocket-version", "13") => {
            Ok(derive_accept_key(key.as_bytes()))
        }
        _ => Err(Answer {
            reply: Reply::error("426 Upgrade Required", "Open this as a WebSocket."),
            headers: "Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n".into(),
        }),
    }
}

async fn send(to: &mut (impl Sink<Message, Error = Error> + Unpin), message: Message) -> Result<()> {
    Ok(timeout(SEND, to.send(message)).await??)
}

/// `None` once the phone left or fell silent.
async fn next(from: &mut (impl Stream<Item = Result<Message, Error>> + Unpin)) -> Option<Message> {
    timeout(SILENCE, from.next()).await.ok()??.ok().filter(|m| !m.is_close())
}

async fn events<A: App>(to_phone: &mut (impl Sink<Message, Error = Error> + Unpin), app: &A) -> Result<()> {
    let mut last = String::new();
    let mut pings = 0u64;
    let mut pinged = Instant::now();
    let mut tick = tokio::time::interval(EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let state = app.state().to_string();
        if state != last {
            send(to_phone, Message::text(state.clone())).await?;
            last = state;
        }
        if pinged.elapsed() >= PING {
            pings += 1;
            pinged = Instant::now();
            send(to_phone, Message::text(json!({ "ping": pings }).to_string())).await?;
            send(to_phone, Message::Ping(Default::default())).await?;
        }
    }
}

async fn picture(mut screen: impl AsyncRead + Unpin, to_phone: &mut (impl Sink<Message, Error = Error> + Unpin)) -> Result<()> {
    let mut chunk = vec![0; 64 * 1024];
    let mut ping = tokio::time::interval(PING);
    loop {
        tokio::select! {
            n = screen.read(&mut chunk) => match n? {
                0 => return Ok(()),
                n => send(to_phone, Message::binary(chunk[..n].to_vec())).await?,
            },
            _ = ping.tick() => send(to_phone, Message::Ping(Default::default())).await?,
        }
    }
}

async fn input(from_phone: &mut (impl Stream<Item = Result<Message, Error>> + Unpin), mut screen: impl AsyncWrite + Unpin) -> Result<()> {
    loop {
        match next(from_phone).await.context("the phone left")? {
            Message::Binary(bytes) => timeout(SEND, screen.write_all(&bytes)).await??,
            Message::Ping(_) | Message::Pong(_) => {}
            _ => return Ok(()),
        }
    }
}
