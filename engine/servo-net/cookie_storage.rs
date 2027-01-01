/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Implementation of cookie storage as specified in
//! <http://tools.ietf.org/html/rfc6265>

use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::IpAddr;
use std::time::SystemTime;

use cookie::Cookie;
use hyper_serde::Serde;
use itertools::Itertools;
use log::warn;
use malloc_size_of_derive::MallocSizeOf;
use net_traits::cookie_context::{CookieContext, CookiePartition, FramePlace};
use net_traits::pub_domains::reg_suffix;
use net_traits::sites::Sites;
use net_traits::{
    CookieAsyncResponse, CookieChange, CookieChangeType, CookieData, CookieSource, SiteDescriptor,
};
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize};
use servo_base::generic_channel::GenericCallback;
use servo_base::id::CookieStoreId;
use servo_url::ServoUrl;

use crate::cookie::{ServoCookie, is_secure};
use crate::cookie_access::{self, Cause};

#[derive(Clone, Debug, Deserialize, Serialize, MallocSizeOf)]
pub struct CookieStorage {
    version: u32,
    #[serde(deserialize_with = "readable_cookies")]
    cookies_map: HashMap<String, Vec<ServoCookie>>,
    max_per_host: usize,
    #[serde(skip)]
    listeners: HashMap<CookieStoreId, Listener>,
    /// Sanderling: whether `cookie_access` tells the embedder about changes.
    #[serde(skip)]
    is_watched: bool,
    /// Sanderling: grows with every change, so that `saved_cookies` knows when to write them.
    #[serde(skip)]
    changes: u64,
}

#[derive(Clone, Debug, MallocSizeOf)]
struct Listener {
    url: ServoUrl,
    place: FramePlace,
    callback: GenericCallback<CookieAsyncResponse>,
}

