//! The way to the large online model that people can use with a key of their own. What may be sent
//! is for `sanderling_large_model` to say, and how is for `net::own_client`: from the browser's own
//! process, past extensions, pages and the process that reads what servers send.

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue};
use net::own_client::{self, Exchange, Message, Part, Problem};
use sanderling_large_model as model;
use url::Url;
use zeroize::Zeroizing;

use crate::proxy::Proxies;

pub struct Online(pub Proxies);

/// Ends the connection when it is dropped.
struct Connection {
    _exchange: Exchange,
}

impl model::Wire for Online {
    fn send(
        &self,
        request: model::Request,
        mut on_part: Box<dyn FnMut(model::Part) + Send>,
    ) -> Box<dyn Send> {
        let proxies = self.0.clone();
        let address = format!("https://{}{}", request.host, request.path);
        let routes = async move {
            let url = Url::parse(&address).map_err(|_| Problem::Unreachable)?;
            proxies.own_routes(url).await
        };
        let message = Message {
            host: request.host,
            path: request.path,
            headers: headers(&request.headers),
            body: request.body,
        };
        let on_part = move |part| {
            on_part(match part {
                Part::Status(status) => model::Part::Status(status),
                Part::Bytes(bytes) => model::Part::Bytes(bytes.to_vec()),
                Part::End(result) => model::Part::End(result.map_err(|problem| match problem {
                    Problem::Unreachable => model::WireProblem::Unreachable,
                    Problem::Unsafe => model::WireProblem::Unsafe,
                    Problem::Broken => model::WireProblem::Broken,
                })),
            });
        };
        Box::new(Connection {
            _exchange: own_client::send(message, routes, on_part),
        })
    }
}

fn headers(all: &[model::Header]) -> HeaderMap {
    let one = |header: &model::Header| {
        // All of them are plain text: the key has been looked at, and the others are ours.
        // This one is wiped as well once the request is gone.
        let value = Zeroizing::new(header.value.as_bytes().to_vec());
        let mut value = HeaderValue::from_maybe_shared(Bytes::from_owner(value)).ok()?;
        value.set_sensitive(header.is_secret);
        Some((HeaderName::from_static(header.name), value))
    };
    all.iter().filter_map(one).collect()
}
