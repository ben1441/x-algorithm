/// DAO-voted scoring weights fetched from the ATTN governance indexer.
///
/// Token holders vote on-chain to adjust how the algorithm weights each action type.
/// This client fetches approved weights with a 60-second TTL and falls back to the
/// protocol defaults on any error, ensuring the pipeline is never blocked.
use serde::Deserialize;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

/// Approved maximum multiplier any single weight can deviate from its default.
/// Prevents governance from being weaponized to fully suppress engagement types.
pub const MAX_WEIGHT_RATIO: f64 = 5.0;

/// Default baseline weights — match the protocol launch configuration.
/// On-chain governance can adjust these within the MAX_WEIGHT_RATIO band.
pub mod defaults {
    pub const FAVORITE: f64 = 0.5;
    pub const REPLY: f64 = 1.0;
    pub const RETWEET: f64 = 0.4;
    pub const PHOTO_EXPAND: f64 = 0.15;
    pub const CLICK: f64 = 0.15;
    pub const PROFILE_CLICK: f64 = 0.3;
    pub const VQV: f64 = 0.6;
    pub const SHARE: f64 = 2.0;
    pub const SHARE_VIA_DM: f64 = 2.5;
    pub const SHARE_VIA_COPY_LINK: f64 = 1.0;
    pub const DWELL: f64 = 0.4;
    pub const QUOTE: f64 = 1.5;
    pub const QUOTED_CLICK: f64 = 0.3;
    pub const CONT_DWELL_TIME: f64 = 0.05;
    pub const FOLLOW_AUTHOR: f64 = 4.0;
    pub const NOT_INTERESTED: f64 = -0.05;
    pub const BLOCK_AUTHOR: f64 = -0.8;
    pub const MUTE_AUTHOR: f64 = -0.3;
    pub const REPORT: f64 = -2.0;
}

#[derive(Clone, Debug, Deserialize)]
pub struct GovernanceWeights {
    #[serde(default = "d_fav")]
    pub favorite: f64,
    #[serde(default = "d_reply")]
    pub reply: f64,
    #[serde(default = "d_retweet")]
    pub retweet: f64,
    #[serde(default = "d_photo_expand")]
    pub photo_expand: f64,
    #[serde(default = "d_click")]
    pub click: f64,
    #[serde(default = "d_profile_click")]
    pub profile_click: f64,
    #[serde(default = "d_vqv")]
    pub vqv: f64,
    #[serde(default = "d_share")]
    pub share: f64,
    #[serde(default = "d_share_dm")]
    pub share_via_dm: f64,
    #[serde(default = "d_share_link")]
    pub share_via_copy_link: f64,
    #[serde(default = "d_dwell")]
    pub dwell: f64,
    #[serde(default = "d_quote")]
    pub quote: f64,
    #[serde(default = "d_quoted_click")]
    pub quoted_click: f64,
    #[serde(default = "d_cont_dwell")]
    pub cont_dwell_time: f64,
    #[serde(default = "d_follow")]
    pub follow_author: f64,
    #[serde(default = "d_not_interested")]
    pub not_interested: f64,
    #[serde(default = "d_block")]
    pub block_author: f64,
    #[serde(default = "d_mute")]
    pub mute_author: f64,
    #[serde(default = "d_report")]
    pub report: f64,
}

fn d_fav() -> f64 { defaults::FAVORITE }
fn d_reply() -> f64 { defaults::REPLY }
fn d_retweet() -> f64 { defaults::RETWEET }
fn d_photo_expand() -> f64 { defaults::PHOTO_EXPAND }
fn d_click() -> f64 { defaults::CLICK }
fn d_profile_click() -> f64 { defaults::PROFILE_CLICK }
fn d_vqv() -> f64 { defaults::VQV }
fn d_share() -> f64 { defaults::SHARE }
fn d_share_dm() -> f64 { defaults::SHARE_VIA_DM }
fn d_share_link() -> f64 { defaults::SHARE_VIA_COPY_LINK }
fn d_dwell() -> f64 { defaults::DWELL }
fn d_quote() -> f64 { defaults::QUOTE }
fn d_quoted_click() -> f64 { defaults::QUOTED_CLICK }
fn d_cont_dwell() -> f64 { defaults::CONT_DWELL_TIME }
fn d_follow() -> f64 { defaults::FOLLOW_AUTHOR }
fn d_not_interested() -> f64 { defaults::NOT_INTERESTED }
fn d_block() -> f64 { defaults::BLOCK_AUTHOR }
fn d_mute() -> f64 { defaults::MUTE_AUTHOR }
fn d_report() -> f64 { defaults::REPORT }

