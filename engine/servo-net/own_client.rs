/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: requests of the browser itself that carry a secret of the user, such as
//! the key for an online model. They share nothing with those of pages: no cookies, no cache, no
//! connection, no exception for a certificate, and no extension or developer tool sees them. The
//! process that reads what servers send (`apart.rs`) has no part in it either.
//!
//! Each has a connection of its own, over HTTPS only. Nothing is followed elsewhere or sent twice,
//! and nothing is logged.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use http::header::{ACCEPT_ENCODING, CONTENT_LENGTH, HOST};
use http::{HeaderMap, Method, Request, Uri};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls_pki_types::ServerName;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tower::Service;

use crate::async_runtime::spawn_task_with_handle;
use crate::calls;
use crate::connector::{ProxyConnector, TlsConfig};
use crate::proxy::Routes;

const CONNECT_LIMIT: Duration = Duration::from_secs(40);
/// How long the server may say nothing.
const QUIET_LIMIT: Duration = Duration::from_secs(120);
const WHOLE_LIMIT: Duration = Duration::from_secs(600);
const LONGEST_ANSWER: usize = 8 * 1024 * 1024;

pub struct Message {
    /// Without a port. It always is the usual one.
    pub host: &'static str,
    pub path: String,
    /// Mark the secret ones with `set_sensitive`.
    pub headers: HeaderMap,
    /// None is a GET, anything else a POST.
    pub body: Option<Vec<u8>>,
}

pub enum Part {
    /// Comes once and first. Redirects come like anything else.
    Status(u16),
    Bytes(Bytes),
    /// Comes once and last.
    End(Result<(), Problem>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Problem {
    /// Nothing was sent.
    Unreachable,
    /// Nothing was sent, because it might not have been safe.
    Unsafe,
    /// The server may have got all of it.
    Broken,
}

/// Dropping it ends the connection.
pub struct Exchange(JoinHandle<()>);

impl Drop for Exchange {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Sends a message. `routes` finds the way to an address, without asking extensions. `on_part` is
/// called on a thread of the network.
pub fn send(
    message: Message,
    routes: impl Future<Output = Result<Routes, Problem>> + Send + 'static,
    mut on_part: impl FnMut(Part) + Send + 'static,
) -> Exchange {
    Exchange(spawn_task_with_handle(async move {
        let result = match calls::strict_tls_config() {
            Some(tls) => exchange(message, 443, tls, routes, &mut on_part).await,
            None => Err(Problem::Unsafe),
        };
        on_part(Part::End(result));
    }))
}

/// The same, once it is known how to check certificates. Only tests use another port and ask here.
pub async fn exchange(
    message: Message,
    port: u16,
    tls: Arc<TlsConfig>,
    routes: impl Future<Output = Result<Routes, Problem>>,
    on_part: &mut (impl FnMut(Part) + Send),
) -> Result<(), Problem> {
    let connect = async {
        let routes = routes.await?;
        let address = format!("https://{}:{port}/", message.host);
        let address = address.parse::<Uri>().map_err(|_| Problem::Unreachable)?;
        let mut connector = ProxyConnector::alone(routes, (*tls).clone());
        let stream = connector.call(address).await.map_err(|_| Problem::Unreachable)?;
        let mut tls = (*tls).clone();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name = ServerName::try_from(message.host).map_err(|_| Problem::Unreachable)?;
        let stream = TlsConnector::from(Arc::new(tls)).connect(name, stream.into_inner());
        stream.await.map_err(|_| Problem::Unreachable)
    };
    let stream = timeout(CONNECT_LIMIT, connect).await.map_err(|_| Problem::Unreachable)??;
    let connection = http1::handshake(TokioIo::new(stream)).await;
    let (mut sender, connection) = connection.map_err(|_| Problem::Unreachable)?;

    let request = request(message)?;
    let answer = async {
        let answer = timeout(QUIET_LIMIT, sender.send_request(request)).await;
        let answer = answer.map_err(|_| Problem::Broken)?.map_err(|_| Problem::Broken)?;
        on_part(Part::Status(answer.status().as_u16()));
        let mut body = answer.into_body();
        let mut length = 0;
        loop {
            let frame = timeout(QUIET_LIMIT, body.frame()).await.map_err(|_| Problem::Broken)?;
            let Some(frame) = frame else {
                return Ok(());
            };
            // Trailers say nothing that anybody waits for.
            if let Ok(bytes) = frame.map_err(|_| Problem::Broken)?.into_data() {
                length += bytes.len();
                if length > LONGEST_ANSWER {
                    return Err(Problem::Broken);
                }
                on_part(Part::Bytes(bytes));
            }
        }
    };
    // Both run in this task, so that nothing goes on once it has been dropped.
    let both = async {
        tokio::pin!(answer);
        tokio::select! {
            result = &mut answer => result,
            // What came before the end is still to be read.
            _ = connection => answer.await,
        }
    };
    timeout(WHOLE_LIMIT, both).await.unwrap_or(Err(Problem::Broken))
}

fn request(message: Message) -> Result<Request<Full<Bytes>>, Problem> {
    let method = if message.body.is_some() { Method::POST } else { Method::GET };
    let length = message.body.as_ref().map(Vec::len);
    let mut request = Request::builder()
        .method(method)
        .uri(message.path)
        .body(Full::new(Bytes::from(message.body.unwrap_or_default())))
        .map_err(|_| Problem::Unreachable)?;
    let headers = request.headers_mut();
    *headers = message.headers;
    headers.insert(HOST, http::HeaderValue::from_static(message.host));
    headers.insert(ACCEPT_ENCODING, http::HeaderValue::from_static("identity"));
    if let Some(length) = length {
        headers.insert(CONTENT_LENGTH, length.into());
    }
    Ok(request)
}
