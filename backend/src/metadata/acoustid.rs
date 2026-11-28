// SPDX-License-Identifier: AGPL-3.0-or-later
//! AcoustID: which MusicBrainz recordings a fingerprint belongs to — the one
//! way to identify a song whose tags and file name say nothing ("Track 01").
//!
//! Off unless the operator sets their own application key (`ACOUSTID__API_KEY`,
//! from acoustid.org/new-application). The key and the fingerprint go in a POST
//! body, never in a URL that a proxy or a log would keep. AcoustID asks for at
//! most three requests a second; lookups are counted per month, and an optional
//! monthly limit stops them before a plan's quota does.

use crate::app::config::AcoustidConfig;
use serde::Deserialize;
use sqlx::PgPool;
use std::time::{Duration, Instant};

const DEFAULT_BASE: &str = "https://api.acoustid.org";
/// Three requests a second, AcoustID's limit per application.
const SPACING: Duration = Duration::from_millis(340);
/// A match below this is a different recording more often than not.
pub const MIN_SCORE: f32 = 0.5;

static LAST: tokio::sync::Mutex<Option<Instant>> = tokio::sync::Mutex::const_new(None);

pub struct AcoustId {
    http: reqwest::Client,
    base: String,
    key: String,
    monthly_limit: Option<i64>,
}

/// One AcoustID track: a score for how well the fingerprint matched it, and the
/// MusicBrainz recordings linked to it (often one, sometimes a few versions, and
/// now and then other songs of the same record).
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub score: f32,
    pub recordings: Vec<Recording>,
}

/// A MusicBrainz recording as AcoustID names it, with the title and length that
/// tell several apart.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Recording {
    pub id: String,
    pub title: Option<String>,
    pub duration_ms: Option<u64>,
}

impl AcoustId {
    pub fn from_config(config: &AcoustidConfig) -> Option<Self> {
        let key = config.api_key.as_deref().map(str::trim).filter(|k| !k.is_empty())?;
        let http = reqwest::Client::builder()
            .user_agent(format!("own.audio-server/{} ( https://github.com/own-audio/server )", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .build()
            .ok()?;
        Some(Self {
            http,
            base: config.base_url.clone().unwrap_or_else(|| DEFAULT_BASE.into()).trim_end_matches('/').into(),
            key: key.into(),
            monthly_limit: config.monthly_limit,
        })
    }

    /// The best matches for a fingerprint, best first; empty when nothing
    /// matched or this month's limit is reached.
    pub async fn lookup(&self, pool: &PgPool, fingerprint: &str, duration_secs: i32) -> anyhow::Result<Vec<Match>> {
        if !crate::db::identify::count_acoustid_lookup(pool, self.monthly_limit).await? {
            return Ok(Vec::new());
        }
        self.request(fingerprint, duration_secs).await
    }

    async fn request(&self, fingerprint: &str, duration_secs: i32) -> anyhow::Result<Vec<Match>> {
        {
            let mut last = LAST.lock().await;
            if let Some(at) = *last {
                let wait = SPACING.saturating_sub(at.elapsed());
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }
            }
            *last = Some(Instant::now());
        }
        let duration = duration_secs.to_string();
        let response = self
            .http
            .post(format!("{}/v2/lookup", self.base))
            .form(&[("client", self.key.as_str()), ("duration", &duration), ("fingerprint", fingerprint), ("meta", "recordings")])
            .send()
            .await?;
        let status = response.status();
        let answer: Answer = response.json().await?;
        // AcoustID says what is wrong ("invalid API key") in the body of a 400; the log
        // should say it too. The message never repeats the key.
        if let Some(e) = answer.error.as_ref().filter(|_| answer.status != "ok") {
            anyhow::bail!("AcoustID {status}: {} (code {})", e.message, e.code);
        }
        Ok(matches(answer))
    }
}

#[derive(Deserialize)]
struct Answer {
    status: String,
    #[serde(default)]
    results: Vec<Result>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct ApiError {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Result {
    score: f32,
    #[serde(default)]
    recordings: Vec<RecordingAnswer>,
}

#[derive(Deserialize)]
struct RecordingAnswer {
    id: String,
    #[serde(default)]
    title: Option<String>,
    /// Seconds, with a fraction.
    #[serde(default)]
    duration: Option<f64>,
}

fn matches(answer: Answer) -> Vec<Match> {
    if answer.status != "ok" {
        return Vec::new();
    }
    let mut out: Vec<Match> = answer
        .results
        .into_iter()
        .filter(|r| r.score >= MIN_SCORE && !r.recordings.is_empty())
        .map(|r| Match {
            score: r.score,
            recordings: r
                .recordings
                .into_iter()
                .map(|x| Recording { id: x.id, title: x.title, duration_ms: x.duration.map(|d| (d * 1000.0).round() as u64) })
                .collect(),
        })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_answer_best_first_and_drops_weak_or_empty_results() {
        let answer: Answer = serde_json::from_str(
            r#"{"status":"ok","results":[
                {"id":"a","score":0.62,"recordings":[{"id":"r2"}]},
                {"id":"b","score":0.97,"recordings":[{"id":"r1","title":"Sick Boy","duration":134.0},{"id":"r1b"}]},
                {"id":"c","score":0.99},
                {"id":"d","score":0.3,"recordings":[{"id":"r3"}]}]}"#,
        )
        .unwrap();
        let m = matches(answer);
        assert_eq!(m.len(), 2);
        let ids = |m: &Match| m.recordings.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&m[0]), vec!["r1", "r1b"]);
        assert_eq!((m[0].recordings[0].title.as_deref(), m[0].recordings[0].duration_ms), (Some("Sick Boy"), Some(134_000)));
        assert_eq!(ids(&m[1]), vec!["r2"]);
        let error: Answer = serde_json::from_str(r#"{"status":"error","error":{"code":4,"message":"invalid API key"}}"#).unwrap();
        assert!(matches(error).is_empty());
    }