/// Sanderling: leaves out what it cannot read, directly via serde Visitors without buffering
/// every cookie through `#[serde(untagged)]`'s intermediate `Content` AST.
fn readable_cookies<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<String, Vec<ServoCookie>>, D::Error> {
    use std::fmt;
    use std::time::Duration;

    use net_traits::cookie_text::parse_cookie;
    use serde::de::{MapAccess, SeqAccess, Visitor};

    fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }

    fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(())
    }

    struct MaybeBool(Option<bool>);
    impl<'de> Deserialize<'de> for MaybeBool {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeBool;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a bool or ignored value")
                }
                fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
                    Ok(MaybeBool(Some(v)))
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(MaybeBool(None))
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(MaybeBool(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeBool(None))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(MaybeBool(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeBool(None))
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeBool(None))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeBool(None))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeBool(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeBool(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(MaybeBool(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    drain_map(map)?;
                    Ok(MaybeBool(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    struct MaybeU64(Option<u64>);
    impl<'de> Deserialize<'de> for MaybeU64 {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeU64;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a u64 or ignored value")
                }
                fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                    Ok(MaybeU64(Some(v)))
                }
                fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                    Ok(MaybeU64(u64::try_from(v).ok()))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybeU64(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeU64(None))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(MaybeU64(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeU64(None))
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeU64(None))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeU64(None))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeU64(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeU64(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(MaybeU64(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    drain_map(map)?;
                    Ok(MaybeU64(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    struct MaybeU32(Option<u32>);
    impl<'de> Deserialize<'de> for MaybeU32 {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeU32;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a u32 or ignored value")
                }
                fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                    Ok(MaybeU32(u32::try_from(v).ok()))
                }
                fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                    Ok(MaybeU32(u32::try_from(v).ok()))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybeU32(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeU32(None))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(MaybeU32(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeU32(None))
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeU32(None))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeU32(None))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeU32(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeU32(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(MaybeU32(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    drain_map(map)?;
                    Ok(MaybeU32(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    struct MaybeString(Option<String>);
    impl<'de> Deserialize<'de> for MaybeString {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeString;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a string or ignored value")
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(MaybeString(Some(v.to_owned())))
                }
                fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                    Ok(MaybeString(Some(v)))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybeString(None))
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(MaybeString(None))
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(MaybeString(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeString(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeString(None))
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeString(None))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeString(None))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeString(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeString(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(MaybeString(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    drain_map(map)?;
                    Ok(MaybeString(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    struct MaybeCookieValue(Option<Cookie<'static>>);
    impl<'de> Deserialize<'de> for MaybeCookieValue {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeCookieValue;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a cookie string or ignored value")
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(MaybeCookieValue(parse_cookie(v)))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybeCookieValue(None))
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(MaybeCookieValue(None))
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(MaybeCookieValue(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeCookieValue(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeCookieValue(None))
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeCookieValue(None))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeCookieValue(None))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeCookieValue(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeCookieValue(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(MaybeCookieValue(None))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    drain_map(map)?;
                    Ok(MaybeCookieValue(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    enum TimeField {
        Secs,
        Nanos,
        Unknown,
    }
    impl<'de> Deserialize<'de> for TimeField {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = TimeField;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("`secs_since_epoch` or `nanos_since_epoch`")
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(match v {
                        "secs_since_epoch" => TimeField::Secs,
                        "nanos_since_epoch" => TimeField::Nanos,
                        _ => TimeField::Unknown,
                    })
                }
                fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                    Ok(match v {
                        b"secs_since_epoch" => TimeField::Secs,
                        b"nanos_since_epoch" => TimeField::Nanos,
                        _ => TimeField::Unknown,
                    })
                }
            }
            deserializer.deserialize_identifier(V)
        }
    }

    fn parse_system_time_map<'de, A: MapAccess<'de>>(
        mut map: A,
    ) -> Result<Option<SystemTime>, A::Error> {
        let mut secs: Option<u64> = None;
        let mut nanos: Option<u32> = None;
        let mut valid = true;
        while let Some(field) = map.next_key::<TimeField>()? {
            match field {
                TimeField::Secs => {
                    let val = map.next_value::<MaybeU64>()?.0;
                    if secs.is_some() || val.is_none() {
                        valid = false;
                    } else {
                        secs = val;
                    }
                },
                TimeField::Nanos => {
                    let val = map.next_value::<MaybeU32>()?.0;
                    if nanos.is_some() || val.is_none() {
                        valid = false;
                    } else {
                        nanos = val;
                    }
                },
                TimeField::Unknown => {
                    let _ = map.next_value::<IgnoredAny>()?;
                    valid = false;
                },
            }
        }
        if !valid {
            return Ok(None);
        }
        let (Some(secs), Some(nanos)) = (secs, nanos) else {
            return Ok(None);
        };
        if secs.checked_add((nanos / 1_000_000_000) as u64).is_none() {
            return Ok(None);
        }
        Ok(SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, nanos)))
    }

    fn parse_system_time_seq<'de, A: SeqAccess<'de>>(
        mut seq: A,
    ) -> Result<Option<SystemTime>, A::Error> {
        let secs = match seq.next_element::<MaybeU64>()? {
            Some(v) => v.0,
            None => return Ok(None),
        };
        let nanos = match seq.next_element::<MaybeU32>()? {
            Some(v) => v.0,
            None => return Ok(None),
        };
        let mut extra = false;
        while seq.next_element::<IgnoredAny>()?.is_some() {
            extra = true;
        }
        if extra {
            return Ok(None);
        }
        let (Some(secs), Some(nanos)) = (secs, nanos) else {
            return Ok(None);
        };
        if secs.checked_add((nanos / 1_000_000_000) as u64).is_none() {
            return Ok(None);
        }
        Ok(SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, nanos)))
    }

    struct MaybeSystemTime(Option<SystemTime>);
    impl<'de> Deserialize<'de> for MaybeSystemTime {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeSystemTime;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a SystemTime or ignored value")
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    Ok(MaybeSystemTime(parse_system_time_map(map)?))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    Ok(MaybeSystemTime(parse_system_time_seq(seq)?))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybeSystemTime(None))
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(MaybeSystemTime(None))
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(MaybeSystemTime(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeSystemTime(None))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(MaybeSystemTime(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeSystemTime(None))
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeSystemTime(None))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeSystemTime(None))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeSystemTime(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeSystemTime(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    /// `None` = invalid type; `Some(None)` = `null`; `Some(Some(t))` = valid `SystemTime`.
    struct MaybeOptSystemTime(Option<Option<SystemTime>>);
    impl<'de> Deserialize<'de> for MaybeOptSystemTime {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeOptSystemTime;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("an optional SystemTime or ignored value")
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeOptSystemTime(Some(None)))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeOptSystemTime(Some(None)))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    Ok(MaybeOptSystemTime(MaybeSystemTime::deserialize(d)?.0.map(Some)))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    Ok(MaybeOptSystemTime(parse_system_time_map(map)?.map(Some)))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    Ok(MaybeOptSystemTime(parse_system_time_seq(seq)?.map(Some)))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybeOptSystemTime(None))
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(MaybeOptSystemTime(None))
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(MaybeOptSystemTime(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeOptSystemTime(None))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(MaybeOptSystemTime(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeOptSystemTime(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeOptSystemTime(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    enum PartitionField {
        TopLevelSite,
        HasCrossSiteAncestor,
        Ignore,
    }
    impl<'de> Deserialize<'de> for PartitionField {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = PartitionField;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("CookiePartition field name")
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(match v {
                        "top_level_site" => PartitionField::TopLevelSite,
                        "has_cross_site_ancestor" => PartitionField::HasCrossSiteAncestor,
                        _ => PartitionField::Ignore,
                    })
                }
                fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                    Ok(match v {
                        b"top_level_site" => PartitionField::TopLevelSite,
                        b"has_cross_site_ancestor" => PartitionField::HasCrossSiteAncestor,
                        _ => PartitionField::Ignore,
                    })
                }
            }
            deserializer.deserialize_identifier(V)
        }
    }

    fn parse_partition_map<'de, A: MapAccess<'de>>(
        mut map: A,
    ) -> Result<Option<CookiePartition>, A::Error> {
        let mut top_level_site: Option<String> = None;
        let mut has_cross_site_ancestor: Option<bool> = None;
        let mut valid = true;
        while let Some(field) = map.next_key::<PartitionField>()? {
            match field {
                PartitionField::TopLevelSite => {
                    let val = map.next_value::<MaybeString>()?.0;
                    if top_level_site.is_some() || val.is_none() {
                        valid = false;
                    } else {
                        top_level_site = val;
                    }
                },
                PartitionField::HasCrossSiteAncestor => {
                    let val = map.next_value::<MaybeBool>()?.0;
                    if has_cross_site_ancestor.is_some() || val.is_none() {
                        valid = false;
                    } else {
                        has_cross_site_ancestor = val;
                    }
                },
                PartitionField::Ignore => {
                    let _ = map.next_value::<IgnoredAny>()?;
                },
            }
        }
        if !valid {
            return Ok(None);
        }
        Ok(match (top_level_site, has_cross_site_ancestor) {
            (Some(top_level_site), Some(has_cross_site_ancestor)) => Some(CookiePartition {
                top_level_site,
                has_cross_site_ancestor,
            }),
            _ => None,
        })
    }

    struct MaybePartition(Option<CookiePartition>);
    impl<'de> Deserialize<'de> for MaybePartition {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybePartition;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a CookiePartition or ignored value")
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    Ok(MaybePartition(parse_partition_map(map)?))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(MaybePartition(None))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybePartition(None))
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(MaybePartition(None))
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(MaybePartition(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybePartition(None))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(MaybePartition(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybePartition(None))
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybePartition(None))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybePartition(None))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybePartition(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybePartition(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    /// `None` = invalid type; `Some(None)` = `null`; `Some(Some(p))` = valid `CookiePartition`.
    struct MaybeOptPartition(Option<Option<CookiePartition>>);
    impl<'de> Deserialize<'de> for MaybeOptPartition {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeOptPartition;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("an optional CookiePartition or ignored value")
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeOptPartition(Some(None)))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeOptPartition(Some(None)))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    Ok(MaybeOptPartition(MaybePartition::deserialize(d)?.0.map(Some)))
                }
                fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                    Ok(MaybeOptPartition(parse_partition_map(map)?.map(Some)))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(MaybeOptPartition(None))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybeOptPartition(None))
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(MaybeOptPartition(None))
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(MaybeOptPartition(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeOptPartition(None))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(MaybeOptPartition(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeOptPartition(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeOptPartition(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    enum CookieField {
        Cookie,
        HostOnly,
        Persistent,
        CreationTime,
        LastAccess,
        ExpiryTime,
        Partition,
        Ignore,
    }
    impl<'de> Deserialize<'de> for CookieField {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = CookieField;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("ServoCookie field name")
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                    Ok(match v {
                        "cookie" => CookieField::Cookie,
                        "host_only" => CookieField::HostOnly,
                        "persistent" => CookieField::Persistent,
                        "creation_time" => CookieField::CreationTime,
                        "last_access" => CookieField::LastAccess,
                        "expiry_time" => CookieField::ExpiryTime,
                        "partition" => CookieField::Partition,
                        _ => CookieField::Ignore,
                    })
                }
                fn visit_bytes<E: serde::de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                    Ok(match v {
                        b"cookie" => CookieField::Cookie,
                        b"host_only" => CookieField::HostOnly,
                        b"persistent" => CookieField::Persistent,
                        b"creation_time" => CookieField::CreationTime,
                        b"last_access" => CookieField::LastAccess,
                        b"expiry_time" => CookieField::ExpiryTime,
                        b"partition" => CookieField::Partition,
                        _ => CookieField::Ignore,
                    })
                }
            }
            deserializer.deserialize_identifier(V)
        }
    }

    struct MaybeServoCookie(Option<ServoCookie>);
    impl<'de> Deserialize<'de> for MaybeServoCookie {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = MaybeServoCookie;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a ServoCookie object or unreadable entry")
                }
                fn visit_map<A: MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut cookie: Option<Cookie<'static>> = None;
                    let mut host_only: Option<bool> = None;
                    let mut persistent: Option<bool> = None;
                    let mut creation_time: Option<SystemTime> = None;
                    let mut last_access: Option<SystemTime> = None;
                    let mut expiry_time: Option<Option<SystemTime>> = None;
                    let mut partition: Option<Option<CookiePartition>> = None;
                    let mut valid = true;

                    while let Some(field) = map.next_key::<CookieField>()? {
                        match field {
                            CookieField::Cookie => {
                                let val = map.next_value::<MaybeCookieValue>()?.0;
                                if cookie.is_some() || val.is_none() {
                                    valid = false;
                                } else {
                                    cookie = val;
                                }
                            },
                            CookieField::HostOnly => {
                                let val = map.next_value::<MaybeBool>()?.0;
                                if host_only.is_some() || val.is_none() {
                                    valid = false;
                                } else {
                                    host_only = val;
                                }
                            },
                            CookieField::Persistent => {
                                let val = map.next_value::<MaybeBool>()?.0;
                                if persistent.is_some() || val.is_none() {
                                    valid = false;
                                } else {
                                    persistent = val;
                                }
                            },
                            CookieField::CreationTime => {
                                let val = map.next_value::<MaybeSystemTime>()?.0;
                                if creation_time.is_some() || val.is_none() {
                                    valid = false;
                                } else {
                                    creation_time = val;
                                }
                            },
                            CookieField::LastAccess => {
                                let val = map.next_value::<MaybeSystemTime>()?.0;
                                if last_access.is_some() || val.is_none() {
                                    valid = false;
                                } else {
                                    last_access = val;
                                }
                            },
                            CookieField::ExpiryTime => {
                                let val = map.next_value::<MaybeOptSystemTime>()?.0;
                                if expiry_time.is_some() || val.is_none() {
                                    valid = false;
                                } else {
                                    expiry_time = val;
                                }
                            },
                            CookieField::Partition => {
                                let val = map.next_value::<MaybeOptPartition>()?.0;
                                if partition.is_some() || val.is_none() {
                                    valid = false;
                                } else {
                                    partition = val;
                                }
                            },
                            CookieField::Ignore => {
                                let _ = map.next_value::<IgnoredAny>()?;
                            },
                        }
                    }

                    if !valid {
                        return Ok(MaybeServoCookie(None));
                    }
                    Ok(MaybeServoCookie(
                        match (cookie, host_only, persistent, creation_time, last_access) {
                            (
                                Some(cookie),
                                Some(host_only),
                                Some(persistent),
                                Some(creation_time),
                                Some(last_access),
                            ) => Some(ServoCookie {
                                cookie,
                                host_only,
                                persistent,
                                creation_time,
                                last_access,
                                expiry_time: expiry_time.flatten(),
                                partition: partition.flatten(),
                            }),
                            _ => None,
                        },
                    ))
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                    Ok(MaybeServoCookie(None))
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                    Ok(MaybeServoCookie(None))
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                    Ok(MaybeServoCookie(None))
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                    Ok(MaybeServoCookie(None))
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                    Ok(MaybeServoCookie(None))
                }
                fn visit_bytes<E: serde::de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                    Ok(MaybeServoCookie(None))
                }
                fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeServoCookie(None))
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                    Ok(MaybeServoCookie(None))
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeServoCookie(None))
                }
                fn visit_newtype_struct<D: Deserializer<'de>>(
                    self,
                    d: D,
                ) -> Result<Self::Value, D::Error> {
                    IgnoredAny::deserialize(d)?;
                    Ok(MaybeServoCookie(None))
                }
                fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                    drain_seq(seq)?;
                    Ok(MaybeServoCookie(None))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    struct CookieList(Vec<ServoCookie>);
    impl<'de> Deserialize<'de> for CookieList {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = CookieList;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("a sequence of cookies")
                }
                fn visit_seq<A: SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut cookies = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                    while let Some(MaybeServoCookie(cookie)) = seq.next_element()? {
                        if let Some(cookie) = cookie {
                            cookies.push(cookie);
                        }
                    }
                    Ok(CookieList(cookies))
                }
            }
            deserializer.deserialize_seq(V)
        }
    }

    struct CookiesMapVisitor;
    impl<'de> Visitor<'de> for CookiesMapVisitor {
        type Value = HashMap<String, Vec<ServoCookie>>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a map of sites to cookie lists")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut result = HashMap::with_capacity(map.size_hint().unwrap_or(0));
            while let Some((site, CookieList(cookies))) = map.next_entry::<String, CookieList>()? {
                result.insert(site, cookies);
            }
            Ok(result)
        }
    }

    deserializer.deserialize_map(CookiesMapVisitor)
}

struct ServoCookieChange {
    cookie: ServoCookie,
    type_: CookieChangeType,
}

impl ServoCookieChange {
    /// Whether it is gone, and why.
    fn cause(&self) -> (bool, Cause) {
        let cause = match (&self.type_, self.cookie.expiry_time) {
            (CookieChangeType::Changed, _) => return (false, Cause::Explicit),
            (_, Some(time)) if time == SystemTime::UNIX_EPOCH => Cause::Explicit,
            (_, Some(time)) if time <= SystemTime::now() => Cause::Expired,
            _ => Cause::Evicted,
        };
        (true, cause)
    }
}

#[derive(Debug)]
pub enum RemoveCookieError {
    Overlapping,
    NonHTTP,
}

impl CookieStorage {
    pub fn new(max_cookies: usize) -> CookieStorage {
        CookieStorage {
            version: 1,
            cookies_map: HashMap::new(),
            max_per_host: max_cookies,
            listeners: HashMap::new(),
            is_watched: false,
            changes: 0,
        }
    }

    pub(crate) fn watched(mut self) -> Self {
        self.is_watched = true;
        self
    }

    pub(crate) fn changes(&self) -> u64 {
        self.changes
    }

    /// In the order of requests, for all sites. As in Chromium, not those that are only for frames
    /// in the tabs of some site.
    pub(crate) fn all_sorted(&self) -> Vec<&ServoCookie> {
        let cookies = self.cookies_map.values().flatten();
        let mut cookies: Vec<_> = cookies.filter(|cookie| cookie.partition.is_none()).collect();
        cookies.sort_by(|a, b| Self::cookie_comparator(a, b));
        cookies
    }

    /// What a request to this address would have.
    pub(crate) fn stored_for_url(&self, url: &ServoUrl) -> Vec<&ServoCookie> {
        let domain = reg_host(url.host_str().unwrap_or(""));
        let mut cookies: Vec<_> = self
            .cookies_map
            .get(&domain)
            .into_iter()
            .flatten()
            .filter(|cookie| {
                cookie.partition.is_none() && cookie.appropriate_for_url(url, CookieSource::HTTP)
            })
            .collect();
        cookies.sort_by(|a, b| Self::cookie_comparator(a, b));
        cookies
    }

    /// Returns whether there was one.
    pub(crate) fn remove_for_url(&mut self, url: &ServoUrl, name: &str) -> bool {
        let domain = reg_host(url.host_str().unwrap_or(""));
        let Some(cookies) = self.cookies_map.get_mut(&domain) else {
            return false;
        };
        let changes: Vec<_> = cookies
            .extract_if(.., |cookie| {
                cookie.cookie.name() == name &&
                    cookie.partition.is_none() &&
                    cookie.appropriate_for_url(url, CookieSource::HTTP)
            })
            .map(|mut cookie| {
                cookie.set_expiry_time_in_past();
                ServoCookieChange {
                    cookie,
                    type_: CookieChangeType::Deleted,
                }
            })
            .collect();
        self.changes += changes.len() as u64;
        self.process_cookie_changes(&changes);
        !changes.is_empty()
    }

    pub fn add_listener(
        &mut self,
        store_id: CookieStoreId,
        url: ServoUrl,
        place: FramePlace,
        callback: GenericCallback<CookieAsyncResponse>,
    ) {
        let listener = Listener {
            url,
            place,
            callback,
        };
        self.listeners.insert(store_id, listener);
    }

    pub fn remove_listener(&mut self, store_id: CookieStoreId) {
        self.listeners.remove(&store_id);
    }

    pub fn send_response(&self, store_id: CookieStoreId, data: CookieData) {
        let Some(Listener { callback, .. }) = self.listeners.get(&store_id) else {
            warn!("Async cookie request made for store id that is non-existent {store_id:?}");
            return;
        };
        if callback.send(CookieAsyncResponse { data }).is_err() {
            warn!("Unable to send cookie response to script thread");
        }
    }

    /// <https://cookiestore.spec.whatwg.org/#process-cookie-changes>
    fn process_cookie_changes(&self, changes: &[ServoCookieChange]) {
        if self.is_watched {
            for change in changes {
                if change.cookie.partition.is_some() {
                    continue;
                }
                let (is_removed, cause) = change.cause();
                cookie_access::tell(&change.cookie, is_removed, cause);
            }
        }
        self.tell_pages(changes);
    }

    fn tell_pages(&self, changes: &[ServoCookieChange]) {
        // 1. For every Window window, run the following steps:
        for listener in self.listeners.values() {
            let Listener {
                url,
                place,
                callback,
            } = listener;
            // 1.1. Let url be window’s relevant settings object’s creation URL.
            // 1.2. Let changes be the observable changes for url.
            let context = CookieContext::for_place(place, url);
            let changes = observable_changes(url, &context, changes);

            // 1.3. If changes is empty, then continue.
            if changes.is_empty() {
                continue;
            }

            // 1.4. Queue a global task on the DOM manipulation task source given window to fire a
            // change event named "change" with changes at window’s CookieStore.
            //
            // This is implemented in CookieListener::handle.
            if callback
                .send(CookieAsyncResponse {
                    data: CookieData::Change(changes),
                })
                .is_err()
            {
                warn!("Unable to send cookie change to script thread");
            }
        }

        // TODO: 2. For every service worker registration registration, fire a functional event
        // named "cookiechange" for the changes matching its cookie change subscription list.
    }

    // http://tools.ietf.org/html/rfc6265#section-5.3
    pub fn remove(
        &mut self,
        cookie: &ServoCookie,
        url: &ServoUrl,
        source: CookieSource,
    ) -> Result<Option<ServoCookie>, RemoveCookieError> {
        let domain = reg_host(cookie.cookie.domain().as_ref().unwrap_or(&""));
        let cookies = self.cookies_map.entry(domain).or_default();

        // https://www.ietf.org/id/draft-ietf-httpbis-cookie-alone-01.txt Step 2
        if !cookie.cookie.secure().unwrap_or(false) && !is_secure(url) {
            let new_domain = cookie.cookie.domain().as_ref().unwrap().to_owned();
            let new_path = cookie.cookie.path().as_ref().unwrap().to_owned();

            let any_overlapping = cookies.iter().any(|c| {
                let existing_domain = c.cookie.domain().as_ref().unwrap().to_owned();
                let existing_path = c.cookie.path().as_ref().unwrap().to_owned();

                c.cookie.name() == cookie.cookie.name() &&
                    c.cookie.secure().unwrap_or(false) &&
                    (ServoCookie::domain_match(new_domain, existing_domain) ||
                        ServoCookie::domain_match(existing_domain, new_domain)) &&
                    ServoCookie::path_match(new_path, existing_path)
            });

            if any_overlapping {
                return Err(RemoveCookieError::Overlapping);
            }
        }

        // Step 11.1
        let position = cookies.iter().position(|c| {
            c.cookie.domain() == cookie.cookie.domain() &&
                c.cookie.path() == cookie.cookie.path() &&
                c.cookie.name() == cookie.cookie.name() &&
                c.partition == cookie.partition
        });

        if let Some(ind) = position {
            // Step 11.4
            let c = cookies.remove(ind);

            // http://tools.ietf.org/html/rfc6265#section-5.3 step 11.2
            if c.cookie.http_only().unwrap_or(false) && source == CookieSource::NonHTTP {
                // Undo the removal.
                cookies.push(c);
                Err(RemoveCookieError::NonHTTP)
            } else {
                Ok(Some(c))
            }
        } else {
            Ok(None)
        }
    }

    pub fn delete_cookies_for_sites(&mut self, sites: &Vec<String>) {
        self.changes += 1;
        // Note: We assume the number of sites is smaller than the number of
        // entries in the cookies map. If this assumption stops holding in
        // practice, this implementation can be revised to use `retain`
        // together with a temporary `HashSet` of sites.
        for site in sites {
            // TODO: We currently mark cookies as expired instead of removing
            // them immediately (same behavior as in the functions below).
            // This is safe because higher-level cookie accessors always call
            // `remove_expired_cookies_for_url` / `remove_all_expired_cookies`.
            // Consider whether we should instead delete the entries directly.
            if let Some(cookies) = self.cookies_map.get_mut(site) {
                for cookie in cookies.iter_mut() {
                    cookie.set_expiry_time_in_past();
                }
            }
        }
    }

    /// Sanderling: see [`net_traits::ResourceThreads::forget`].
    pub(crate) fn forget(&mut self, sites: &Sites) {
        self.changes += 1;
        for (site, cookies) in &mut self.cookies_map {
            let is_meant = match sites {
                Sites::All => true,
                Sites::Named(names) => names.contains(site),
                // They have none of their own.
                Sites::Extension(_) => false,
                // Origins is for per-origin storage clearing; cookies are domain-wide and
                // forgotten only through Named, never this variant.
                Sites::Origins(_) => false,
            };
            for cookie in cookies {
                let partition = cookie.partition.as_ref();
                if is_meant
                    || partition.is_some_and(|partition| sites.contain(&partition.top_level_site))
                {
                    cookie.set_expiry_time_in_past();
                }
            }
        }
        // This tells the pages and extensions that watch them.
        self.remove_all_expired_cookies();
    }

    pub fn clear_session_cookies(&mut self) {
        self.changes += 1;
        self.cookies_map
            .values_mut()
            .flat_map(|cookies| cookies.iter_mut())
            .filter(|cookie| !cookie.persistent)
            .for_each(|cookie| cookie.set_expiry_time_in_past());
    }

    pub fn clear_storage(&mut self, url: Option<&ServoUrl>) {
        self.changes += 1;
        if let Some(url) = url {
            let domain = reg_host(url.host_str().unwrap_or(""));
            if let Some(cookies) = self.cookies_map.get_mut(&domain) {
                for cookie in cookies.iter_mut() {
                    cookie.set_expiry_time_in_past();
                }
            }
        } else {
            self.cookies_map.clear();
        }
    }

    pub fn delete_cookie_with_name(&mut self, url: &ServoUrl, name: String) {
        self.changes += 1;
        let domain = reg_host(url.host_str().unwrap_or(""));
        if let Some(cookies) = self.cookies_map.get_mut(&domain) {
            for cookie in cookies.iter_mut() {
                if cookie.cookie.name() == name {
                    cookie.set_expiry_time_in_past();
                }
            }
        }
    }

    // http://tools.ietf.org/html/rfc6265#section-5.3
    pub fn push(&mut self, mut cookie: ServoCookie, url: &ServoUrl, source: CookieSource) {
        // https://www.ietf.org/id/draft-ietf-httpbis-cookie-alone-01.txt Step 1
        if cookie.cookie.secure().unwrap_or(false) && !is_secure(url) {
            return;
        }

        let Ok(old_cookie) = self.remove(&cookie, url, source) else {
            // This new cookie is not allowed to overwrite an existing one.
            return;
        };

        // Step 11
        if let Some(old_cookie) = &old_cookie {
            // Step 11.3
            // Changed for Sanderling, as in Chromium: only if it still says the same. Otherwise a
            // new sign-in would look old. See `ServoCookie::is_for`.
            if old_cookie.cookie.value() == cookie.cookie.value() {
                cookie.creation_time = old_cookie.creation_time;
            }
        }

        // An already-expired cookie is never stored. Setting one is how cookies are deleted, and the
        // existing cookie (if any) has already been removed above.
        if is_cookie_expired(&cookie) {
            // https://cookiestore.spec.whatwg.org/#cookie-change
            // > A newly-created cookie which is immediately evicted is considered deleted.
            // NOTE: We do not process a change if the immediately evicted cookie does not overwrite
            // an existing cookie, as that cookie would not be observable by the browser. This
            // mirrors the behaviour of other browsers and WPT expectations.
            if let Some(old_cookie) = &old_cookie {
                self.changes += 1;
                if self.is_watched && old_cookie.partition.is_none() {
                    cookie_access::tell(old_cookie, true, Cause::ExpiredOverwrite);
                }
                self.tell_pages(&[ServoCookieChange {
                    cookie,
                    type_: CookieChangeType::Deleted,
                }]);
            }
            return;
        }

        // Step 12
        let mut changes = vec![];
        let domain = reg_host(cookie.cookie.domain().as_ref().unwrap_or(&""));
        let cookies = self.cookies_map.entry(domain).or_default();

        // Changed for Sanderling: the limit counts for each partition. Otherwise what a site puts into
        // the frames of many others would end the sign-in at the site itself.
        let in_partition = |cookies: &[ServoCookie]| {
            let is_in = |other: &&ServoCookie| other.partition == cookie.partition;
            cookies.iter().filter(is_in).count()
        };
        if in_partition(cookies) >= self.max_per_host {
            changes.extend(evict_expired_cookies(cookies));

            // https://www.ietf.org/id/draft-ietf-httpbis-cookie-alone-01.txt
            if in_partition(cookies) >= self.max_per_host {
                let Some(evicted) =
                    evict_one_cookie(&cookie, cookies)
                else {
                    return;
                };

                // https://cookiestore.spec.whatwg.org/#cookie-change
                // > A cookie which is otherwise evicted or removed is considered deleted
                changes.push(ServoCookieChange {
                    cookie: evicted,
                    type_: CookieChangeType::Deleted,
                });
            }
        }

        // https://cookiestore.spec.whatwg.org/#cookie-change
        // > A newly-created cookie which is not immediately evicted is considered changed.
        // NOTE: We do not process a change if the new cookie is identical to the existing one, as
        // that cookie would not be observable by the browser. This mirrors the behaviour of other
        // browsers and WPT expectations.
        let replaced = old_cookie;
        let is_identical = replaced.as_ref().is_some_and(|old_cookie| {
            old_cookie.cookie == cookie.cookie &&
                old_cookie.cookie.same_site() == cookie.cookie.same_site() &&
                old_cookie.expiry_time == cookie.expiry_time
        });
        if !is_identical {
            self.changes += 1;
            if self.is_watched &&
                let Some(old_cookie) = &replaced &&
                old_cookie.partition.is_none()
            {
                cookie_access::tell(old_cookie, true, Cause::Overwrite);
            }
            changes.push(ServoCookieChange {
                cookie: cookie.clone(),
                type_: CookieChangeType::Changed,
            });
        }

        cookies.push(cookie);

        // https://cookiestore.spec.whatwg.org/#ref-for-process-cookie-changes
        // > When any of the following conditions occur for a cookie store, perform the steps to
        // > process cookie changes.
        // > - A newly-created cookie is inserted into the cookie store.
        // > - A user agent evicts expired cookies from the cookie store.
        // > - A user agent removes excess cookies from the cookie store.
        self.process_cookie_changes(&changes);
    }

    pub fn cookie_comparator(a: &ServoCookie, b: &ServoCookie) -> Ordering {
        let a_path_len = a.cookie.path().as_ref().map_or(0, |p| p.len());
        let b_path_len = b.cookie.path().as_ref().map_or(0, |p| p.len());
        match a_path_len.cmp(&b_path_len) {
            Ordering::Equal => a.creation_time.cmp(&b.creation_time),
            // Ensure that longer paths are sorted earlier than shorter paths
            Ordering::Greater => Ordering::Less,
            Ordering::Less => Ordering::Greater,
        }
    }

    pub fn remove_expired_cookies_for_url(&mut self, url: &ServoUrl) {
        let domain = reg_host(url.host_str().unwrap_or(""));
        if let Entry::Occupied(mut entry) = self.cookies_map.entry(domain) {
            let cookies = entry.get_mut();
            let expired = evict_expired_cookies(cookies);
            if cookies.is_empty() {
                entry.remove_entry();
            }

            // https://cookiestore.spec.whatwg.org/#ref-for-process-cookie-changes
            // > When any of the following conditions occur for a cookie store, perform the steps to
            // > process cookie changes.
            // > - A user agent evicts expired cookies from the cookie store.
            self.process_cookie_changes(&expired);
        }
    }

    pub fn remove_all_expired_cookies(&mut self) {
        let expired: Vec<_> = self
            .cookies_map
            .values_mut()
            .flat_map(evict_expired_cookies)
            .collect();
        self.cookies_map.retain(|_, cookies| !cookies.is_empty());

        // https://cookiestore.spec.whatwg.org/#ref-for-process-cookie-changes
        // > When any of the following conditions occur for a cookie store, perform the steps to
        // > process cookie changes.
        // > - A user agent evicts expired cookies from the cookie store.
        self.process_cookie_changes(&expired);
    }

    // http://tools.ietf.org/html/rfc6265#section-5.4
    pub fn cookies_for_url(
        &mut self,
        url: &ServoUrl,
        source: CookieSource,
        context: &CookieContext,
    ) -> Option<String> {
        // Let cookie-list be the set of cookies from the cookie store
        let cookie_list = self.cookies_data_for_url(url, source, context);

        let reducer = |acc: String, cookie: Cookie<'static>| -> String {
            // Serialize the cookie-list into a cookie-string by processing each cookie in the cookie-list in order:
            // If the cookies' name is not empty, output the cookie's name followed by the %x3D ("=") character.
            // If the cookies' value is not empty, output the cookie's value.
            // If there is an unprocessed cookie in the cookie-list, output the characters %x3B and %x20 ("; ").
            // Security: the above steps allow for "nameless" cookies which have proved to be a security footgun
            // especially with the new cookie name prefix proposals
            (match acc.len() {
                0 => acc,
                _ => acc + "; ",
            }) + cookie.name() +
                if cookie.name().is_empty() { "" } else { "=" } +
                cookie.value()
        };

        // Serialize the cookie-list into a cookie-string by processing each cookie in the cookie-list in order
        let result = cookie_list.fold(String::new(), reducer);

        match result.len() {
            0 => None,
            _ => Some(result),
        }
    }

    /// Sanderling: shared-read fast path for retrieving the `Cookie` header without taking a
    /// write lock. Returns `None` if any cookie for this domain is expired and needs eviction
    /// under a write lock; otherwise returns `Some(cookie_header)`.
    pub fn cookies_for_url_readonly(
        &self,
        url: &ServoUrl,
        source: CookieSource,
        context: &CookieContext,
    ) -> Option<Option<String>> {
        let domain = reg_host(url.host_str().unwrap_or(""));
        let Some(cookies) = self.cookies_map.get(&domain) else {
            return Some(None);
        };
        let now = SystemTime::now();
        if cookies.iter().any(|c| is_cookie_expired_at(c, now)) {
            return None;
        }
        let mut matching: Vec<&ServoCookie> = cookies
            .iter()
            .filter(|c| c.appropriate_for_url(url, source) && c.is_for(context))
            .collect();
        if matching.is_empty() {
            return Some(None);
        }
        matching.sort_by(|a, b| Self::cookie_comparator(a, b));
        let capacity: usize = matching
            .iter()
            .map(|c| {
                let name_len = c.cookie.name().len();
                name_len + usize::from(name_len > 0) + c.cookie.value().len()
            })
            .sum::<usize>() +
            matching.len().saturating_sub(1) * 2;
        let mut result = String::with_capacity(capacity);
        for (i, c) in matching.into_iter().enumerate() {
            if i > 0 {
                result.push_str("; ");
            }
            let name = c.cookie.name();
            if !name.is_empty() {
                result.push_str(name);
                result.push('=');
            }
            result.push_str(c.cookie.value());
        }
        if result.is_empty() {
            Some(None)
        } else {
            Some(Some(result))
        }
    }

    /// Sanderling: shared-read fast path for retrieving cloned cookies for a URL without taking a
    /// write lock. Returns `None` if any cookie for this domain is expired and needs eviction.
    pub fn cookies_data_for_url_readonly(
        &self,
        url: &ServoUrl,
        source: CookieSource,
        context: &CookieContext,
    ) -> Option<Vec<Cookie<'static>>> {
        let domain = reg_host(url.host_str().unwrap_or(""));
        let Some(cookies) = self.cookies_map.get(&domain) else {
            return Some(Vec::new());
        };
        let now = SystemTime::now();
        if cookies.iter().any(|c| is_cookie_expired_at(c, now)) {
            return None;
        }
        let mut matching: Vec<&ServoCookie> = cookies
            .iter()
            .filter(|c| c.appropriate_for_url(url, source) && c.is_for(context))
            .collect();
        matching.sort_by(|a, b| Self::cookie_comparator(a, b));
        Some(matching.into_iter().map(|c| c.cookie.clone()).collect())
    }

    /// Sanderling: shared-read fast path for `CookieStore` queries without taking a write lock.
    /// Returns `None` if any cookie for this domain is expired and needs eviction.
    pub fn query_cookies_readonly(
        &self,
        url: &ServoUrl,
        name: Option<&str>,
        context: &CookieContext,
    ) -> Option<Vec<Cookie<'static>>> {
        let cookies = self.cookies_data_for_url_readonly(url, CookieSource::NonHTTP, context)?;
        Some(
            cookies
                .into_iter()
                .filter(|cookie| {
                    !cookie.name().is_empty() && name.is_none_or(|n| cookie.name() == n)
                })
                .collect(),
        )
    }

    /// <https://cookiestore.spec.whatwg.org/#query-cookies>
    pub fn query_cookies(
        &mut self,
        url: &ServoUrl,
        name: Option<String>,
        context: &CookieContext,
    ) -> Vec<Cookie<'static>> {
        // 1. Retrieve cookie-list given request-uri and "non-HTTP" source
        let cookie_list = self
            .cookies_data_for_url(url, CookieSource::NonHTTP, context)
            // Added for Sanderling: these do not get through to pages in other processes.
            .filter(|cookie| !cookie.name().is_empty());

        // 3. For each cookie in cookie-list, run these steps:
        // 3.2. If name is given, then run these steps:
        if let Some(name) = name {
            // Let cookieName be the result of running UTF-8 decode without BOM on cookie’s name.
            // If cookieName does not equal name, then continue.
            cookie_list.filter(|cookie| cookie.name() == name).collect()
        } else {
            cookie_list.collect()
        }

        // Note: we do not convert the list into CookieListItem's here, we do that in script to not not have to define
        // the binding types in net.

        // Return list
    }

    pub fn cookies_data_for_url<'a>(
        &'a mut self,
        url: &'a ServoUrl,
        source: CookieSource,
        context: &'a CookieContext,
    ) -> impl Iterator<Item = cookie::Cookie<'static>> + 'a {
        let domain = reg_host(url.host_str().unwrap_or(""));
        let cookies = self.cookies_map.entry(domain).or_default();

        cookies
            .iter_mut()
            .filter(move |c| c.appropriate_for_url(url, source) && c.is_for(context))
            .sorted_by(|a: &&mut ServoCookie, b: &&mut ServoCookie| {
                // The user agent SHOULD sort the cookie-list
                CookieStorage::cookie_comparator(a, b)
            })
            .map(|c| {
                // Update the last-access-time of each cookie in the cookie-list to the current date and time
                c.touch();
                c.cookie.clone()
            })
    }

    pub fn cookie_site_descriptors(&self) -> Vec<SiteDescriptor> {
        self.cookies_map
            .iter()
            .filter(|(_, cookies)| !cookies.is_empty())
            .map(|(site, cookies)| SiteDescriptor::new(site.clone(), cookies.len()))
            .collect()
    }
}

