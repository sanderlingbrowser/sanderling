/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The websocket handler has three main responsibilities:
//! 1) initiate the initial HTTP connection and process the response
//! 2) ensure any DOM requests for sending/closing are propagated to the network
//! 3) transmit any incoming messages/closing to the DOM
//!
//! In order to accomplish this, the handler uses a long-running loop that selects
//! over events from the network and events from the DOM, using async/await to avoid
//! the need for a dedicated thread per websocket.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_tungstenite::WebSocketStream;
use async_tungstenite::tokio::{ClientStream, client_async_tls_with_connector_and_config};
use futures::stream::StreamExt;
use headers::{
    Authorization, Connection, HeaderMapExt, SecWebsocketKey, SecWebsocketVersion, Upgrade,
};
use http::HeaderMap;
use http::header::{self, HeaderName, HeaderValue};
use log::{debug, trace, warn};
use net_traits::cookie_context::CookieContext;
use net_traits::request::{CredentialsMode, Origin, RequestBuilder, RequestMode};
use net_traits::{CookieSource, MessageData, WebSocketDomAction, WebSocketNetworkEvent};
use profile_traits::generic_callback::GenericCallback as ProfileGenericCallback;
use servo_base::generic_channel::CallbackSetter;
use servo_url::ServoUrl;
use tokio::net::TcpStream;
use tokio::select;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_rustls::TlsConnector;
use tungstenite::error::{Error, ProtocolError, UrlError};
use tungstenite::handshake::client::Response;
use tungstenite::protocol::CloseFrame;
use tungstenite::{ClientRequestBuilder, Message};

use crate::async_runtime::spawn_task;
use crate::connector::{Network, TlsConfig};
use crate::cookie::ServoCookie;
use crate::hosts::replace_host;
use crate::proxy::{self, ProxyStream, Route};
use crate::inspector::Talk;
use crate::request_filter;
use crate::http_loader::HttpState;


/// Create a Request object for the initial HTTP request.
/// This request contains `Origin`, `Sec-WebSocket-Protocol`, `Authorization`,
/// and `Cookie` headers as appropriate.
/// Returns an error if any header values are invalid or tungstenite cannot create
/// the desired request.
pub fn create_handshake_request(
    request: RequestBuilder,
    http_state: Arc<HttpState>,
) -> Result<net_traits::request::Request, Error> {
    let origin = request.url.origin();

    let client = request.client.as_ref();
    let page_origin = client.map_or(&request.origin, |client| &client.origin);

    let mut headers = HeaderMap::new();
    headers.insert(
        "Origin",
        // Changed for Sanderling: this was the origin of the server, so that it took every site for
        // its own.
        HeaderValue::from_str(&match page_origin {
            Origin::Origin(origin) => origin.ascii_serialization(),
            Origin::Client => origin.ascii_serialization(),
        })?,
    );

    let host = format!(
        "{}",
        origin
            .host()
            .ok_or_else(|| Error::Url(UrlError::NoHostName))?
    );
    headers.insert("Host", HeaderValue::from_str(&host)?);

    // https://websockets.spec.whatwg.org/#concept-websocket-establish
    // 3. Append (`Upgrade`, `websocket`) to request’s header list.
    headers.typed_insert(Upgrade::websocket());

    // 4. Append (`Connection`, `Upgrade`) to request’s header list.
    headers.typed_insert(Connection::upgrade());

    // 5. Let keyValue be a nonce consisting of a randomly selected 16-byte value that has been
    // forgiving-base64-encoded and isomorphic encoded.
    let mut nonce: [u8; 16] = [0; 16];
    rand::fill(&mut nonce);
    let sec_websocket_key_header: SecWebsocketKey = nonce.into();

    // 6. Append (`Sec-WebSocket-Key`, keyValue) to request’s header list.
    headers.typed_insert(sec_websocket_key_header);

    // 7. Append (`Sec-WebSocket-Version`, `13`) to request’s header list.
    headers.typed_insert(SecWebsocketVersion::V13);

    // 8. For each protocol in protocols, combine (`Sec-WebSocket-Protocol`, protocol) in request’s
    // header list.
    let protocols = match request.mode {
        RequestMode::WebSocket {
            ref protocols,
            original_url: _,
        } => protocols,
        _ => unreachable!("How did we get here?"),
    };
    if !protocols.is_empty() {
        let protocols = protocols.join(",");
        headers.insert("Sec-WebSocket-Protocol", HeaderValue::from_str(&protocols)?);
    }

    let mut cookie_jar = http_state.cookie_jar.write();
    cookie_jar.remove_expired_cookies_for_url(&request.url);
    let context = CookieContext::for_request_builder(&request);
    // Changed for Sanderling: the browser's own connections have none.
    if request.credentials_mode != CredentialsMode::Omit &&
        let Some(cookie_list) =
        cookie_jar.cookies_for_url(&request.url, CookieSource::HTTP, &context)
    {
        headers.insert("Cookie", HeaderValue::from_str(&cookie_list)?);
    }

    if request.url.password().is_some() || request.url.username() != "" {
        headers.typed_insert(Authorization::basic(
            request.url.username(),
            request.url.password().unwrap_or(""),
        ));
    }
    Ok(request.headers(headers).build())
}

