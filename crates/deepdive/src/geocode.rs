//! "Find place": asks the geocoder at geo.praeviso.de (a Photon server) for the place at a file's GPS position, on
//! a thread, only after a click. Only the coordinates and the language leave the computer.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use deepdive_core::i18n::Lang;
use deepdive_core::model::FileId;
use serde::Deserialize;

use crate::update::Http;

/// Reverse geocoding of the Photon server.
pub const REVERSE_URL: &str = "https://geo.praeviso.de/reverse";
/// More than this is no answer of the geocoder.
const LIMIT: u64 = 256 * 1024;
/// A question gives up after this.
pub const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The location fields of a place; `None` where the geocoder knows nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub sublocation: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
    pub country_code: Option<String>,
}

/// The language of the names: Photon knows German, English and French, else the names used on the spot.
fn lang_param(lang: Lang) -> &'static str {
    match lang {
        Lang::De => "de",
        Lang::En => "en",
        Lang::Fr => "fr",
        _ => "default",
    }
}

/// The request for the place at `lat`, `lon`.
pub fn url(lat: f64, lon: f64, lang: Lang) -> String {
    format!(
        "{REVERSE_URL}?lat={lat:.6}&lon={lon:.6}&lang={}&limit=1",
        lang_param(lang)
    )
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    features: Vec<Feature>,
}

#[derive(Deserialize)]
struct Feature {
    #[serde(default)]
    properties: Props,
}

#[derive(Deserialize, Default)]
struct Props {
    name: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    locality: Option<String>,
    district: Option<String>,
    city: Option<String>,
    county: Option<String>,
    state: Option<String>,
    country: Option<String>,
    countrycode: Option<String>,
}

