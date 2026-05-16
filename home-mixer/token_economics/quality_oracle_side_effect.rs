/// Quality oracle side effect.
///
/// Publishes per-post ATTN quality scores to the ATTN indexer, which aggregates
/// them into time-weighted averages and periodically archives batches to Solana.
/// The on-chain record is the authoritative source for creator reward calculations.
///
/// Quality score = Phoenix engagement predictions → Sybil-weighted linear combination
/// Authenticity multiplier = dwell/like ratio (suppresses bot-inflated scores)
/// Published as a u64 scaled by 1e9 for on-chain integer arithmetic.
///
/// The indexer signs each batch with its Ed25519 oracle keypair so the Solana
/// program can verify provenance before distributing creator rewards.
use crate::models::candidate::PostCandidate;
use crate::models::query::ScoredPostsQuery;
use serde::Serialize;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tonic::async_trait;
use xai_candidate_pipeline::component_library::utils::is_prod;
use xai_candidate_pipeline::side_effect::{SideEffect, SideEffectInput};

/// Top-N candidates whose quality scores are published to the oracle.
/// Higher-ranked posts have more robust quality estimates.
const MAX_ORACLE_POSTS_PER_REQUEST: usize = 50;

/// Fixed-point scale for on-chain storage (1e9 gives nanosecond-scale precision).
const QUALITY_SCALE: f64 = 1_000_000_000.0;

#[derive(Debug, Serialize)]
struct QualityScoreRecord {
    tweet_id: u64,
    author_id: u64,
    quality_score_fixed: u64,
    impression_count: u32,
    timestamp_ms: u64,
}

#[derive(Debug, Serialize)]
struct QualityOracleBatch {
    viewer_id: i64,
    records: Vec<QualityScoreRecord>,
    timestamp_ms: u64,
}

#[async_trait]
pub trait OraclePublisher: Send + Sync {
    async fn publish(&self, batch: &[u8]) -> Result<(), String>;
}

pub struct HttpOraclePublisher {
    indexer_base_url: String,
    http: reqwest::Client,
}

impl HttpOraclePublisher {
    pub fn new(indexer_base_url: String) -> Self {
        Self {
            indexer_base_url,
            http: reqwest::Client::builder()
                .timeout(Duration::from_millis(500))
                .build()
                .expect("reqwest client"),
        }
    }
}

#[async_trait]
impl OraclePublisher for HttpOraclePublisher {
    async fn publish(&self, batch: &[u8]) -> Result<(), String> {
        let url = format!("{}/v1/oracle/quality-scores", self.indexer_base_url);
        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .body(batch.to_vec())
            .send()
            .await
            .map_err(|e| e.to_string())?;

        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("Oracle publish HTTP {}", resp.status()))
        }
    }
}

pub struct MockOraclePublisher;

#[async_trait]
impl OraclePublisher for MockOraclePublisher {
    async fn publish(&self, _batch: &[u8]) -> Result<(), String> {
        Ok(())
    }
}

pub struct QualityOracleSideEffect {
    publisher: Arc<dyn OraclePublisher>,
}

impl QualityOracleSideEffect {
    pub fn new(publisher: Arc<dyn OraclePublisher>) -> Self {
        Self { publisher }
    }

    pub fn prod(indexer_base_url: String) -> Self {
        Self::new(Arc::new(HttpOraclePublisher::new(indexer_base_url)))
    }

    pub fn mock() -> Self {
        Self::new(Arc::new(MockOraclePublisher))
    }

    /// Compute ATTN quality score for a candidate.
    ///
    /// Weights are calibrated so that high-signal actions (share, follow, quote)
    /// dominate. The authenticity multiplier penalises bot-like engagement patterns
    /// where likes are high relative to dwell time.
    fn quality_score(c: &PostCandidate) -> f64 {
        let s = &c.phoenix_scores;
        let raw = s.favorite_score.unwrap_or(0.0) * 0.5
            + s.reply_score.unwrap_or(0.0) * 1.0
            + s.retweet_score.unwrap_or(0.0) * 0.4
            + s.share_score.unwrap_or(0.0) * 2.0
            + s.share_via_dm_score.unwrap_or(0.0) * 2.5
            + s.dwell_score.unwrap_or(0.0) * 0.4
            + s.quote_score.unwrap_or(0.0) * 1.5
            + s.follow_author_score.unwrap_or(0.0) * 4.0
            + s.not_interested_score.unwrap_or(0.0) * (-0.05)
            + s.block_author_score.unwrap_or(0.0) * (-0.8)
            + s.mute_author_score.unwrap_or(0.0) * (-0.3)
            + s.report_score.unwrap_or(0.0) * (-2.0);

        // Bots like without dwelling; this ratio suppresses their quality score.
        let like = s.favorite_score.unwrap_or(0.0).max(1e-6);
        let dwell = s.dwell_score.unwrap_or(0.0);
        let authenticity = (dwell / like).min(1.0);

        (raw * authenticity).clamp(0.0, 1.0)
    }

    fn to_fixed_point(score: f64) -> u64 {
        (score * QUALITY_SCALE) as u64
    }
}

#[async_trait]
impl SideEffect<ScoredPostsQuery, PostCandidate> for QualityOracleSideEffect {
    fn enable(&self, _query: Arc<ScoredPostsQuery>) -> bool {
        is_prod()
    }

    async fn side_effect(
        &self,
        input: Arc<SideEffectInput<ScoredPostsQuery, PostCandidate>>,
    ) -> Result<(), String> {
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let records: Vec<QualityScoreRecord> = input
            .selected_candidates
            .iter()
            .take(MAX_ORACLE_POSTS_PER_REQUEST)
            .map(|c| QualityScoreRecord {
                tweet_id: c.tweet_id,
                author_id: c.author_id,
                quality_score_fixed: Self::to_fixed_point(Self::quality_score(c)),
                impression_count: 1,
                timestamp_ms,
            })
            .collect();

        if records.is_empty() {
            return Ok(());
        }

        let batch = QualityOracleBatch {
            viewer_id: input.query.user_id,
            records,
            timestamp_ms,
        };

        let payload = serde_json::to_vec(&batch)
            .map_err(|e| format!("Oracle serialization error: {e}"))?;

        self.publisher.publish(&payload).await
    }
}
