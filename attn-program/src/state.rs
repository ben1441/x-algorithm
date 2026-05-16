use anchor_lang::prelude::*;

// ─── Creator staking ────────────────────────────────────────────────────────

/// Staking account for a single creator.
/// PDA seeds: ["creator_stake", creator.key()]
#[account]
#[derive(Default)]
pub struct CreatorStake {
    /// The creator's wallet pubkey.
    pub creator: Pubkey,
    /// Amount of ATTN locked, in token base units (6 decimals).
    pub staked_amount: u64,
    /// Unix timestamp when the stake was last modified.
    pub staked_at: i64,
    /// Minimum lockup duration in seconds (default: 30 days).
    pub lockup_seconds: i64,
    /// Cumulative quality score × impressions, used to compute pending rewards.
    pub accumulated_quality: u64,
    /// Last epoch for which rewards were claimed.
    pub last_claimed_epoch: u64,
    pub bump: u8,
}

impl CreatorStake {
    pub const LEN: usize = 8 + 32 + 8 + 8 + 8 + 8 + 8 + 1;

    pub fn stake_tier(&self) -> StakeTier {
        match self.staked_amount {
            x if x >= 10_000_000_000 => StakeTier::Gold,   // 10 000 ATTN
            x if x >= 1_000_000_000 => StakeTier::Silver,  //  1 000 ATTN
            x if x >= 100_000_000 => StakeTier::Bronze,    //    100 ATTN
            _ => StakeTier::None,
        }
    }

    pub fn is_unlocked(&self, now: i64) -> bool {
        now >= self.staked_at + self.lockup_seconds
    }
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum StakeTier {
    None,
    Bronze,
    Silver,
    Gold,
}

// ─── Curator mining ──────────────────────────────────────────────────────────

/// Records a curator's early-engagement claim for a single tweet.
/// PDA seeds: ["curator_claim", curator.key(), tweet_id.to_le_bytes()]
#[account]
#[derive(Default)]
pub struct CuratorClaim {
    pub curator: Pubkey,
    pub tweet_id: u64,
    /// Quality score at time of first engagement (fixed-point, scaled 1e9).
    pub initial_quality_fixed: u64,
    /// Quality score at reward claim time — reward is proportional to the delta.
    pub final_quality_fixed: u64,
    /// Unix timestamp of first engagement (off-chain oracle attests this).
    pub engaged_at: i64,
    /// Whether rewards have already been distributed.
    pub claimed: bool,
    pub bump: u8,
}

impl CuratorClaim {
    pub const LEN: usize = 8 + 32 + 8 + 8 + 8 + 8 + 1 + 1;

    /// Reward = quality_delta × CURATOR_BASE_REWARD_LAMPORTS
    /// Capped so no single claim exceeds MAX_CURATOR_REWARD.
    pub fn compute_reward(&self) -> u64 {
        const CURATOR_BASE_REWARD: u64 = 1_000; // base units per 0.1 quality delta
        const MAX_CURATOR_REWARD: u64 = 10_000_000_000; // 10 000 ATTN

        if self.final_quality_fixed <= self.initial_quality_fixed {
            return 0;
        }
        let delta = self.final_quality_fixed - self.initial_quality_fixed;
        let reward = (delta as u128 * CURATOR_BASE_REWARD as u128 / 1_000_000_000) as u64;
        reward.min(MAX_CURATOR_REWARD)
    }
}

// ─── Quality oracle ──────────────────────────────────────────────────────────

/// On-chain record of the most recent quality score for a tweet.
/// PDA seeds: ["quality_score", tweet_id.to_le_bytes()]
#[account]
#[derive(Default)]
pub struct QualityScore {
    pub tweet_id: u64,
    pub author_id: u64,
    /// ATTN quality score fixed-point (scale 1e9), time-weighted average.
    pub score_fixed: u64,
    /// Total impressions used in the time-weighted average.
    pub impression_count: u64,
    /// Last time this account was updated (Unix seconds).
    pub updated_at: i64,
    pub bump: u8,
}

impl QualityScore {
    pub const LEN: usize = 8 + 8 + 8 + 8 + 8 + 8 + 1;

    /// Update with an exponential moving average (alpha = 0.1).
    pub fn update_ema(&mut self, new_score: u64, new_impressions: u32, now: i64) {
        const ALPHA_NUM: u64 = 1;
        const ALPHA_DEN: u64 = 10;
        if self.impression_count == 0 {
            self.score_fixed = new_score;
        } else {
            // EMA: score = alpha * new + (1 - alpha) * old
            self.score_fixed = (ALPHA_NUM * new_score + (ALPHA_DEN - ALPHA_NUM) * self.score_fixed)
                / ALPHA_DEN;
        }
        self.impression_count = self.impression_count.saturating_add(new_impressions as u64);
        self.updated_at = now;
    }
}

// ─── Governance ──────────────────────────────────────────────────────────────

/// A weight-change proposal, voteable by ATTN holders.
/// PDA seeds: ["proposal", proposal_id.to_le_bytes()]
#[account]
pub struct GovernanceProposal {
    pub proposal_id: u64,
    pub proposer: Pubkey,
    /// JSON-encoded weight changes, e.g. `{"reply": 1.2, "share_via_dm": 3.0}`.
    /// Max 512 bytes — full weight set is 19 × f64 × "key" < 512B.
    pub payload: [u8; 512],
    pub payload_len: u16,
    pub votes_for: u64,
    pub votes_against: u64,
    /// Voting opens at this Unix timestamp.
    pub vote_start: i64,
    /// Voting closes at this Unix timestamp (vote_start + VOTING_PERIOD_SECS).
    pub vote_end: i64,
    /// After vote_end + TIMELOCK_SECS, the proposal can be executed.
    pub execution_after: i64,
    pub status: ProposalStatus,
    pub bump: u8,
}

impl GovernanceProposal {
    pub const LEN: usize = 8 + 8 + 32 + 512 + 2 + 8 + 8 + 8 + 8 + 8 + 1 + 1;

