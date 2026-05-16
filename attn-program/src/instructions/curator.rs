use anchor_lang::prelude::*;
use anchor_spl::token::{self, Token, TokenAccount, Transfer};

use crate::errors::AttnError;
use crate::state::{CuratorClaim, GlobalState, QualityScore};

// ─── Record quality score (oracle only) ───────────────────────────────────────

/// Called by the oracle service after aggregating quality scores from the
/// pipeline's QualityOracleSideEffect Kafka stream. The on-chain account
/// maintains an exponential moving average of observed quality scores.
#[derive(Accounts)]
#[instruction(tweet_id: u64, author_id: u64)]
pub struct RecordQualityScore<'info> {
    /// Only the registered oracle can write quality scores.
    #[account(
        constraint = oracle.key() == global_state.oracle @ AttnError::UnauthorizedOracle
    )]
    pub oracle: Signer<'info>,

    #[account(
        init_if_needed,
        payer = oracle,
        space = QualityScore::LEN,
        seeds = [b"quality_score", tweet_id.to_le_bytes().as_ref()],
        bump,
    )]
    pub quality_score: Account<'info, QualityScore>,

    #[account(seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,

    pub system_program: Program<'info, System>,
}

pub fn record_quality_score(
    ctx: Context<RecordQualityScore>,
    tweet_id: u64,
    author_id: u64,
    score_fixed: u64,
    impression_count: u32,
) -> Result<()> {
    let now = Clock::get()?.unix_timestamp;
    let qs = &mut ctx.accounts.quality_score;
    qs.tweet_id = tweet_id;
    qs.author_id = author_id;
    qs.update_ema(score_fixed, impression_count, now);
    qs.bump = ctx.bumps.quality_score;

    emit!(QualityScoreUpdatedEvent {
        tweet_id,
        author_id,
        new_score_fixed: qs.score_fixed,
        impression_count: qs.impression_count,
        timestamp: now,
    });

    Ok(())
}

// ─── Record early engagement (oracle only) ────────────────────────────────────

/// The oracle calls this after identifying a curator who was among the first
/// to engage with content that later achieved a high quality score.
/// Creates a `CuratorClaim` that the curator can later claim rewards from.
#[derive(Accounts)]
#[instruction(tweet_id: u64)]
pub struct RecordEarlyEngagement<'info> {
    #[account(
        constraint = oracle.key() == global_state.oracle @ AttnError::UnauthorizedOracle
    )]
    pub oracle: Signer<'info>,

    /// The curator who engaged early.
    /// CHECK: verified indirectly — claim is seeded on curator key.
    pub curator: AccountInfo<'info>,

    #[account(
        init,
        payer = oracle,
        space = CuratorClaim::LEN,
        seeds = [b"curator_claim", curator.key().as_ref(), tweet_id.to_le_bytes().as_ref()],
        bump,
    )]
    pub curator_claim: Account<'info, CuratorClaim>,

    /// Current quality score for the tweet — snapshot at time of engagement.
    #[account(
        seeds = [b"quality_score", tweet_id.to_le_bytes().as_ref()],
        bump = quality_score.bump,
    )]
    pub quality_score: Account<'info, QualityScore>,

    #[account(seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,

    pub system_program: Program<'info, System>,
}

pub fn record_early_engagement(
    ctx: Context<RecordEarlyEngagement>,
    tweet_id: u64,
    engaged_at: i64,
) -> Result<()> {
    let claim = &mut ctx.accounts.curator_claim;
    claim.curator = ctx.accounts.curator.key();
    claim.tweet_id = tweet_id;
    claim.initial_quality_fixed = ctx.accounts.quality_score.score_fixed;
    claim.final_quality_fixed = 0;
    claim.engaged_at = engaged_at;
    claim.claimed = false;
    claim.bump = ctx.bumps.curator_claim;

    emit!(EarlyEngagementRecordedEvent {
        curator: ctx.accounts.curator.key(),
        tweet_id,
        initial_quality: claim.initial_quality_fixed,
        engaged_at,
    });

    Ok(())
}

// ─── Claim curator reward ─────────────────────────────────────────────────────

#[derive(Accounts)]
#[instruction(tweet_id: u64)]
pub struct ClaimCuratorReward<'info> {
    #[account(mut)]
    pub curator: Signer<'info>,

    #[account(
        mut,
        seeds = [b"curator_claim", curator.key().as_ref(), tweet_id.to_le_bytes().as_ref()],
        bump = curator_claim.bump,
        has_one = curator,
        constraint = curator_claim.tweet_id == tweet_id,
        constraint = !curator_claim.claimed @ AttnError::RewardAlreadyClaimed,
    )]
    pub curator_claim: Account<'info, CuratorClaim>,

    /// Current quality score — final snapshot for reward computation.
    #[account(
        seeds = [b"quality_score", tweet_id.to_le_bytes().as_ref()],
        bump = quality_score.bump,
    )]
    pub quality_score: Account<'info, QualityScore>,

    #[account(mut, constraint = curator_token_account.owner == curator.key())]
    pub curator_token_account: Account<'info, TokenAccount>,

    #[account(mut, constraint = reward_vault.key() == global_state.reward_vault)]
    pub reward_vault: Account<'info, TokenAccount>,

    #[account(seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,

    pub token_program: Program<'info, Token>,
}

pub fn claim_curator_reward(ctx: Context<ClaimCuratorReward>, tweet_id: u64) -> Result<()> {
    let now = Clock::get()?.unix_timestamp;
    let current_quality = ctx.accounts.quality_score.score_fixed;

    let claim = &mut ctx.accounts.curator_claim;
    claim.final_quality_fixed = current_quality;

    let reward = claim.compute_reward();
    require!(reward > 0, AttnError::ZeroReward);

    claim.claimed = true;

    let seeds: &[&[u8]] = &[b"global_state", &[ctx.accounts.global_state.bump]];
    let signer = &[seeds];

    token::transfer(
        CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.reward_vault.to_account_info(),
                to: ctx.accounts.curator_token_account.to_account_info(),
                authority: ctx.accounts.global_state.to_account_info(),
            },
            signer,
        ),
        reward,
    )?;

    emit!(CuratorRewardClaimedEvent {
        curator: ctx.accounts.curator.key(),
        tweet_id,
        reward_amount: reward,
        quality_delta: current_quality.saturating_sub(claim.initial_quality_fixed),
        timestamp: now,
    });

    Ok(())
}

// ─── Events ──────────────────────────────────────────────────────────────────

#[event]
pub struct QualityScoreUpdatedEvent {
    pub tweet_id: u64,
    pub author_id: u64,
    pub new_score_fixed: u64,
    pub impression_count: u64,
    pub timestamp: i64,
}

#[event]
pub struct EarlyEngagementRecordedEvent {
    pub curator: Pubkey,
    pub tweet_id: u64,
    pub initial_quality: u64,
    pub engaged_at: i64,
}

#[event]
pub struct CuratorRewardClaimedEvent {
    pub curator: Pubkey,
    pub tweet_id: u64,
    pub reward_amount: u64,
    pub quality_delta: u64,
    pub timestamp: i64,
}
