//! Where the films and sounds of a page were when its tab fell asleep, so that they go on from there
//! once it is awake. The page itself is loaded again and knows nothing of it.

use serde::{Deserialize, Serialize};

/// More than this are pictures that move, not something to watch.
const MOST: usize = 20;

/// Answers with the places as JSON. What goes round and round, has no end or has hardly begun has none.
pub const PLACES: &str = r#"JSON.stringify([...document.querySelectorAll("audio, video")]
  .filter((film) => !film.loop && !film.ended && isFinite(film.duration) && film.currentTime > 3)
  .slice(0, 20)
  .map((film) => ({
    source: film.currentSrc.replace(/^blob:.*|[?#].*/, "").slice(0, 2000),
    length: film.duration,
    time: film.currentTime,
    plays: !film.paused,
  })))"#;

/// Puts the films back, also those that a script adds within half a minute. Another film can have the
/// same element before, such as an advertisement, so the length has to be the same. A film that
/// played goes on only if it is silent.
const PUT_BACK: &str = r#"((places) => {
  const put = (film) => {
    if (!(film instanceof HTMLMediaElement) || film.loop || film.readyState < 1) return;
    const source = film.currentSrc.replace(/^blob:.*|[?#].*/, "").slice(0, 2000);
    const index = places.findIndex((place) =>
      place.source === source && Math.abs(place.length - film.duration) < 0.5);
    if (index < 0) return;
    const [{ time, plays }] = places.splice(index, 1);
    // The page has done it, or it has been watched further.
    if (film.currentTime < time - 3) film.currentTime = time;
    if (plays && film.paused && (film.muted || film.volume === 0)) film.play().catch(() => {});
    if (!places.length) stop();
  };
  const see = (event) => put(event.target);
  const stop = () => document.removeEventListener("loadedmetadata", see, true);
  document.addEventListener("loadedmetadata", see, true);
  setTimeout(stop, 30000);
  document.querySelectorAll("audio, video").forEach(put);
})"#;

#[derive(Serialize, Deserialize)]
struct Place {
    /// Without what often changes, and empty if a script makes the film.
    source: String,
    length: f64,
    time: f64,
    plays: bool,
}

/// The script that puts the films back, if there are any. `places` comes from a page, which can say
/// what it likes, so nothing but places gets through.
pub fn put_back(places: &str) -> Option<String> {
    let mut places: Vec<Place> = serde_json::from_str(places).ok()?;
    places.truncate(MOST);
    if places.is_empty() {
        return None;
    }
    let places = serde_json::to_string(&places).ok()?;
    Some(format!("{PUT_BACK}({places})"))
}

#[cfg(test)]
mod tests {
    use super::put_back;

    #[test]
    fn only_places_get_through() {
        let place = r#"{"source": "\"]);alert(1)//", "length": 60.5, "time": 12, "plays": true}"#;
        let script = put_back(&format!("[{place}]")).unwrap();
        assert!(script.ends_with(
            r#"([{"source":"\"]);alert(1)//","length":60.5,"time":12.0,"plays":true}])"#
        ));
        for places in ["", "[]", "[1]", "alert(1)", r#"[{"time": 12}]"#] {
            assert!(put_back(places).is_none(), "{places}");
        }
    }
}
