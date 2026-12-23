//! Blocking GraphQL client for the selected stash-box service.
//!
//! Hand-written request/response structs, deserialized with serde, the
//! same style as `src/immich/client.rs` and `src/ptr/client.rs`. No GraphQL
//! codegen crate.

use std::sync::Mutex;
use std::io::Read;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use super::Provider;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const BATCH_SIZE: usize = 30;
const REQUEST_INTERVAL: Duration = Duration::from_millis(60_000 / 50);

// All clients in this process share one schedule. Idle time does not permit a burst.
static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);

fn request_delay(last: Option<Instant>, now: Instant) -> Duration {
    last.map_or(Duration::ZERO, |start| {
        REQUEST_INTERVAL.saturating_sub(now.duration_since(start))
    })
}

/// A stashdb.org client error.
#[derive(Debug)]
pub enum Error {
    Cancelled,
    Http(reqwest::Error),
    /// A non-2xx HTTP status, with a short excerpt of the body.
    Status(u16, String),
    /// The GraphQL response's own `errors` array was non-empty.
    GraphQl(String),
    Json(serde_json::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str("Identification cancelled"),
            Error::Http(e) => write!(f, "http: {e}"),
            Error::Status(code, body) => write!(f, "HTTP {code}: {body}"),
            Error::GraphQl(msg) => write!(f, "GraphQL: {msg}"),
            Error::Json(e) => write!(f, "json: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::Http(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

type Result<T> = std::result::Result<T, Error>;

/// One scene stashdb.org returned as a fingerprint-match candidate.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScrapedScene {
    pub id: String,
    pub title: Option<String>,
    pub release_date: Option<String>,
    pub studio: Option<String>,
    pub tags: Vec<String>,
    pub performers: Vec<String>,
    pub duration_ms: Option<i64>,
    /// Keep each hash with the duration of the file that supplied it.
    pub phashes: Vec<SceneFingerprint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneFingerprint {
    pub hash: u64,
    pub duration_ms: i64,
}

pub struct Client {
    pub(super) provider: Provider,
    http: reqwest::blocking::Client,
    api_key: String,
}

#[derive(Deserialize)]
struct ReviewResponse {
    data: Option<ReviewData>,
    errors: Option<Vec<GraphQlError>>,
}

#[derive(Deserialize)]
struct ReviewData {
    #[serde(rename = "findScene")]
    scene: Option<ScenePreview>,
}

#[derive(Deserialize)]
struct ScenePreview {
    #[serde(flatten)]
    scene: RawScene,
    images: Vec<Cover>,
}

#[derive(Deserialize)]
struct Cover { url: String }

fn cover_url(provider: Provider, raw: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(raw).ok()?;
    let host = url.host_str()?;
    (url.scheme() == "https" && (host == provider.host() || host.ends_with(&format!(".{}", provider.host())))
        && url.port().is_none() && url.username().is_empty() && url.password().is_none()).then_some(url)
}

impl Client {
    pub fn new(provider: Provider, api_key: &str) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .user_agent(format!("pichouse/{}", crate::version::VERSION))
            .timeout(HTTP_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self { provider, http, api_key: api_key.to_string() })
    }

    /// Batched `findScenesBySceneFingerprints`: one 64-bit phash per video
    /// in, one candidate-scene list per video out, in the same order.
    pub fn find_by_fingerprints(&self, hashes: &[u64]) -> Result<Vec<Vec<ScrapedScene>>> {
        self.find_cancellable(hashes, &|| false)
    }

    pub fn find_cancellable(&self, hashes: &[u64], cancelled: &dyn Fn() -> bool) -> Result<Vec<Vec<ScrapedScene>>> {
        Self::query_batches(hashes, |batch| self.find_batch(batch, cancelled))
    }

    fn query_batches(
        hashes: &[u64],
        mut query: impl FnMut(&[u64]) -> Result<Vec<Vec<ScrapedScene>>>,
    ) -> Result<Vec<Vec<ScrapedScene>>> {
        let mut results = Vec::with_capacity(hashes.len());
        for batch in hashes.chunks(BATCH_SIZE) {
            results.extend(query(batch)?);
        }
        Ok(results)
    }

    fn find_batch(&self, hashes: &[u64], cancelled: &dyn Fn() -> bool) -> Result<Vec<Vec<ScrapedScene>>> {
        // One single-element inner list per video: this milestone only
        // ever queries by one algorithm (PHASH), one hash per video.
        let fingerprints: Vec<_> = hashes
            .iter()
            .map(|h| vec![json!({"hash": format!("{h:x}"), "algorithm": "PHASH"})])
            .collect();
        let body = json!({"query": QUERY, "variables": {"fingerprints": fingerprints}});
        let text = self.graphql(&body, cancelled)?;
        Self::parse_response(&text, hashes.len())
    }

    fn request_slot(cancelled: &dyn Fn() -> bool) -> Result<std::sync::MutexGuard<'static, Option<Instant>>> {
        // Keep the lock until the worker receives the complete response.
        let mut last = LAST_REQUEST.lock().unwrap_or_else(|e| e.into_inner());
        if cancelled() { return Err(Error::Cancelled); }
        let delay = request_delay(*last, Instant::now());
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        if cancelled() { return Err(Error::Cancelled); }
        *last = Some(Instant::now());
        Ok(last)
    }

    fn graphql(&self, body: &serde_json::Value, cancelled: &dyn Fn() -> bool) -> Result<String> {
        let request = self.http.post(self.provider.endpoint()).header("ApiKey", &self.api_key).json(body);
        let last = Self::request_slot(cancelled)?;
        let resp = request.send()?;
        let status = resp.status();
        let text = resp.text()?;
        drop(last);
        if !status.is_success() {
            return Err(Error::Status(status.as_u16(), text.chars().take(300).collect()));
        }
        Ok(text)
    }

    /// Fetch only the scene that the user selected. Never send the API key to the image host.
    pub fn review_preview(&self, id: &str, cancelled: &dyn Fn() -> bool) -> Result<(ScrapedScene, Option<Vec<u8>>)> {
        let body = json!({"query": "query Preview($id: ID!) { findScene(id: $id) { id duration fingerprints { hash algorithm duration } images { url } } }",
                          "variables": {"id": id}});
        let result: ReviewResponse = serde_json::from_str(&self.graphql(&body, cancelled)?)?;
        if let Some(error) = result.errors.and_then(|v| v.into_iter().next()) {
            return Err(Error::GraphQl(error.message));
        }
        let scene = result.data.and_then(|data| data.scene)
            .ok_or_else(|| Error::GraphQl("Scene unavailable".into()))?;
        if scene.scene.id != id { return Err(Error::GraphQl("Unexpected scene ID".into())); }
        let url = scene.images.iter().find_map(|image| cover_url(self.provider, &image.url));
        // An unavailable image must not prevent the duration check.
        let bytes = url.and_then(|url| self.cover_bytes(url, cancelled).ok());
        Ok((scene.scene.into(), bytes))
    }

    fn cover_bytes(&self, url: reqwest::Url, cancelled: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        let _slot = Self::request_slot(cancelled)?;
        let response = self.http.get(url).send()?.error_for_status()?;
        const MAX: u64 = 8 * 1024 * 1024;
        let mut bytes = Vec::new();
        response.take(MAX + 1).read_to_end(&mut bytes)
            .map_err(|_| Error::GraphQl("Cannot read the scene image".into()))?;
        if bytes.len() as u64 > MAX { return Err(Error::GraphQl("Cover too large".into())); }
        Ok(bytes)
    }

    fn parse_response(text: &str, expected: usize) -> Result<Vec<Vec<ScrapedScene>>> {
        let parsed: GraphQlResponse = serde_json::from_str(text)?;
        if let Some(errors) = parsed.errors.filter(|errors| !errors.is_empty()) {
            let msg = errors.into_iter().map(|e| e.message).collect::<Vec<_>>().join("; ");
            return Err(Error::GraphQl(msg));
        }
        let data = parsed
            .data
            .ok_or_else(|| Error::GraphQl("no data in a successful response".into()))?;
        let actual = data.find_scenes_by_scene_fingerprints.len();
        if actual != expected {
            return Err(Error::GraphQl(format!("Received {actual} results for {expected} videos.")));
        }
        Ok(data
            .find_scenes_by_scene_fingerprints
            .into_iter()
            .map(|scenes| scenes.into_iter().map(ScrapedScene::from).collect())
            .collect())
    }
}

const QUERY: &str = "query FindByFingerprints($fingerprints: [[FingerprintQueryInput!]!]!) { \
    findScenesBySceneFingerprints(fingerprints: $fingerprints) { \
        id title release_date duration studio { name } tags { name } \
        performers { performer { name } } \
        fingerprints { hash algorithm duration } \
    } }";

#[derive(Deserialize)]
struct GraphQlResponse {
    data: Option<Data>,
    errors: Option<Vec<GraphQlError>>,
}

#[derive(Deserialize)]
struct GraphQlError {
    message: String,
}

#[derive(Deserialize)]
struct Data {
    #[serde(rename = "findScenesBySceneFingerprints")]
    find_scenes_by_scene_fingerprints: Vec<Vec<RawScene>>,
}

#[derive(Deserialize)]
struct RawScene {
    id: String,
    duration: Option<u32>,
    title: Option<String>,
    release_date: Option<String>,
    studio: Option<RawStudio>,
    #[serde(default)]
    tags: Vec<RawTag>,
    #[serde(default)]
    performers: Vec<RawPerformerCredit>,
    #[serde(default)]
    fingerprints: Vec<RawFingerprint>,
}

#[derive(Deserialize)]
struct RawStudio {
    name: String,
}

#[derive(Deserialize)]
struct RawTag {
    name: String,
}

#[derive(Deserialize)]
struct RawPerformerCredit {
    performer: RawPerformer,
}

#[derive(Deserialize)]
struct RawPerformer {
    name: String,
}

#[derive(Deserialize)]
struct RawFingerprint {
    hash: String,
    algorithm: String,
    duration: Option<i64>,
}

impl From<RawScene> for ScrapedScene {
    fn from(r: RawScene) -> Self {
        ScrapedScene {
            id: r.id,
            duration_ms: r.duration.map(|seconds| i64::from(seconds) * 1000),
            title: r.title,
            release_date: r.release_date,
            studio: r.studio.map(|s| s.name),
            tags: r.tags.into_iter().map(|t| t.name).collect(),
            performers: r.performers.into_iter().map(|p| p.performer.name).collect(),
            phashes: r
                .fingerprints
                .into_iter()
                .filter(|f| f.algorithm == "PHASH")
                .filter_map(|f| Some(SceneFingerprint {
                    hash: u64::from_str_radix(&f.hash, 16).ok()?,
                    duration_ms: f.duration.filter(|&s| s > 0)?.checked_mul(1000)?,
                }))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_scene_preview_and_limits_image_hosts() {
        let reply: ReviewResponse = serde_json::from_str(r#"{"data":{"findScene":{"id":"s1","duration":120,"fingerprints":[{"hash":"fe","algorithm":"PHASH","duration":119}],"images":[{"url":"https://cdn.stashdb.org/a.jpg"}]}}}"#).unwrap();
        let scene = reply.data.unwrap().scene.unwrap();
        let candidate = ScrapedScene::from(scene.scene);
        assert_eq!(candidate.duration_ms, Some(120_000));
        assert_eq!(candidate.phashes[0].duration_ms, 119_000);
        assert!(cover_url(Provider::StashDb, &scene.images[0].url).is_some());
        assert!(cover_url(Provider::StashDb, "https://otherstashdb.org/a.jpg").is_none());
        assert!(cover_url(Provider::StashDb, "http://stashdb.org/a.jpg").is_none());
        assert!(cover_url(Provider::FansDb, "https://cdn.fansdb.cc/a.jpg").is_some());
        assert!(cover_url(Provider::FansDb, &scene.images[0].url).is_none());
        assert_ne!(Provider::StashDb.api_key_setting(), Provider::FansDb.api_key_setting());
    }

    #[test]
    fn cancelled_lookup_stops_before_the_request() {
        let client = Client::new(Provider::StashDb, "").unwrap();
        assert!(matches!(client.find_cancellable(&[1], &|| true), Err(Error::Cancelled)));
    }

    #[test]
    fn fingerprint_batches_keep_the_final_partial_batch() {
        let hashes = [0u64; 61];
        let mut sizes = Vec::new();
        let results = Client::query_batches(&hashes, |batch| {
            sizes.push(batch.len());
            Ok(vec![Vec::new(); batch.len()])
        }).unwrap();
        assert_eq!(sizes, [30, 30, 1]);
        assert_eq!(results.len(), hashes.len());
        assert!(Client::query_batches(&[], |_| panic!("Unexpected request")).unwrap().is_empty());
    }

    #[test]
    fn request_starts_are_at_least_1200_ms_apart() {
        let start = Instant::now();
        let mut now = start;
        let mut last = None;
        for i in 0..=50 {
            now += request_delay(last, now);
            assert_eq!(now.duration_since(start), Duration::from_millis(i * 1200));
            last = Some(now);
            now += Duration::from_millis(200);
        }
        let idle = now + Duration::from_secs(90);
        assert_eq!(request_delay(last, idle), Duration::ZERO);
        assert_eq!(request_delay(Some(idle), idle), Duration::from_millis(1200));
    }

    #[test]
    fn parses_a_successful_response_with_one_candidate_per_video() {
        let body = r#"{
            "data": {
                "findScenesBySceneFingerprints": [
                    [{
                        "id": "scene-1",
                        "title": "A Scene",
                        "duration": 121,
                        "release_date": "2020-01-01",
                        "studio": {"name": "Acme"},
                        "tags": [{"name": "tag-a"}],
                        "performers": [{"performer": {"name": "Performer One"}}],
                        "fingerprints": [
                            {"hash": "ff", "algorithm": "PHASH", "duration": 120},
                            {"hash": "de", "algorithm": "PHASH"},
                            {"hash": "ab", "algorithm": "PHASH", "duration": 0},
                            {"hash": "deadbeef", "algorithm": "MD5", "duration": 120}
                        ]
                    }],
                    []
                ]
            }
        }"#;
        assert!(Client::parse_response(body, 3).is_err());
        assert!(Client::parse_response(body, 1).is_err());
        let results = Client::parse_response(body, 2).unwrap();
        assert!(results[1].is_empty());
        let scene = &results[0][0];
        assert_eq!(scene.id, "scene-1");
        assert_eq!(scene.studio.as_deref(), Some("Acme"));
        assert_eq!(scene.tags, vec!["tag-a".to_string()]);
        assert_eq!(scene.performers, vec!["Performer One".to_string()]);
        // Only the PHASH fingerprint survives; the MD5 one is filtered out.
        assert_eq!(scene.duration_ms, Some(121_000));
        assert_eq!(scene.phashes, vec![SceneFingerprint { hash: 0xff, duration_ms: 120_000 }]);
    }

    #[test]
    fn graphql_errors_are_reported_as_an_error_not_empty_data() {
        let body = r#"{"data": null, "errors": [{"message": "invalid api key"}]}"#;
        assert!(matches!(Client::parse_response(body, 1), Err(Error::GraphQl(m)) if m == "invalid api key"));
    }

    #[test]
    fn hash_encodes_lowercase_hex_with_no_padding() {
        // Matches Go's strconv.FormatUint(hash, 16): unpadded, lowercase.
        assert_eq!(format!("{:x}", 255u64), "ff");
        assert_eq!(format!("{:x}", 0u64), "0");
    }
}
