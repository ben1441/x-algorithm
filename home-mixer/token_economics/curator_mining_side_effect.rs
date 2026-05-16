/// Curator mining side effect.
///
/// Tracks which viewer saw which candidates and at what quality score.
/// The ATTN indexer uses this stream to identify "first engagers" — users who
/// interacted with content before it went viral. Curators who correctly predict
/// quality content early earn $ATTN proportional to their prediction lead time
/// and the content's eventual quality score delta.
///
/// Event schema emitted to Kafka:
/// ```json
/// {
///   "viewer_id": 12345,
///   "tweet_id": 67890,
///   "author_id": 11111,
///   "quality_score": 0.72,
///   "position": 3,
///   "in_network": false,
///   "served_at_ms": 1716850000000
/// }
/// ```
use crate::models::candidate::PostCandidate;
use crate::models::query::ScoredPostsQuery;
use serde::Serialize;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tonic::async_trait;
use xai_candidate_pipeline::side_effect::{SideEffect, SideEffectInput};

pub const CURATOR_MINING_KAFKA_TOPIC: &str = "attn.curator_mining.v1";

/// Fraction of selected candidates for which we emit curator events.
/// Capped to reduce Kafka write amplification — top positions matter most.
const MAX_CURATOR_EVENTS_PER_REQUEST: usize = 20;

#[derive(Debug, Serialize)]
struct CuratorMiningEvent {
    viewer_id: i64,
    tweet_id: u64,
    author_id: u64,
    quality_score: f64,
    position: usize,
    in_network: bool,
    served_at_ms: u64,
}

#[async_trait]
pub trait CuratorMiningPublisher: Send + Sync {
    async fn publish_batch(&self, topic: &str, events: Vec<Vec<u8>>) -> Result<(), String>;
}

pub struct KafkaCuratorMiningPublisher {
    kafka_client: Arc<dyn crate::clients::kafka_publisher_client::KafkaPublisherClient>,
}

impl KafkaCuratorMiningPublisher {
    pub fn new(
        kafka_client: Arc<dyn crate::clients::kafka_publisher_client::KafkaPublisherClient>,
    ) -> Self {
        Self { kafka_client }
    }
}

#[async_trait]
impl CuratorMiningPublisher for KafkaCuratorMiningPublisher {
    async fn publish_batch(&self, _topic: &str, events: Vec<Vec<u8>>) -> Result<(), String> {
        for payload in events {
            self.kafka_client
                .send(&payload)
                .await
                .map_err(|e| format!("Kafka publish error: {e}"))?;
        }
        Ok(())
    }
}

pub struct MockCuratorMiningPublisher;

#[async_trait]
impl CuratorMiningPublisher for MockCuratorMiningPublisher {
    async fn publish_batch(&self, _topic: &str, _events: Vec<Vec<u8>>) -> Result<(), String> {
        Ok(())
    }
}

pub struct CuratorMiningSideEffect {
    publisher: Arc<dyn CuratorMiningPublisher>,
}

impl CuratorMiningSideEffect {
    pub fn new(publisher: Arc<dyn CuratorMiningPublisher>) -> Self {
        Self { publisher }
    }

    pub fn mock() -> Self {
        Self::new(Arc::new(MockCuratorMiningPublisher))
    }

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
        raw.clamp(0.0, 1.0)
    }
}

#[async_trait]
impl SideEffect<ScoredPostsQuery, PostCandidate> for CuratorMiningSideEffect {
    async fn side_effect(
        &self,
        input: Arc<SideEffectInput<ScoredPostsQuery, PostCandidate>>,
    ) -> Result<(), String> {
        let served_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let events: Vec<Vec<u8>> = input
            .selected_candidates
            .iter()
            .enumerate()
            .take(MAX_CURATOR_EVENTS_PER_REQUEST)
            .filter_map(|(position, c)| {
                let event = CuratorMiningEvent {
                    viewer_id: input.query.user_id,
                    tweet_id: c.tweet_id,
                    author_id: c.author_id,
                    quality_score: Self::quality_score(c),
                    position,
                    in_network: c.in_network.unwrap_or(false),
                    served_at_ms,
                };
                serde_json::to_vec(&event).ok()
            })
            .collect();

        if events.is_empty() {
            return Ok(());
        }

        self.publisher
            .publish_batch(CURATOR_MINING_KAFKA_TOPIC, events)
            .await
    }
}