fn some(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// The place of a Photon answer; `None` when it names none (e.g. a position at sea or outside the served area).
/// Sublocation is the district (else the locality); the region is the state (else the county); a feature that is
/// a city itself gives its name as the city.
pub fn parse(body: &[u8]) -> Result<Option<Place>, String> {
    let answer: Answer = serde_json::from_slice(body).map_err(|e| format!("unexpected answer: {e}"))?;
    let Some(p) = answer.features.into_iter().next().map(|f| f.properties) else {
        return Ok(None);
    };
    let is_town = matches!(p.kind.as_deref(), Some("city" | "town" | "village"));
    let place = Place {
        sublocation: some(p.district).or(some(p.locality)),
        city: some(p.city).or(if is_town { some(p.name) } else { None }),
        region: some(p.state).or(some(p.county)),
        country: some(p.country),
        country_code: some(p.countrycode).map(|c| c.to_uppercase()),
    };
    Ok((place != Place::default()).then_some(place))
}

/// The answer for file `id`: its place, `None` when the geocoder knows none, or why the question failed.
pub type Located = (FileId, Result<Option<Place>, String>);

/// Asks the geocoder on a thread, one question at a time.
pub struct Geocoder {
    http: Arc<dyn Http>,
    notify: Arc<dyn Fn() + Send + Sync>,
    tx: Sender<Located>,
    rx: Receiver<Located>,
    /// The file whose question runs.
    pending: Option<FileId>,
}

impl Geocoder {
    pub fn new(http: Arc<dyn Http>, notify: Arc<dyn Fn() + Send + Sync>) -> Geocoder {
        let (tx, rx) = channel();
        Geocoder {
            http,
            notify,
            tx,
            rx,
            pending: None,
        }
    }

    /// A question runs.
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Asks for the place at `lat`, `lon` for file `id`, unless a question runs.
    pub fn locate(&mut self, id: FileId, lat: f64, lon: f64, lang: Lang) {
        if self.busy() || !lat.is_finite() || !lon.is_finite() {
            return;
        }
        self.pending = Some(id);
        let (http, notify, tx) = (self.http.clone(), self.notify.clone(), self.tx.clone());
        let url = url(lat, lon, lang);
        let spawned = std::thread::Builder::new().name("geocode".into()).spawn(move || {
            // an answer always comes back, also when the request panics: the editor never waits forever
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                http.get(&url, LIMIT)
                    .map_err(|e| format!("{e:#}"))
                    .and_then(|body| parse(&body))
            }))
            .unwrap_or_else(|_| Err("the request failed".into()));
            let _ = tx.send((id, result));
            notify();
        });
        if let Err(e) = spawned {
            self.pending = None;
            let _ = self.tx.send((id, Err(format!("cannot start the thread: {e}"))));
        }
    }

    /// The index was replaced: a question still running is forgotten (its answer names a file of the old index).
    pub fn forget(&mut self) {
        let (tx, rx) = channel();
        self.tx = tx;
        self.rx = rx;
        self.pending = None;
    }

    /// The answer, once it is there.
    pub fn poll(&mut self) -> Option<Located> {
        let answer = self.rx.try_recv().ok()?;
        self.pending = None;
        Some(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn url_names_position_and_language() {
        assert_eq!(
            url(52.52, 13.405, Lang::De),
            "https://geo.praeviso.de/reverse?lat=52.520000&lon=13.405000&lang=de&limit=1"
        );
        assert!(url(1.0, 2.0, Lang::Ja).ends_with("&lang=default&limit=1"));
    }

    #[test]
    fn parses_a_street_in_berlin() {
        let body = br#"{"features":[{"geometry":{"coordinates":[13.405,52.52],"type":"Point"},"properties":{"city":"Berlin","country":"Deutschland","countrycode":"DE","district":"Mitte","locality":"Spandauer Vorstadt","name":"Spandauer Strasse","postcode":"10178","type":"street"},"type":"Feature"}],"type":"FeatureCollection"}"#;
        assert_eq!(
            parse(body).unwrap(),
            Some(Place {
                sublocation: Some("Mitte".into()),
                city: Some("Berlin".into()),
                region: None,
                country: Some("Deutschland".into()),
                country_code: Some("DE".into()),
            })
        );
    }

    #[test]
    fn parses_state_and_falls_back() {
        let body = br#"{"features":[{"properties":{"city":"Grainau","country":"Deutschland","countrycode":"de","county":"Landkreis Garmisch-Partenkirchen","state":"Bayern","type":"house"}}]}"#;
        let p = parse(body).unwrap().unwrap();
        assert_eq!(p.region.as_deref(), Some("Bayern"));
        assert_eq!(p.country_code.as_deref(), Some("DE"), "upper case");
        assert_eq!(p.sublocation, None);
        let town = br#"{"features":[{"properties":{"name":"Murnau","type":"town","county":"Landkreis Garmisch","locality":" "}}]}"#;
        let p = parse(town).unwrap().unwrap();
        assert_eq!(p.city.as_deref(), Some("Murnau"), "a town names itself");
        assert_eq!(p.region.as_deref(), Some("Landkreis Garmisch"), "county without state");
        assert_eq!(p.sublocation, None, "blank values are none");
    }

    #[test]
    fn no_place_and_bad_answers() {
        assert_eq!(parse(br#"{"features":[],"type":"FeatureCollection"}"#).unwrap(), None);
        assert_eq!(
            parse(br#"{"features":[{"properties":{"name":"x","type":"street"}}]}"#).unwrap(),
            None
        );
        assert!(parse(b"<html>").is_err());
    }

    struct Fake(Mutex<Vec<String>>);

    impl Http for Fake {
        fn get(&self, url: &str, _limit: u64) -> anyhow::Result<Vec<u8>> {
            self.0.lock().unwrap().push(url.into());
            Ok(br#"{"features":[{"properties":{"city":"Berlin","countrycode":"DE"}}]}"#.to_vec())
        }
    }

    #[test]
    fn one_question_at_a_time() {
        let fake = Arc::new(Fake(Mutex::new(Vec::new())));
        let mut g = Geocoder::new(fake.clone(), Arc::new(|| {}));
        g.locate(7, 52.52, 13.405, Lang::En);
        assert!(g.busy());
        g.locate(8, 1.0, 1.0, Lang::En);
        let answer = loop {
            if let Some(a) = g.poll() {
                break a;
            }
            std::thread::yield_now();
        };
        assert_eq!(answer.0, 7);
        assert_eq!(answer.1.unwrap().unwrap().city.as_deref(), Some("Berlin"));
        assert!(!g.busy());
        assert_eq!(fake.0.lock().unwrap().len(), 1, "the second question waited for none");
        g.locate(9, f64::NAN, 1.0, Lang::En);
        assert!(!g.busy(), "no position, no question");
    }
}
