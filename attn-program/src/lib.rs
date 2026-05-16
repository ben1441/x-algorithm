/// $ATTN — The Attention Protocol
///
/// A decentralized attention economy built on top of X's open-source ranking algorithm.
///
/// Four pillars:
///   1. Creator Quality Mining — Phoenix ML scores determine $ATTN emissions.
///   2. Curator Early Signal Rewards — First engagers on viral content earn $ATTN.
///   3. Creator Stake Boost — Lock $ATTN for a ranking multiplier (gated by quality floor).
///   4. DAO Governance — Token holders vote on the 19 scoring weights that control what
///      gets amplified on every platform using this algorithm.
///
/// Program ID: AttnHt7rMCFWBFPGqBqhQEVXN6TJvJHdJVCMdpBx2GPZ
use anchor_lang::prelude::*;

pub mod errors;
pub mod instructions;
pub mod state;

use instructions::curator::*;
use instructions::governance::*;
use instructions::stake::*;

declare_id!("AttnHt7rMCFWBFPGqBqhQEVXN6TJvJHdJVCMdpBx2GPZ");

#[program]
pub mod attn_program {
    use super::*;

    // ─── Protocol initialisation ─────────────────────────────────────────────

    pub fn initialize(
        ctx: Context<Initialize>,
        total_supply: u64,
    ) -> Result<()> {
        let global = &mut ctx.accounts.global_state;
        global.authority = ctx.accounts.authority.key();
        global.oracle = ctx.accounts.oracle.key();
        global.attn_mint = ctx.accounts.attn_mint.key();
        global.reward_vault = ctx.accounts.reward_vault.key();
        global.next_proposal_id = 0;
        global.total_staked = 0;
        global.total_supply = total_supply;
        global.default_lockup_seconds = crate::state::GlobalState::DEFAULT_LOCKUP;
        global.bump = ctx.bumps.global_state;
        Ok(())
    }

    // ─── Creator staking ─────────────────────────────────────────────────────

    /// Lock $ATTN to earn a ranking boost multiplier in the algorithm.
    /// Boost tiers: Bronze (≥100) → 1.10×, Silver (≥1 000) → 1.25×, Gold (≥10 000) → 1.50×.
    /// A minimum content quality score is required before the boost activates —
    /// low-quality or bot-generated content cannot benefit regardless of stake.
    pub fn stake(ctx: Context<Stake>, amount: u64) -> Result<()> {
        instructions::stake::stake(ctx, amount)
    }

    /// Withdraw staked $ATTN after the 30-day lockup period expires.
    pub fn unstake(ctx: Context<Unstake>, amount: u64) -> Result<()> {
        instructions::stake::unstake(ctx, amount)
    }

    /// Claim creator rewards for an epoch, verified by oracle signature.
    /// Reward = quality_score × impressions × EMISSION_RATE (computed off-chain).
    pub fn claim_creator_reward(
        ctx: Context<ClaimCreatorReward>,
        epoch: u64,
        reward_amount: u64,
    ) -> Result<()> {
        instructions::stake::claim_creator_reward(ctx, epoch, reward_amount)
    }

    // ─── Quality oracle ──────────────────────────────────────────────────────

    /// Oracle records the time-weighted average quality score for a post.
    /// Quality is derived from Phoenix engagement predictions with a
    /// bot-resistance multiplier (dwell/like ratio).
    pub fn record_quality_score(
        ctx: Context<RecordQualityScore>,
        tweet_id: u64,
        author_id: u64,
        score_fixed: u64,
        impression_count: u32,
    ) -> Result<()> {
        instructions::curator::record_quality_score(
            ctx,
            tweet_id,
            author_id,
            score_fixed,
            impression_count,
        )
    }

    // ─── Curator mining ──────────────────────────────────────────────────────

    /// Oracle marks a user as an early engager for a specific tweet.
    /// Creates a claimable `CuratorClaim` account.
    pub fn record_early_engagement(
        ctx: Context<RecordEarlyEngagement>,
        tweet_id: u64,
        engaged_at: i64,
    ) -> Result<()> {
        instructions::curator::record_early_engagement(ctx, tweet_id, engaged_at)
    }

    /// Curator claims rewards for having correctly predicted high-quality content early.
    /// Reward = quality_delta (now vs. at engagement time) × BASE_RATE.
    pub fn claim_curator_reward(ctx: Context<ClaimCuratorReward>, tweet_id: u64) -> Result<()> {
        instructions::curator::claim_curator_reward(ctx, tweet_id)
    }

    // ─── Governance ──────────────────────────────────────────────────────────

    /// Submit a proposal to change scoring weights.
    /// Requires holding ≥1 000 ATTN. Proposals are voted on for 7 days,
    /// then have a 2-day timelock before execution.
    pub fn propose(ctx: Context<Propose>, proposal_id: u64, payload: Vec<u8>) -> Result<()> {
        instructions::governance::propose(ctx, proposal_id, payload)
    }

    /// Cast a vote on an active proposal. Weight = ATTN token balance.
    pub fn vote(ctx: Context<Vote>, proposal_id: u64, vote_for: bool) -> Result<()> {
        instructions::governance::vote(ctx, proposal_id, vote_for)
    }

    /// Finalize a proposal after voting ends. Anyone can call this.
    pub fn finalize_proposal(ctx: Context<FinalizeProposal>, proposal_id: u64) -> Result<()> {
        instructions::governance::finalize_proposal(ctx, proposal_id)
    }

    /// Execute a passed proposal after the timelock, updating `ActiveWeights`.
    /// The ATTN indexer reads the updated weights every 60 seconds and
    /// propagates them to home-mixer's GovernanceWeightsFetcher.
    pub fn execute_proposal(ctx: Context<ExecuteProposal>, proposal_id: u64) -> Result<()> {
        instructions::governance::execute_proposal(ctx, proposal_id)
    }
}

// ─── Initialize accounts ──────────────────────────────────────────────────────

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub authority: Signer<'info>,

    /// CHECK: oracle pubkey, not a signer at init time
    pub oracle: AccountInfo<'info>,

    #[account(
        init,
        payer = authority,
        space = crate::state::GlobalState::LEN,
        seeds = [b"global_state"],
        bump,
    )]
    pub global_state: Account<'info, crate::state::GlobalState>,

    /// CHECK: ATTN SPL mint
    pub attn_mint: AccountInfo<'info>,

    /// CHECK: protocol reward vault (SPL token account)
    pub reward_vault: AccountInfo<'info>,

    pub system_program: Program<'info, System>,
}
