/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling.

use crate::collectors::parse_a_percentage_string;

/// <https://w3c.github.io/webvtt/#webvtt-region>
#[derive(Clone, Debug, PartialEq)]
pub struct WebVttRegion {
    pub identifier: String,
    /// In percent of the video.
    pub width: f64,
    pub lines: u32,
    /// Which point of the region is put onto which of the video, in percent.
    pub anchor: (f64, f64),
    pub viewport_anchor: (f64, f64),
    pub scrolls_up: bool,
}

impl Default for WebVttRegion {
    fn default() -> Self {
        Self {
            identifier: String::new(),
            width: 100.,
            lines: 3,
            anchor: (0., 100.),
            viewport_anchor: (0., 100.),
            scrolls_up: false,
        }
    }
}

impl WebVttRegion {
    /// <https://w3c.github.io/webvtt/#collect-webvtt-region-settings>
    pub(crate) fn parse(input: &str) -> Self {
        let anchor = |value: &str| {
            let (x, y) = value.split_once(',')?;
            Some((parse_a_percentage_string(x)?, parse_a_percentage_string(y)?))
        };
        let mut region = Self::default();
        for setting in input.split_ascii_whitespace() {
            let Some((name, value)) = setting.split_once(':') else {
                continue;
            };
            match name {
                _ if value.is_empty() => {},
                "id" => region.identifier = value.to_owned(),
                "width" => {
                    region.width = parse_a_percentage_string(value).unwrap_or(region.width);
                },
                "lines" if value.bytes().all(|byte| byte.is_ascii_digit()) => {
                    region.lines = value.parse().unwrap_or(region.lines);
                },
                "regionanchor" => region.anchor = anchor(value).unwrap_or(region.anchor),
                "viewportanchor" => {
                    region.viewport_anchor = anchor(value).unwrap_or(region.viewport_anchor);
                },
                "scroll" if value == "up" => region.scrolls_up = true,
                _ => {},
            }
        }
        region
    }
}
