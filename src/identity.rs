//! How the browser introduces itself to websites.

use servo::UserAgentPlatform;

const SYSTEM: &str = if cfg!(windows) {
    "Windows NT 10.0; Win64; x86_64"
} else {
    "X11; Linux aarch64"
};

/// Servo's user agent with this browser's own name in it, so that sites can recognize it. It keeps
/// "Firefox", which Servo has there because many sites look for a name that they know. Some servers
/// refuse "Firefox" without "Gecko" as malformed (PlayFab, which signs players in to games), so that
/// is there too, with the date that never changes.
///
/// Servo knows Windows on x64 processors only, and takes Windows on ARM for Linux. As other browsers
/// do, that says the same as on x64: sites have no use for the difference, and some refuse what they
/// do not know.
pub fn user_agent() -> String {
    let name = concat!("Sanderling/", env!("CARGO_PKG_VERSION"), " Firefox/");
    UserAgentPlatform::default()
        .to_user_agent_string()
        .replace("X11; Linux aarch64", SYSTEM)
        .replace("Servo/", "Gecko/20100101 Servo/")
        .replace("Firefox/", name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_our_name_between_the_others() {
        let user_agent = user_agent();
        let names: Vec<_> = user_agent
            .split(' ')
            .filter_map(|part| part.split_once('/'))
            .map(|(name, _)| name)
            .collect();
        assert_eq!(
            names,
            ["Mozilla", "Gecko", "Servo", "Sanderling", "Firefox"]
        );
    }

    #[test]
    fn names_the_right_system() {
        assert_eq!(
            user_agent().contains("Windows NT 10.0; Win64; x86_64;"),
            cfg!(windows)
        );
        assert_eq!(user_agent().contains("Linux"), cfg!(target_os = "linux"));
    }
}