impl Default for GovernanceWeights {
    fn default() -> Self {
        Self {
            favorite: defaults::FAVORITE,
            reply: defaults::REPLY,
            retweet: defaults::RETWEET,
            photo_expand: defaults::PHOTO_EXPAND,
            click: defaults::CLICK,
            profile_click: defaults::PROFILE_CLICK,
            vqv: defaults::VQV,
            share: defaults::SHARE,
            share_via_dm: defaults::SHARE_VIA_DM,
            share_via_copy_link: defaults::SHARE_VIA_COPY_LINK,
            dwell: defaults::DWELL,
            quote: defaults::QUOTE,
            quoted_click: defaults::QUOTED_CLICK,
            cont_dwell_time: defaults::CONT_DWELL_TIME,
            follow_author: defaults::FOLLOW_AUTHOR,
            not_interested: defaults::NOT_INTERESTED,
            block_author: defaults::BLOCK_AUTHOR,
            mute_author: defaults::MUTE_AUTHOR,
            report: defaults::REPORT,
        }
    }
}

impl GovernanceWeights {
    /// Clamp each weight so governance cannot deviate beyond MAX_WEIGHT_RATIO
    /// from the protocol default, preventing coordinated manipulation attacks.
    pub fn clamped(&self) -> Self {
        fn clamp(val: f64, base: f64) -> f64 {
            let lo = if base < 0.0 { base * MAX_WEIGHT_RATIO } else { base / MAX_WEIGHT_RATIO };
            let hi = if base < 0.0 { base / MAX_WEIGHT_RATIO } else { base * MAX_WEIGHT_RATIO };
            val.clamp(lo, hi)
        }
        Self {
            favorite: clamp(self.favorite, defaults::FAVORITE),
            reply: clamp(self.reply, defaults::REPLY),
            retweet: clamp(self.retweet, defaults::RETWEET),
            photo_expand: clamp(self.photo_expand, defaults::PHOTO_EXPAND),
            click: clamp(self.click, defaults::CLICK),
            profile_click: clamp(self.profile_click, defaults::PROFILE_CLICK),
            vqv: clamp(self.vqv, defaults::VQV),
            share: clamp(self.share, defaults::SHARE),
            share_via_dm: clamp(self.share_via_dm, defaults::SHARE_VIA_DM),
            share_via_copy_link: clamp(self.share_via_copy_link, defaults::SHARE_VIA_COPY_LINK),
            dwell: clamp(self.dwell, defaults::DWELL),
            quote: clamp(self.quote, defaults::QUOTE),
            quoted_click: clamp(self.quoted_click, defaults::QUOTED_CLICK),
            cont_dwell_time: clamp(self.cont_dwell_time, defaults::CONT_DWELL_TIME),
            follow_author: clamp(self.follow_author, defaults::FOLLOW_AUTHOR),
            not_interested: clamp(self.not_interested, defaults::NOT_INTERESTED),
            block_author: clamp(self.block_author, defaults::BLOCK_AUTHOR),
            mute_author: clamp(self.mute_author, defaults::MUTE_AUTHOR),
            report: clamp(self.report, defaults::REPORT),
        }
    }
}

struct CachedWeights {
    weights: GovernanceWeights,
    fetched_at: Instant,
}

/// Fetches governance-approved scoring weights from the ATTN indexer with TTL caching.
/// Safe to clone freely — the inner cache is reference-counted.
#[derive(Clone)]
pub struct GovernanceWeightsFetcher {
    cache: Arc<RwLock<CachedWeights>>,
    indexer_base_url: String,
    ttl: Duration,
    http: reqwest::Client,
}

impl GovernanceWeightsFetcher {
    pub fn new(indexer_base_url: String) -> Self {
        let stale = Instant::now()
            .checked_sub(Duration::from_secs(7200))
            .unwrap_or_else(Instant::now);
        Self {
            cache: Arc::new(RwLock::new(CachedWeights {
                weights: GovernanceWeights::default(),
                fetched_at: stale,
            })),
            indexer_base_url,
            ttl: Duration::from_secs(60),
            http: reqwest::Client::builder()
                .timeout(Duration::from_millis(300))
                .build()
                .expect("reqwest client"),
        }
    }

    pub async fn get(&self) -> GovernanceWeights {
        {
            let cache = self.cache.read().await;
            if cache.fetched_at.elapsed() < self.ttl {
                return cache.weights.clone();
            }
        }
        match self.fetch_from_indexer().await {
            Ok(w) => {
                let clamped = w.clamped();
                let mut cache = self.cache.write().await;
                cache.weights = clamped.clone();
                cache.fetched_at = Instant::now();
                clamped
            }
            Err(e) => {
                tracing::warn!(error = %e, "governance weights fetch failed, using cached");
                self.cache.read().await.weights.clone()
            }
        }
    }

    async fn fetch_from_indexer(&self) -> Result<GovernanceWeights, String> {
        let url = format!("{}/v1/governance/active-weights", self.indexer_base_url);
        self.http
            .get(&url)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .json::<GovernanceWeights>()
            .await
            .map_err(|e| e.to_string())
    }
}