/// <https://cookiestore.spec.whatwg.org/#observable-changes>
fn observable_changes(
    url: &ServoUrl,
    context: &CookieContext,
    changes: &[ServoCookieChange],
) -> Vec<CookieChange> {
    // > The observable changes for url are the set of cookie changes to cookies in a cookie store
    // > which meet the requirements in step 1 of Cookies § Retrieval Algorithm’s steps to compute
    // > the "cookie-string from a given cookie store" with url as request-uri, for a "non-HTTP" API.
    changes
        .iter()
        .filter(|change| {
            change
                .cookie
                .appropriate_for_url(url, CookieSource::NonHTTP) &&
                change.cookie.is_for(context) &&
                // Added for Sanderling: these do not get through to pages in other processes.
                !change.cookie.cookie.name().is_empty()
        })
        .map(|change| CookieChange {
            cookie: Serde(change.cookie.cookie.clone()),
            type_: change.type_.clone(),
        })
        .collect()
}

fn reg_host(url: &str) -> String {
    let host_for_ip_parse = url
        .strip_prefix('[')
        .and_then(|url| url.strip_suffix(']'))
        .unwrap_or(url);
    if let Ok(address) = host_for_ip_parse.parse::<IpAddr>() {
        debug_assert!(address.to_string() == address.to_string().to_lowercase());
        return address.to_string();
    }

    reg_suffix(url).to_lowercase()
}

