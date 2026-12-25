/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the sites whose own pages may play sound before the user has clicked
//! there. People open them to hear or see something, and some, such as YouTube, stay paused for
//! good if they are refused.

use servo_url::{Host, ImmutableOrigin};

use crate::pub_domains::reg_suffix;

const SITES: [&str; 5] = [
    "dailymotion.com",
    "soundcloud.com",
    "twitch.tv",
    "vimeo.com",
    "youtube.com",
];

/// Whether pages of this origin may, if they have the tab to themselves. Their players in other
/// sites' pages may not.
pub fn plays_without_click(origin: &ImmutableOrigin) -> bool {
    let ImmutableOrigin::Tuple(scheme, Host::Domain(domain), _) = origin else {
        return false;
    };
    matches!(scheme.as_str(), "http" | "https") && SITES.contains(&reg_suffix(domain))
}

#[cfg(test)]
mod tests {
    use servo_url::ServoUrl;

    use super::*;

    fn plays(url: &str) -> bool {
        plays_without_click(&ServoUrl::parse(url).unwrap().origin())
    }

    #[test]
    fn only_these_sites() {
        assert!(plays("https://www.youtube.com/watch?v=1"));
        assert!(plays("https://youtube.com/"));
        assert!(plays("https://m.youtube.com/"));
        assert!(plays("https://www.twitch.tv/"));
        for url in [
            "https://example.com/youtube.com",
            "https://youtube.com.example.com/",
            "https://notyoutube.com/",
            "https://youtube.example/",
            "https://com/",
            "https://127.0.0.1/",
            "data:text/html,youtube.com",
            "file:///youtube.com",
        ] {
            assert!(!plays(url), "{url}");
        }
        assert!(!plays_without_click(&ImmutableOrigin::new_opaque()));
    }
}
