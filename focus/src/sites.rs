//! What is known about sites without the model. It only knows words, and not that a site is for
//! playing, or that mail belongs to every work.

use url::{Host, Url};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Site {
    /// For any work: mail, documents, school portals, signing in, and the start of a search.
    Tool,
    /// Made for playing, watching or chatting. Its pages need to be clearly about the work.
    Fun,
    Other,
}

/// With everything below them.
const TOOLS: &[&str] = &[
    "accounts.google.com", "bitwarden.com", "blackboard.com", "brightspace.com", "calendar.google.com",
    "canva.com", "chatgpt.com", "claude.ai", "classlink.com", "classroom.google.com", "clever.com",
    "deepl.com", "dictionary.com", "docs.google.com", "drive.google.com", "dropbox.com", "gemini.google.com",
    "grammarly.com", "icloud.com", "infinitecampus.com", "instructure.com", "live.com", "login.microsoftonline.com",
    "mail.google.com", "mail.proton.me", "managebac.com", "meet.google.com", "merriam-webster.com",
    "microsoft365.com", "moodle.org", "notion.so", "office.com", "onenote.com", "outlook.com", "overleaf.com",
    "powerschool.com", "proton.me", "schoology.com", "seesaw.me", "sharepoint.com", "slides.google.com",
    "teams.microsoft.com", "thesaurus.com", "translate.google.com", "turnitin.com", "zoom.us",
];

const FUN: &[&str] = &[
    "9gag.com", "addictinggames.com", "agame.com", "armorgames.com", "bilibili.com", "bloxd.io", "buzzfeed.com",
    "character.ai", "chess.com", "coolmathgames.com", "crazygames.com", "crunchyroll.com", "disneyplus.com",
    "epicgames.com", "facebook.com", "fortnite.com", "friv.com", "hoodamath.com", "hulu.com", "imgur.com",
    "instagram.com", "itch.io", "kongregate.com", "krunker.io", "mathplayground.com", "max.com", "miniclip.com",
    "minecraft.net", "netflix.com", "newgrounds.com", "now.gg", "onlinegames.io", "papasgames.io", "pinterest.com",
    "pogo.com", "poki.com", "primevideo.com", "roblox.com", "shellshock.io", "silvergames.com", "slither.io",
    "snapchat.com", "steampowered.com", "threads.net", "tiktok.com", "tmz.com", "tumblr.com", "twitch.tv",
    "twitter.com", "x.com", "y8.com",
];

/// On sites that have both, these parts are for passing time.
const FUN_PARTS: &[(&str, &str)] = &[("youtube.com", "/shorts"), ("youtube.com", "/gaming"), ("nytimes.com", "/games")];

/// Where a search has its words.
const SEARCHES: &[&str] = &["q", "query", "search_query", "p", "text"];

/// What games and the like say about themselves, in any title.
const PLAY_WORDS: &[&str] = &[
    "1v1", "ai girlfriend", "asmr", "blox fruits", "dance challenge", "eaglercraft", "fortnite", "free robux", "funniest", "funny", "gameplay", "lets play", "let s play",
    "meme", "memes", "montage", "movie clip", "movieclips", "music video", "no commentary", "obby", "online games", "play free", "play now", "robux", "roleplay", "speedrun", "trailer", "try not to laugh", "tycoon", "unblocked",
    "walkthrough part",
];

/// What teaches is seldom how time gets lost.
const LESSON_WORDS: &[&str] = &[
    "beginner", "beginners", "basics", "course", "deep learning", "documentation", "educational", "examples", "explained",
    "fine tune", "fine tuning", "for kids", "formula", "how do", "how does", "how to", "introduction", "khan academy", "learn", "lecture",
    "lesson", "machine learning", "neural network", "step by step", "study guide", "tutorial", "what are", "what is",
];

/// Games, and what is only said about games. A video of one seldom says that it is a game. Names
/// that also are common words are left out.
const GAMES: &[&str] = &[
    "99 nights in the forest", "adopt me", "among us", "animal crossing", "apex legends", "assassin s creed",
    "baldur s gate", "battle royale", "blooket hack", "brawl stars", "brookhaven rp", "call of duty", "candy crush",
    "clash of clans", "clash royale", "counter strike", "cs2", "cyberpunk 2077", "dark souls", "dead by daylight",
    "dead rails", "doors roblox", "dress to impress", "ea fc", "easter egg guide", "elden ring", "fall guys", "five nights at freddy s",
    "fnaf", "forza horizon", "free fire", "fusion fall", "genshin", "geometry dash", "god of war", "grand theft auto", "grow a garden",
    "gta", "gta 5", "gta 6", "helldivers", "hogwarts legacy", "hollow knight", "honkai", "kerbal", "kerbals", "ksp", "league of legends", "lego fortnite",
    "mario kart", "minecraft", "mm2", "murder mystery 2", "noob", "nintendo switch", "overwatch", "pet simulator", "playstation",
    "plants vs zombies", "pokemon go", "pubg", "pvz", "ps5", "red dead redemption", "resident evil", "roblox", "rocket league",
    "skibidi", "skyrim", "smash bros", "spaceflight simulator", "splatoon", "squid game", "stardew valley", "steal a brainrot",
    "subway surfers", "super mario", "terraria", "the sims", "tower defense", "ultimate team", "undertale", "valorant",
    "warzone", "world of warcraft", "xbox", "zelda", "zombies",
];

