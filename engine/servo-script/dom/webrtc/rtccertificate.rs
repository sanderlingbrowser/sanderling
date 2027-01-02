/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dom_struct::dom_struct;
use js::context::JSContext;
use sanderling_calls::Certificate;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::RTCCertificateBinding::{
    RTCCertificateMethods, RTCDtlsFingerprint,
};
use crate::dom::bindings::codegen::UnionTypes::RTCKeygenAlgorithmOrString as Algorithm;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::DomRoot;
use crate::dom::pagecalls::error_of;
use crate::dom::window::Window;

/// As long as in the specification.
const LONGEST_LIFE: Duration = Duration::from_secs(365 * 24 * 3600);

#[dom_struct]
pub(crate) struct RTCCertificate {
    reflector_: Reflector,
    #[no_trace]
    #[ignore_malloc_size_of = "is in sanderling-calls"]
    certificate: Certificate,
}

impl RTCCertificate {
    /// Only for ECDSA with P-256, which every browser takes.
    pub(crate) fn generate(
        cx: &mut JSContext,
        window: &Window,
        algorithm: &Algorithm,
    ) -> Fallible<DomRoot<RTCCertificate>> {
        let (name, curve, expires) = match algorithm {
            Algorithm::String(name) => (name.to_string(), None, None),
            Algorithm::RTCKeygenAlgorithm(algorithm) => (
                algorithm.name.to_string(),
                algorithm.namedCurve.as_ref().map(|curve| curve.to_string()),
                algorithm.expires,
            ),
        };
        if !name.eq_ignore_ascii_case("ECDSA") || curve.as_deref() != Some("P-256") {
            let message = "Only ECDSA with the curve P-256 is possible";
            return Err(Error::NotSupported(Some(message.to_owned())));
        }
        let life = expires.map(|expires| Duration::from_millis(expires).min(LONGEST_LIFE));
        let certificate = Certificate::generate(life).map_err(error_of)?;
        let certificate = RTCCertificate { reflector_: Reflector::new(), certificate };
        Ok(reflect_dom_object(cx, Box::new(certificate), window))
    }

    pub(crate) fn certificate(&self) -> &Certificate {
        &self.certificate
    }

    pub(crate) fn expires(&self) -> SystemTime {
        self.certificate.expires()
    }
}

impl RTCCertificateMethods<crate::DomTypeHolder> for RTCCertificate {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtccertificate-expires>
    fn Expires(&self) -> Finite<f64> {
        let since = self.expires().duration_since(UNIX_EPOCH).unwrap_or_default();
        Finite::wrap(since.as_millis() as f64)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtccertificate-getfingerprints>
    fn GetFingerprints(&self) -> Vec<RTCDtlsFingerprint> {
        // "sha-256 AB:CD:..."
        let fingerprint = self.certificate.fingerprint();
        let (algorithm, value) = fingerprint.split_once(' ').unwrap_or(("sha-256", &fingerprint));
        vec![RTCDtlsFingerprint {
            algorithm: Some(algorithm.into()),
            value: Some(value.to_lowercase().into()),
        }]
    }
}
