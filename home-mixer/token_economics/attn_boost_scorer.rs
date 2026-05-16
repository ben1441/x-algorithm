/// Creator stake boost scorer.
///
/// Creators who lock $ATTN tokens earn a ranking multiplier that amplifies their
/// content's final score. The boost is gated behind a minimum quality floor computed
/// from Phoenix predictions — bots and low-quality content cannot benefit regardless
/// of stake size. This prevents the token from being weaponized for spam amplification.
///
/// Multiplier tiers (applied to candidate.score after RankingScorer):
///   No stake      → 1.00x
///   Bronze  ≥  100 ATTN → 1.10x
///   Silver  ≥ 1 000 ATTN → 1.25x
///   Gold    ≥ 10 000 ATTN → 1.50x
use crate::models::candidate::PostCandidate;
use crate::models::query::ScoredPostsQuery;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tonic::async_trait;
use xai_candidate_pipeline::scorer::Scorer;

const BRONZE_THRESHOLD: u64 = 100;
const SILVER_THRESHOLD: u64 = 1_000;
const GOLD_THRESHOLD: u64 = 10_000;

const BRONZE_MULTIPLIER: f64 = 1.10;
const SILVER_MULTIPLIER: f64 = 1.25;
const GOLD_MULTIPLIER: f64 = 1.50;

/// Minimum ATTN quality score (0-1) a candidate must reach before the stake boost
/// is applied. Computed from Phoenix engagement predictions.
const QUALITY_FLOOR: f64 = 0.05;

/// Minimum dwell/like ratio to pass the authenticity check.
/// Organic users dwell on content they like; bots typically do not.
const MIN_AUTHENTICITY_RATIO: f64 = 0.3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StakeTier {
    None,
    Bronze,
    Silver,
    Gold,
}

impl StakeTier {
    fn from_balance(attn_balance: u64) -> Self {
        if attn_balance >= GOLD_THRESHOLD {
            StakeTier::Gold
        } else if attn_balance >= SILVER_THRESHOLD {
            StakeTier::Silver
        } else if attn_balance >= BRONZE_THRESHOLD {
            StakeTier::Bronze
        } else {
            StakeTier::None
        }
    }

    fn multiplier(self) -> f64 {
        match self {
            StakeTier::None => 1.0,
            StakeTier::Bronze => BRONZE_MULTIPLIER,
            StakeTier::Silver => SILVER_MULTIPLIER,
            StakeTier::Gold => GOLD_MULTIPLIER,
        }
    }
}

#[async_trait]
pub trait AttnStakeClient: Send + Sync {
    /// Batch-fetch staked ATTN balances for a set of author IDs.
    /// Returns only the authors that have non-zero stakes.
    async fn get_stakes(&self, author_ids: &[u64]) -> Result<HashMap<u64, u64>, String>;
}

/// HTTP client backed by the ATTN indexer service.
pub struct ProdAttnStakeClient {
    base_url: String,
    http: reqwest::Client,
}

impl ProdAttnStakeClient {
    pub fn new(base_url: String) -> Self {
        Self {
            base_url,
            http: reqwest::Client::builder()
                .timeout(Duration::from_millis(150))
                .build()
                .expect("reqwest client"),
        }
    }
}

#[async_trait]
impl AttnStakeClient for ProdAttnStakeClient {
    async fn get_stakes(&self, author_ids: &[u64]) -> Result<HashMap<u64, u64>, String> {
        if author_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids_csv: String = author_ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let url = format!("{}/v1/stakes/batch?author_ids={}", self.base_url, ids_csv);
        self.http
            .get(&url)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .json::<HashMap<u64, u64>>()
            .await
            .map_err(|e| e.to_string())
    }
}

pub struct MockAttnStakeClient;

#[async_trait]
impl AttnStakeClient for MockAttnStakeClient {
    async fn get_stakes(&self, _author_ids: &[u64]) -> Result<HashMap<u64, u64>, String> {
        Ok(HashMap::new())
    }
}

pub struct AttnBoostScorer {
    stake_client: Arc<dyn AttnStakeClient>,
}

impl AttnBoostScorer {
    pub fn new(stake_client: Arc<dyn AttnStakeClient>) -> Self {
        Self { stake_client }
    }

    pub fn prod(indexer_base_url: String) -> Self {
        Self::new(Arc::new(ProdAttnStakeClient::new(indexer_base_url)))
    }

    pub fn mock() -> Self {
        Self::new(Arc::new(MockAttnStakeClient))
    }

    /// ATTN quality score in [0, 1] derived from Phoenix engagement predictions.
    /// Weights reflect genuine user intent — shares and follows are high-signal,
    /// likes alone are low-signal (easily gamed by bots).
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

        // Authenticity: bots like but don't dwell — suppress their boost eligibility.
        let like = s.favorite_score.unwrap_or(0.0).max(1e-6);
        let dwell = s.dwell_score.unwrap_or(0.0);
        let authenticity = (dwell / like).min(1.0);

        (raw * authenticity).clamp(0.0, 1.0)
    }

    fn passes_quality_floor(c: &PostCandidate) -> bool {
        let s = &c.phoenix_scores;
        let like = s.favorite_score.unwrap_or(0.0).max(1e-6);
        let dwell = s.dwell_score.unwrap_or(0.0);
        let authenticity_ok = (dwell / like) >= MIN_AUTHENTICITY_RATIO;
        Self::quality_score(c) >= QUALITY_FLOOR && authenticity_ok
    }
}

#[async_trait]
impl Scorer<ScoredPostsQuery, PostCandidate> for AttnBoostScorer {
    fn enable(&self, _query: &ScoredPostsQuery) -> bool {
        true
    }

    async fn score(
        &self,
        _query: &ScoredPostsQuery,
        candidates: &[PostCandidate],
    ) -> Vec<Result<PostCandidate, String>> {
        let unique_author_ids: Vec<u64> = {
            let mut seen = std::collections::HashSet::new();
            candidates
                .iter()
                .map(|c| c.author_id)
                .filter(|id| seen.insert(*id))
                .collect()
        };

        let stakes = match self.stake_client.get_stakes(&unique_author_ids).await {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "ATTN stake fetch failed, skipping boost");
                HashMap::new()
            }
        };

        candidates
            .iter()
            .map(|c| {
                let tier = stakes
                    .get(&c.author_id)
                    .copied()
                    .map(StakeTier::from_balance)
                    .unwrap_or(StakeTier::None);

                let boosted_score = if tier != StakeTier::None && Self::passes_quality_floor(c) {
                    c.score.map(|s| s * tier.multiplier())
                } else {
                    c.score
                };

                Ok(PostCandidate {
                    score: boosted_score,
                    ..Default::default()
                })
            })
            .collect()
    }

    fn update(&self, candidate: &mut PostCandidate, scored: PostCandidate) {
        candidate.score = scored.score;
    }
}
