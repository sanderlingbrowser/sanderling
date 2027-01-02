/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what pages see of calls. The connections themselves are in `sanderling-calls`, on a
//! thread of their own, and the codecs in `sanderling_media::call`, on others.

pub(crate) mod mediastreamevent;
pub(crate) mod pagecalls;
pub(crate) mod rtccertificate;
pub(crate) mod rtcdatachannel;
pub(crate) mod rtcdatachannelevent;
pub(crate) mod rtcdtlstransport;
pub(crate) mod rtcdtmfsender;
pub(crate) mod rtcdtmftonechangeevent;
pub(crate) mod rtcerror;
pub(crate) mod rtcerrorevent;
pub(crate) mod rtcicecandidate;
pub(crate) mod rtcicecandidatepair;
pub(crate) mod rtcicetransport;
pub(crate) mod rtcpeerconnection;
pub(crate) mod rtcpeerconnectioniceerrorevent;
pub(crate) mod rtcpeerconnectioniceevent;
pub(crate) mod rtcrtpreceiver;
pub(crate) mod rtcrtpsender;
pub(crate) mod rtcrtptransceiver;
pub(crate) mod rtcsctptransport;
pub(crate) mod rtcsessiondescription;
pub(crate) mod rtcstatsreport;
pub(crate) mod rtctrackevent;
pub(crate) mod statistics;
