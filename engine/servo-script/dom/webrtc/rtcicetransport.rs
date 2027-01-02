/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};

use dom_struct::dom_struct;
use js::context::JSContext;
use sanderling_calls::{GatheringState, IceState};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;

use crate::dom::bindings::codegen::Bindings::RTCIceCandidateBinding::RTCIceComponent;
use crate::dom::bindings::codegen::Bindings::RTCIceTransportBinding::{
    RTCIceGathererState, RTCIceParameters, RTCIceRole, RTCIceTransportMethods,
    RTCIceTransportState,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::eventtarget::EventTarget;
use crate::dom::rtcicecandidate::RTCIceCandidate;
use crate::dom::rtcicecandidatepair::RTCIceCandidatePair;
use crate::dom::window::Window;

/// More is not worth to be remembered.
const MOST_CANDIDATES: usize = 200;

#[dom_struct]
pub(crate) struct RTCIceTransport {
    eventtarget: EventTarget,
    state: Cell<RTCIceTransportState>,
    gathering: Cell<RTCIceGathererState>,
    role: Cell<RTCIceRole>,
    local: DomRefCell<Vec<Dom<RTCIceCandidate>>>,
    remote: DomRefCell<Vec<Dom<RTCIceCandidate>>>,
    pair: MutNullableDom<RTCIceCandidatePair>,
    /// Name and password, from the descriptions.
    local_parameters: RefCell<Option<(String, String)>>,
    remote_parameters: RefCell<Option<(String, String)>>,
}

impl RTCIceTransport {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<RTCIceTransport> {
        let transport = Box::new(RTCIceTransport {
            eventtarget: EventTarget::new_inherited(),
            state: Cell::new(RTCIceTransportState::New),
            gathering: Cell::new(RTCIceGathererState::New),
            role: Cell::new(RTCIceRole::Unknown),
            local: Default::default(),
            remote: Default::default(),
            pair: Default::default(),
            local_parameters: Default::default(),
            remote_parameters: Default::default(),
        });
        reflect_dom_object(cx, transport, window)
    }

    /// Whoever makes the first offer controls.
    pub(crate) fn set_role(&self, controls: bool) {
        if self.role.get() == RTCIceRole::Unknown {
            self.role.set(match controls {
                true => RTCIceRole::Controlling,
                false => RTCIceRole::Controlled,
            });
        }
    }

    pub(crate) fn role(&self) -> RTCIceRole {
        self.role.get()
    }

    /// Reads name and password of a description. Candidates of an earlier one do not count.
    pub(crate) fn described(&self, is_local: bool, sdp: &str) {
        let find = |key: &str| {
            let line = sdp.lines().find_map(|line| line.strip_prefix(key))?;
            Some(line.trim().to_owned())
        };
        let new = find("a=ice-ufrag:").zip(find("a=ice-pwd:"));
        let (parameters, candidates) = match is_local {
            true => (&self.local_parameters, &self.local),
            false => (&self.remote_parameters, &self.remote),
        };
        if new.is_some() && *parameters.borrow() != new {
            *parameters.borrow_mut() = new;
            candidates.borrow_mut().clear();
        }
    }

    pub(crate) fn add_candidate(&self, is_local: bool, candidate: &RTCIceCandidate) {
        let candidates = if is_local { &self.local } else { &self.remote };
        let mut candidates = candidates.borrow_mut();
        if candidates.len() < MOST_CANDIDATES {
            candidates.push(Dom::from_ref(candidate));
        }
    }

    pub(crate) fn set_state(&self, cx: &mut JSContext, state: IceState) {
        let state = match state {
            IceState::New => RTCIceTransportState::New,
            IceState::Checking => RTCIceTransportState::Checking,
            IceState::Connected => RTCIceTransportState::Connected,
            IceState::Completed => RTCIceTransportState::Completed,
            IceState::Disconnected => RTCIceTransportState::Disconnected,
            IceState::Failed => RTCIceTransportState::Failed,
            IceState::Closed => RTCIceTransportState::Closed,
        };
        if self.state.replace(state) != state {
            self.upcast::<EventTarget>().fire_event(cx, atom!("statechange"));
        }
    }

    pub(crate) fn set_gathering(&self, cx: &mut JSContext, state: GatheringState) {
        let state = match state {
            GatheringState::New => RTCIceGathererState::New,
            GatheringState::Gathering => RTCIceGathererState::Gathering,
            GatheringState::Complete => RTCIceGathererState::Complete,
        };
        if self.gathering.replace(state) != state {
            self.upcast::<EventTarget>().fire_event(cx, atom!("gatheringstatechange"));
        }
    }

    pub(crate) fn set_pair(&self, cx: &mut JSContext, pair: &RTCIceCandidatePair) {
        self.pair.set(Some(pair));
        self.upcast::<EventTarget>().fire_event(cx, atom!("selectedcandidatepairchange"));
    }

    pub(crate) fn close(&self) {
        self.state.set(RTCIceTransportState::Closed);
        self.pair.set(None);
    }
}

fn rooted(candidates: &DomRefCell<Vec<Dom<RTCIceCandidate>>>) -> Vec<DomRoot<RTCIceCandidate>> {
    candidates.borrow().iter().map(|candidate| DomRoot::from_ref(&**candidate)).collect()
}

fn parameters(known: &RefCell<Option<(String, String)>>) -> Option<RTCIceParameters> {
    known.borrow().as_ref().map(|(name, password)| RTCIceParameters {
        usernameFragment: Some(name.as_str().into()),
        password: Some(password.as_str().into()),
    })
}

impl RTCIceTransportMethods<crate::DomTypeHolder> for RTCIceTransport {
    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-role>
    fn Role(&self) -> RTCIceRole {
        self.role.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-component>
    fn Component(&self) -> RTCIceComponent {
        RTCIceComponent::Rtp
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-state>
    fn State(&self) -> RTCIceTransportState {
        self.state.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-gatheringstate>
    fn GatheringState(&self) -> RTCIceGathererState {
        self.gathering.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-getlocalcandidates>
    fn GetLocalCandidates(&self) -> Vec<DomRoot<RTCIceCandidate>> {
        rooted(&self.local)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-getremotecandidates>
    fn GetRemoteCandidates(&self) -> Vec<DomRoot<RTCIceCandidate>> {
        rooted(&self.remote)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-getselectedcandidatepair>
    fn GetSelectedCandidatePair(&self) -> Option<DomRoot<RTCIceCandidatePair>> {
        self.pair.get()
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-getlocalparameters>
    fn GetLocalParameters(&self) -> Option<RTCIceParameters> {
        parameters(&self.local_parameters)
    }

    /// <https://w3c.github.io/webrtc-pc/#dom-rtcicetransport-getremoteparameters>
    fn GetRemoteParameters(&self) -> Option<RTCIceParameters> {
        parameters(&self.remote_parameters)
    }

    event_handler!(statechange, GetOnstatechange, SetOnstatechange);
    event_handler!(gatheringstatechange, GetOngatheringstatechange, SetOngatheringstatechange);
    event_handler!(
        selectedcandidatepairchange,
        GetOnselectedcandidatepairchange,
        SetOnselectedcandidatepairchange
    );
}