    /// 7-day voting window.
    pub const VOTING_PERIOD_SECS: i64 = 7 * 24 * 3600;
    /// 2-day timelock before execution.
    pub const TIMELOCK_SECS: i64 = 2 * 24 * 3600;
    /// 5% of circulating supply (represented as basis points of total_supply_votes).
    pub const QUORUM_BPS: u64 = 500;
    /// 60% approval required.
    pub const APPROVAL_BPS: u64 = 6000;

    pub fn is_quorum_met(&self, total_supply_votes: u64) -> bool {
        let total_votes = self.votes_for + self.votes_against;
        total_votes * 10_000 >= total_supply_votes * Self::QUORUM_BPS
    }

    pub fn is_approved(&self) -> bool {
        let total_votes = self.votes_for + self.votes_against;
        if total_votes == 0 {
            return false;
        }
        self.votes_for * 10_000 >= total_votes * Self::APPROVAL_BPS
    }
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProposalStatus {
    Active,
    Passed,
    Rejected,
    Executed,
    Cancelled,
}

/// Tracks a single voter's participation in a proposal.
/// PDA seeds: ["vote", proposal.key(), voter.key()]
#[account]
#[derive(Default)]
pub struct VoteRecord {
    pub voter: Pubkey,
    pub proposal: Pubkey,
    pub vote_weight: u64,
    pub vote_for: bool,
    pub bump: u8,
}

impl VoteRecord {
    pub const LEN: usize = 8 + 32 + 32 + 8 + 1 + 1;
}

/// Active governance weights — updated whenever a proposal is executed.
/// PDA seeds: ["active_weights"]
#[account]
pub struct ActiveWeights {
    pub favorite: u64,       // fixed-point × 1e9
    pub reply: u64,
    pub retweet: u64,
    pub photo_expand: u64,
    pub click: u64,
    pub profile_click: u64,
    pub vqv: u64,
    pub share: u64,
    pub share_via_dm: u64,
    pub share_via_copy_link: u64,
    pub dwell: u64,
    pub quote: u64,
    pub quoted_click: u64,
    pub cont_dwell_time: u64,
    pub follow_author: u64,
    pub not_interested: i64, // signed for negative weights
    pub block_author: i64,
    pub mute_author: i64,
    pub report: i64,
    pub last_updated: i64,
    pub bump: u8,
}

impl Default for ActiveWeights {
    fn default() -> Self {
        const SCALE: u64 = 1_000_000_000;
        Self {
            favorite: (0.5 * SCALE as f64) as u64,
            reply: (1.0 * SCALE as f64) as u64,
            retweet: (0.4 * SCALE as f64) as u64,
            photo_expand: (0.15 * SCALE as f64) as u64,
            click: (0.15 * SCALE as f64) as u64,
            profile_click: (0.3 * SCALE as f64) as u64,
            vqv: (0.6 * SCALE as f64) as u64,
            share: (2.0 * SCALE as f64) as u64,
            share_via_dm: (2.5 * SCALE as f64) as u64,
            share_via_copy_link: (1.0 * SCALE as f64) as u64,
            dwell: (0.4 * SCALE as f64) as u64,
            quote: (1.5 * SCALE as f64) as u64,
            quoted_click: (0.3 * SCALE as f64) as u64,
            cont_dwell_time: (0.05 * SCALE as f64) as u64,
            follow_author: (4.0 * SCALE as f64) as u64,
            not_interested: (-0.05 * SCALE as f64) as i64,
            block_author: (-0.8 * SCALE as f64) as i64,
            mute_author: (-0.3 * SCALE as f64) as i64,
            report: (-2.0 * SCALE as f64) as i64,
            last_updated: 0,
            bump: 0,
        }
    }
}

impl ActiveWeights {
    pub const LEN: usize = 8 + (15 * 8) + (4 * 8) + 8 + 1; // approx
}

// ─── Global protocol state ────────────────────────────────────────────────────

/// Singleton account holding protocol-wide configuration.
/// PDA seeds: ["global_state"]
#[account]
pub struct GlobalState {
    pub authority: Pubkey,
    pub oracle: Pubkey,
    pub attn_mint: Pubkey,
    pub reward_vault: Pubkey,
    pub next_proposal_id: u64,
    pub total_staked: u64,
    pub total_supply: u64,
    pub default_lockup_seconds: i64,
    pub bump: u8,
}

impl GlobalState {
    pub const LEN: usize = 8 + 32 + 32 + 32 + 32 + 8 + 8 + 8 + 8 + 1;
    pub const DEFAULT_LOCKUP: i64 = 30 * 24 * 3600; // 30 days
}