fn is_cookie_expired_at(cookie: &ServoCookie, now: SystemTime) -> bool {
    matches!(cookie.expiry_time, Some(date_time) if date_time <= now)
}

fn is_cookie_expired(cookie: &ServoCookie) -> bool {
    is_cookie_expired_at(cookie, SystemTime::now())
}

fn evict_one_cookie(new: &ServoCookie, cookies: &mut Vec<ServoCookie>) -> Option<ServoCookie> {
    let is_secure_cookie = new.cookie.secure().unwrap_or(false);
    // Remove non-secure cookie with oldest access time
    if let Some((index, _)) = get_oldest_accessed(false, &new.partition, cookies) {
        return Some(cookies.remove(index));
    }

    // All secure cookies were found
    if !is_secure_cookie {
        return None;
    }
    let (index, _) = get_oldest_accessed(true, &new.partition, cookies)?;
    Some(cookies.remove(index))
}

fn evict_expired_cookies(cookies: &mut Vec<ServoCookie>) -> Vec<ServoCookieChange> {
    cookies
        .extract_if(.., |c| is_cookie_expired(c))
        // https://cookiestore.spec.whatwg.org/#cookie-change
        // > A cookie which is otherwise evicted or removed is considered deleted.
        .map(|cookie| ServoCookieChange {
            cookie,
            type_: CookieChangeType::Deleted,
        })
        .collect()
}

fn get_oldest_accessed(
    is_secure_cookie: bool,
    partition: &Option<CookiePartition>,
    cookies: &[ServoCookie],
) -> Option<(usize, SystemTime)> {
    let mut oldest_accessed = None;
    for (i, c) in cookies.iter().enumerate() {
        if (c.cookie.secure().unwrap_or(false) == is_secure_cookie) &&
            c.partition == *partition &&
            oldest_accessed
                .as_ref()
                .is_none_or(|(_, current_oldest_time)| c.last_access < *current_oldest_time)
        {
            oldest_accessed = Some((i, c.last_access));
        }
    }
    oldest_accessed
}