/// Process an HTTP response resulting from a WS handshake.
/// This ensures that any `Cookie` or HSTS headers are recognized.
/// Returns an error if the protocol selected by the handshake doesn't
/// match the list of provided protocols in the original request.
fn process_ws_response(
    http_state: &HttpState,
    response: &Response,
    resource_url: &ServoUrl,
    protocols: &[String],
    context: &CookieContext,
) -> Result<Option<String>, Error> {
    trace!("processing websocket http response for {}", resource_url);
    let mut protocol_in_use = None;
    if let Some(protocol_name) = response.headers().get("Sec-WebSocket-Protocol") {
        let protocol_name = protocol_name.to_str().unwrap_or("");
        if !protocols.is_empty() && !protocols.iter().any(|p| protocol_name == (*p)) {
            return Err(Error::Protocol(ProtocolError::InvalidHeader(Box::new(
                HeaderName::from_static("sec-websocket-protocol"),
            ))));
        }
        protocol_in_use = Some(protocol_name.to_string());
    }

    let mut jar = http_state.cookie_jar.write();
    // TODO(eijebong): Replace thise once typed headers settled on a cookie impl
    for cookie in response.headers().get_all(header::SET_COOKIE) {
        let cookie_bytes = cookie.as_bytes();
        if !ServoCookie::is_valid_name_or_value(cookie_bytes) {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(cookie_bytes) &&
            let Some(cookie) =
                ServoCookie::from_cookie_string(s, resource_url, CookieSource::HTTP) &&
            let Some(cookie) = cookie.allowed_in(context)
        {
            jar.push(cookie, resource_url, CookieSource::HTTP);
        }
    }

    http_state
        .hsts_list
        .write()
        .update_hsts_list_from_response(resource_url, response.headers());

    Ok(protocol_in_use)
}

#[derive(Debug)]
enum DomMsg {
    Abort,
    Send(Message),
    Close(Option<(u16, String)>),
}

/// Initialize a listener for DOM actions. These are routed from the IPC channel
/// to a tokio channel that the main WS client task uses to receive them.
fn setup_dom_listener(
    dom_action_receiver: CallbackSetter<WebSocketDomAction>,
    initiated_close: Arc<AtomicBool>,
) -> UnboundedReceiver<DomMsg> {
    let (sender, receiver) = unbounded_channel();

    dom_action_receiver.set_callback(move |message| {
        let dom_action = message.expect("Ws dom_action message to deserialize");
        trace!("handling WS DOM action: {:?}", dom_action);
        match dom_action {
            WebSocketDomAction::Abort => {
                initiated_close.store(true, Ordering::SeqCst);
                let _ = sender.send(DomMsg::Abort);
            },
            WebSocketDomAction::SendMessage(MessageData::Text(data)) => {
                if let Err(e) = sender.send(DomMsg::Send(Message::Text(data.into()))) {
                    warn!("Error sending websocket message: {:?}", e);
                }
            },
            WebSocketDomAction::SendMessage(MessageData::Binary(data)) => {
                if let Err(e) = sender.send(DomMsg::Send(Message::Binary(data.into()))) {
                    warn!("Error sending websocket message: {:?}", e);
                }
            },
            WebSocketDomAction::Close(code, reason) => {
                if initiated_close.fetch_or(true, Ordering::SeqCst) {
                    return;
                }
                let frame = code.map(move |c| (c, reason.unwrap_or_default()));
                if let Err(e) = sender.send(DomMsg::Close(frame)) {
                    warn!("Error closing websocket: {:?}", e);
                }
            },
        }
    });

    receiver
}

/// Tells the page what the server has said. Returns false if it was the last word.
fn pass_on(
    msg: Message,
    resource_event_sender: &ProfileGenericCallback<WebSocketNetworkEvent>,
) -> bool {
    match msg {
        Message::Text(s) => {
            let message = MessageData::Text(s.as_str().to_owned());
            if let Err(e) = resource_event_sender
                .send(WebSocketNetworkEvent::MessageReceived(message))
            {
                warn!("Error sending websocket notification: {:?}", e);
                return false;
            }
        }

        Message::Binary(v) => {
            let message = MessageData::Binary(v.to_vec());
            if let Err(e) = resource_event_sender
                .send(WebSocketNetworkEvent::MessageReceived(message))
            {
                warn!("Error sending websocket notification: {:?}", e);
                return false;
            }
        }

        Message::Ping(_) | Message::Pong(_) => {}

        Message::Close(frame) => {
            let (reason, code) = match frame {
                Some(frame) => (frame.reason, Some(frame.code.into())),
                None => ("".into(), None),
            };
            debug!("Websocket connection closing due to ({:?}) {}", code, reason);
            let _ = resource_event_sender.send(WebSocketNetworkEvent::Close(
                code,
                reason.to_string(),
            ));
            return false;
        }

        Message::Frame(_) => {
            warn!("Unexpected websocket frame message");
        }
    }
    true
}

/// Listen for WS events from the DOM and the network until one side
/// closes the connection or an error occurs. Since this is an async
/// function that uses the select operation, it will run as a task
/// on the WS tokio runtime.
async fn run_ws_loop(
    mut dom_receiver: UnboundedReceiver<DomMsg>,
    resource_event_sender: ProfileGenericCallback<WebSocketNetworkEvent>,
    mut stream: WebSocketStream<ClientStream<ProxyStream>>,
    inspected: Talk,
) {
    loop {
        select! {
            dom_msg = dom_receiver.recv() => {
                trace!("processing dom msg: {:?}", dom_msg);
                let dom_msg = match dom_msg {
                    Some(msg) => msg,
                    None => break,
                };
                match dom_msg {
                    DomMsg::Abort => break,
                    DomMsg::Send(m) => {
                        inspected.sent(&m);
                        if let Err(e) = stream.send(m).await {
                            warn!("error sending websocket message: {:?}", e);
                        }
                    },
                    DomMsg::Close(frame) => {
                        if let Err(e) = stream.close(frame.map(|(code, reason)| {
                            CloseFrame {
                                code: code.into(),
                                reason: reason.into(),
                            }
                        })).await {
                            warn!("error closing websocket: {:?}", e);
                        }
                    },
                }
            }
            ws_msg = stream.next() => {
                trace!("processing WS stream: {:?}", ws_msg);
                let msg = match ws_msg {
                    Some(Ok(msg)) => msg,
                    Some(Err(e)) => {
                        warn!("Error in WebSocket communication: {:?}", e);
                        let _ = resource_event_sender.send(WebSocketNetworkEvent::Fail);
                        break;
                    },
                    None => {
                        warn!("Error in WebSocket communication");
                        let _ = resource_event_sender.send(WebSocketNetworkEvent::Fail);
                        break;
                    }
                };
                inspected.heard(&msg);
                if !pass_on(msg, &resource_event_sender) {
                    break;
                }
            }
        }
    }
}

/// Which address decides about the proxy. The scheme is that of a page by now, but there can be a
/// proxy for WebSockets alone.
fn way(request: &net_traits::request::Request) -> url::Url {
    let url = request.url();
    let mut way = url.as_url().clone();
    let scheme = if url.is_secure_scheme() { "wss" } else { "ws" };
    match way.set_scheme(scheme) {
        Ok(()) => way,
        Err(()) => request.original_url().into_url(),
    }
}

/// The address that the server hears.
fn address(request: &net_traits::request::Request) -> ServoUrl {
    let mut address = request.original_url();
    if address.scheme() == "ws" && request.url().scheme() == "https" {
        address.as_mut_url().set_scheme("wss").unwrap();
    }
    address
}

async fn connect_directly(domain: &str, port: u16) -> std::io::Result<ProxyStream> {
    let found = tokio::net::lookup_host((domain, port)).await?;
    let addresses = request_filter::allowed_addresses(domain, found)?;
    Ok(ProxyStream::direct(TcpStream::connect(&*addresses).await?, None))
}

/// Initiate a new async WS connection. Returns an error if the connection fails
/// for any reason, or if the response isn't valid. Otherwise, the endless WS
/// listening loop will be started.
pub(crate) async fn start_websocket(
    http_state: Arc<HttpState>,
    resource_event_sender: ProfileGenericCallback<WebSocketNetworkEvent>,
    protocols: &[String],
    client: &net_traits::request::Request,
    tls_config: TlsConfig,
    dom_action_receiver: CallbackSetter<WebSocketDomAction>,
) -> Result<Response, Error> {
    trace!("starting WS connection to {}", client.url());

    let initiated_close = Arc::new(AtomicBool::new(false));
    let mut dom_receiver = setup_dom_listener(dom_action_receiver, initiated_close.clone());

    let url = client.url();
    let host = replace_host(url.host_str().expect("URL has no host"));
    let mut net_url = client.url().into_url();
    net_url
        .set_host(Some(&host))
        .map_err(|e| Error::Url(UrlError::UnableToConnect(e.to_string())))?;

    let domain = net_url
        .host()
        .ok_or_else(|| Error::Url(UrlError::NoHostName))?;
    let port = net_url
        .port_or_known_default()
        .ok_or_else(|| Error::Url(UrlError::UnableToConnect("Unknown port".into())))?;

    if let Network::Apart(network) = &*http_state.client {
        let open = async {
            let routes = proxy::routes(&way(client)).await?;
            let headers = &client.headers;
            let place = (domain.to_string(), port);
            network.talk(&routes, address(client).to_string(), place, headers).await
        };
        let (mut talk, response) = select! {
            biased;
            _ = dom_receiver.recv() => return Err(Error::ConnectionClosed),
            result = open => match result {
                Ok((response, talk)) => (talk, response),
                Err(error) => return Err(Error::Io(std::io::Error::other(error))),
            },
        };
        let context = CookieContext::for_request(client);
        let protocol_in_use =
            process_ws_response(&http_state, &response, &url, protocols, &context)?;
        let established = WebSocketNetworkEvent::ConnectionEstablished { protocol_in_use };
        let inspected = Talk::new(client);
        if !initiated_close.load(Ordering::SeqCst) &&
            resource_event_sender.send(established).is_ok()
        {
            spawn_task(async move {
                loop {
                    select! {
                        said = dom_receiver.recv() => match said {
                            None | Some(DomMsg::Abort) => break,
                            Some(DomMsg::Send(message)) => {
                                inspected.sent(&message);
                                talk.say(message);
                            },
                            Some(DomMsg::Close(frame)) => talk.close(frame),
                        },
                        heard = talk.hear() => {
                            let Some(message) = heard else {
                                warn!("Error in WebSocket communication");
                                let _ = resource_event_sender.send(WebSocketNetworkEvent::Fail);
                                break;
                            };
                            inspected.heard(&message);
                            if !pass_on(message, &resource_event_sender) {
                                break;
                            }
                        },
                    }
                }
            });
        }
        return Ok(response);
    }

    // Race the entire connection attempt (including DNS, TCP and TLS) against
    // cancellation, so a stalled handshake cannot retain the DOM callback.
    let connection = async {
        // Sanderling: only to addresses that the embedder's filter allows.
        let domain = domain.to_string();
        let routes = proxy::routes(&way(client)).await.map_err(|error| Error::Io(std::io::Error::other(error)))?;
        let mut result = Err(Error::Url(UrlError::UnableToConnect("no way".into())));
        for route in proxy::in_order(&routes) {
            result = match route {
                Route::Direct => connect_directly(&domain, port).await.map_err(Error::Io),
                Route::Through(server) => {
                    let host = domain.trim_matches(['[', ']']);
                    let stream = proxy::connect(&server, host, port, false, &tls_config).await;
                    stream.map_err(|failure| {
                        proxy::note_failure(&failure);
                        Error::Io(std::io::Error::other(failure))
                    })
                },
            };
            if result.is_ok() {
                break;
            }
        }
        let socket = result?;
        let connector = TlsConnector::from(Arc::new(tls_config));

        // TODO(pylbrecht): move request conversion to a separate function
        let original_url = address(client);
        let mut builder =
            ClientRequestBuilder::new(original_url.as_str().parse().expect("unable to parse URI"));
        for (key, value) in client.headers.iter() {
            builder = builder.with_header(
                key.as_str(),
                value
                    .to_str()
                    .expect("unable to convert header value to string"),
            );
        }

        client_async_tls_with_connector_and_config(builder, socket, Some(connector), None).await
    };
    let (stream, response) = select! {
        biased;
        // No messages can be sent while CONNECTING, so the first DOM action
        // must be Abort or Close. Dropping `connection` releases the pending socket.
        _ = dom_receiver.recv() => return Err(Error::ConnectionClosed),
        result = connection => result?,
    };

    let context = CookieContext::for_request(client);
    let protocol_in_use =
        process_ws_response(&http_state, &response, &url, protocols, &context)?;

    let inspected = Talk::new(client);
    if !initiated_close.load(Ordering::SeqCst) {
        if resource_event_sender
            .send(WebSocketNetworkEvent::ConnectionEstablished { protocol_in_use })
            .is_err()
        {
            return Ok(response);
        }

        trace!("about to start ws loop for {}", url);
        spawn_task(run_ws_loop(dom_receiver, resource_event_sender, stream, inspected));
    } else {
        trace!("client closed connection for {}, not running loop", url);
    }
    Ok(response)
}
