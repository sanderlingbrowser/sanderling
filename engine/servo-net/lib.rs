/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![deny(unsafe_code)]

pub mod apart;
pub mod async_runtime;
/// Added for Sanderling.
pub mod calls;
pub mod connector;
pub mod cookie_access;
pub mod cookie;
pub mod cookie_storage;
mod decoder;
mod devtools;
mod disk_cache;
pub mod download;
pub mod embedder;
pub mod filemanager_thread;
mod hosts;
pub mod hsts;
pub mod http_cache;
pub mod http_loader;
pub mod image_cache;
mod inline_svg;
pub mod inspector;
mod kept_back;
pub mod link_guesses;
pub mod local_directory_listing;
mod outside_links;
mod page_order;
pub mod own_client;
pub mod preconnect;
pub mod prepared;
pub mod protocols;
pub mod proxy;
pub mod request_filter;
pub mod request_interceptor;
pub mod resource_thread;
pub mod saved_cookies;
pub(crate) mod service_workers;
pub mod subresource_integrity;
pub mod written_pages;
#[cfg(feature = "test-util")]
pub mod test_util;
mod websocket_loader;
mod zstd;

/// An implementation of the [Fetch specification](https://fetch.spec.whatwg.org/)
pub mod fetch {
    pub mod cors_cache;
    pub mod fetch_params;
    pub mod headers;
    pub mod methods;
}

/// A module for re-exports of items used in unit tests.
pub mod test {
    pub use crate::decoder::{BodyStreamError, DECODER_BUFFER_SIZE, map_decode_error};
    pub use crate::hosts::parse_hostsfile;
    pub use crate::http_loader::HttpState;
    pub use crate::zstd::ZstdDecoder;
}