    #[tokio::test]
    async fn the_key_and_the_fingerprint_go_in_the_body_not_the_url() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let mut got = Vec::new();
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len: usize = text
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                        .unwrap_or(0);
                    if got.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let body = r#"{"status":"ok","results":[{"id":"t","score":0.93,"recordings":[{"id":"rec"}]}]}"#;
            let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}", body.len());
            sock.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8(got).unwrap()
        });
        let config = AcoustidConfig { api_key: Some("secret-key".into()), base_url: Some(format!("http://{addr}")), monthly_limit: None };
        let found = AcoustId::from_config(&config).unwrap().request("AQADtFKo", 245).await.unwrap();
        assert_eq!(found, vec![Match { score: 0.93, recordings: vec![Recording { id: "rec".into(), ..Default::default() }] }]);
        let request = server.await.unwrap();
        let first_line = request.lines().next().unwrap();
        assert_eq!(first_line, "POST /v2/lookup HTTP/1.1");
        assert!(request.contains("client=secret-key") && request.contains("fingerprint=AQADtFKo") && request.contains("duration=245"));
    }

    #[tokio::test]
    async fn acoustids_own_message_explains_a_refusal() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = sock.read(&mut buf).await.unwrap();
            let body = r#"{"error": {"code": 4, "message": "invalid API key"}, "status": "error"}"#;
            let reply = format!("HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            sock.write_all(reply.as_bytes()).await.unwrap();
        });
        let config = AcoustidConfig { api_key: Some("wrong".into()), base_url: Some(format!("http://{addr}")), monthly_limit: None };
        let e = AcoustId::from_config(&config).unwrap().request("AQAD", 200).await.unwrap_err().to_string();
        assert!(e.contains("invalid API key") && e.contains("code 4") && !e.contains("wrong"), "{e}");
    }

    #[test]
    fn off_without_a_key() {
        assert!(AcoustId::from_config(&AcoustidConfig::default()).is_none());
        let blank = AcoustidConfig { api_key: Some("  ".into()), ..Default::default() };
        assert!(AcoustId::from_config(&blank).is_none());
    }
}
