/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::realm::CurrentRealm;
use script_bindings::reflector::Reflector;

use crate::dom::bindings::codegen::Bindings::EncryptedMediaBinding::MediaKeysMethods;
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferViewOrArrayBuffer;
use crate::dom::promise::{Promise, RootedPromise};

/// Added for Sanderling: <https://w3c.github.io/encrypted-media/#mediakeys-interface>
///
/// Nobody ever gets one, see [`crate::dom::mediakeysystemaccess`].
#[dom_struct]
pub(crate) struct MediaKeys {
    reflector_: Reflector,
}

impl MediaKeysMethods<crate::DomTypeHolder> for MediaKeys {
    fn SetServerCertificate(
        &self,
        cx: &mut CurrentRealm,
        _: ArrayBufferViewOrArrayBuffer,
    ) -> RootedPromise {
        // This is how a key system says that it has no use for one.
        let promise = Promise::new_in_realm(cx);
        promise.resolve_native(cx, &false);
        promise
    }
}