pub fn kind(url: &Url) -> Site {
    let Some(Host::Domain(host)) = url.host() else {
        // The own computer, or one in the same house.
        return Site::Tool;
    };
    let is = |site: &&str| {
        host.strip_suffix(*site).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    if FUN.iter().any(is) || FUN_PARTS.iter().any(|(site, part)| is(site) && url.path().starts_with(part)) {
        return Site::Fun;
    }
    let is_school = host.contains(".k12.") || host.ends_with(".edu") || host.contains(".edu.") || host.contains(".sch.");
    let is_start = url.path() == "/" && url.query().is_none() && is_search_engine(host);
    if TOOLS.iter().any(is) || is_school || is_start || !host.contains('.') {
        return Site::Tool;
    }
    Site::Other
}

fn is_search_engine(host: &str) -> bool {
    let name = host.strip_prefix("www.").unwrap_or(host);
    let engines = ["google.", "bing.", "duckduckgo.", "search.brave.", "startpage.", "ecosia.", "kagi.", "youtube.", "replit.", "wikipedia.", "en.wikipedia."];
    engines.iter().any(|engine| name.starts_with(engine))
}

/// Sites with something for everybody. One page of them says nothing about the others.
const MIXED: &[&str] = &[
    "amazon.com", "archive.org", "bing.com", "discord.com", "duckduckgo.com", "ecosia.org", "fandom.com", "github.com",
    "github.io", "google.com", "itch.io", "medium.com", "perchance.org", "quora.com", "reddit.com", "replit.app",
    "replit.com", "scratch.mit.edu", "search.brave.com", "vimeo.com", "wikipedia.org", "youtube.com",
];

/// The site that the user allows with a page of it. None if only the page is meant.
pub fn site_to_allow(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let is = |site: &&str| {
        host.strip_suffix(*site).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    };
    (kind(url) == Site::Other && !MIXED.iter().any(is) && !is_search_engine(host)).then(|| host.to_owned())
}

/// What is searched for, if this is a page with results.
pub fn search(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let has_results = url.path().contains("search") || url.path().contains("results") || is_search_engine(host);
    let mut pairs = url.query_pairs().filter(|_| has_results);
    let (_, words) = pairs.find(|(name, words)| SEARCHES.contains(&name.as_ref()) && !words.trim().is_empty())?;
    Some(words.into_owned())
}

/// Whether a text says that it is about playing.
pub fn is_play(text: &str) -> bool {
    let text = plain(text);
    PLAY_WORDS.iter().any(|words| text.contains(&format!(" {words} ")))
}

/// Whether a text says that it teaches something.
pub fn is_lesson(text: &str) -> bool {
    let text = plain(text);
    LESSON_WORDS.iter().any(|words| text.contains(&format!(" {words} ")))
}

/// Whether a text names a game.
pub fn is_game(text: &str) -> bool {
    let text = plain(text);
    GAMES.iter().any(|name| text.contains(&format!(" {name} ")))
}

/// Words in lower case with one space around each.
fn plain(text: &str) -> String {
    let words = text.split(|letter: char| !letter.is_alphanumeric()).filter(|word| !word.is_empty());
    let words: Vec<_> = words.map(str::to_lowercase).collect();
    format!(" {} ", words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_sites() {
        let kind = |url: &str| super::kind(&Url::parse(url).unwrap());
        for url in ["https://www.google.com/", "https://docs.google.com/a", "http://localhost:3000/", "http://192.168.1.2/", "https://portal.lincoln.k12.ca.us/", "https://mit.edu/x"] {
            assert_eq!(kind(url), Site::Tool, "{url}");
        }
        for url in ["https://www.roblox.com/", "https://x.com/home", "https://www.youtube.com/shorts/1"] {
            assert_eq!(kind(url), Site::Fun, "{url}");
        }
        // Names that only look like those.
        for url in ["https://notx.com/", "https://docs.google.com.games.test/", "https://www.youtube.com/watch?v=1", "https://www.google.com/search?q=a"] {
            assert_eq!(kind(url), Site::Other, "{url}");
        }
    }

    #[test]
    fn words_of_a_search() {
        let search = |url: &str| super::search(&Url::parse(url).unwrap());
        assert_eq!(search("https://www.google.com/search?q=rocket+fuel").as_deref(), Some("rocket fuel"));
        assert_eq!(search("https://www.youtube.com/results?search_query=a").as_deref(), Some("a"));
        assert_eq!(search("https://a.test/page?q=a"), None);
        let allowed = |url: &str| super::site_to_allow(&Url::parse(url).unwrap());
        assert_eq!(allowed("https://www.irs.gov/a").as_deref(), Some("www.irs.gov"));
        for url in ["https://www.youtube.com/watch?v=1", "https://a.replit.app/", "https://www.roblox.com/", "https://www.google.de/search?q=a"] {
            assert_eq!(allowed(url), None, "{url}");
        }
        assert!(is_play("Slope UNBLOCKED!") && is_play("Let's play: part 3") && !is_play("Players of the play Hamlet"));
    }
}
