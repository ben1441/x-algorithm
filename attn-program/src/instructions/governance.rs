use anchor_lang::prelude::*;
use anchor_spl::token::TokenAccount;

use crate::errors::AttnError;
use crate::state::{ActiveWeights, GlobalState, GovernanceProposal, ProposalStatus, VoteRecord};

// ─── Propose weight change ────────────────────────────────────────────────────

#[derive(Accounts)]
#[instruction(proposal_id: u64)]
pub struct Propose<'info> {
    #[account(mut)]
    pub proposer: Signer<'info>,

    /// Proposer must hold at least 1 000 ATTN to submit a proposal.
    #[account(
        constraint = proposer_token_account.owner == proposer.key(),
        constraint = proposer_token_account.amount >= 1_000_000_000 @ AttnError::InsufficientStakeToPropose,
    )]
    pub proposer_token_account: Account<'info, TokenAccount>,

    #[account(
        init,
        payer = proposer,
        space = GovernanceProposal::LEN,
        seeds = [b"proposal", proposal_id.to_le_bytes().as_ref()],
        bump,
    )]
    pub proposal: Account<'info, GovernanceProposal>,

    #[account(
        mut,
        seeds = [b"global_state"],
        bump = global_state.bump,
        constraint = global_state.next_proposal_id == proposal_id @ AttnError::InvalidProposalId,
    )]
    pub global_state: Account<'info, GlobalState>,

    pub system_program: Program<'info, System>,
}

pub fn propose(
    ctx: Context<Propose>,
    proposal_id: u64,
    payload: Vec<u8>,
) -> Result<()> {
    require!(
        payload.len() <= 512,
        AttnError::PayloadTooLarge
    );

    let now = Clock::get()?.unix_timestamp;
    let p = &mut ctx.accounts.proposal;

    p.proposal_id = proposal_id;
    p.proposer = ctx.accounts.proposer.key();
    p.payload_len = payload.len() as u16;
    p.payload[..payload.len()].copy_from_slice(&payload);
    p.votes_for = 0;
    p.votes_against = 0;
    p.vote_start = now;
    p.vote_end = now + GovernanceProposal::VOTING_PERIOD_SECS;
    p.execution_after = p.vote_end + GovernanceProposal::TIMELOCK_SECS;
    p.status = ProposalStatus::Active;
    p.bump = ctx.bumps.proposal;

    ctx.accounts.global_state.next_proposal_id = proposal_id + 1;

    emit!(ProposalCreatedEvent {
        proposal_id,
        proposer: ctx.accounts.proposer.key(),
        vote_end: p.vote_end,
        execution_after: p.execution_after,
    });

    Ok(())
}

// ─── Vote ─────────────────────────────────────────────────────────────────────

#[derive(Accounts)]
#[instruction(proposal_id: u64)]
pub struct Vote<'info> {
    #[account(mut)]
    pub voter: Signer<'info>,

    #[account(
        init,
        payer = voter,
        space = VoteRecord::LEN,
        seeds = [b"vote", proposal.key().as_ref(), voter.key().as_ref()],
        bump,
    )]
    pub vote_record: Account<'info, VoteRecord>,

    #[account(
        mut,
        seeds = [b"proposal", proposal_id.to_le_bytes().as_ref()],
        bump = proposal.bump,
        constraint = proposal.status == ProposalStatus::Active @ AttnError::ProposalNotActive,
    )]
    pub proposal: Account<'info, GovernanceProposal>,

    /// Voter's ATTN balance determines vote weight — 1 token = 1 vote.
    #[account(constraint = voter_token_account.owner == voter.key())]
    pub voter_token_account: Account<'info, TokenAccount>,

    #[account(seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,

    pub system_program: Program<'info, System>,
}

pub fn vote(ctx: Context<Vote>, proposal_id: u64, vote_for: bool) -> Result<()> {
    let now = Clock::get()?.unix_timestamp;
    let proposal = &ctx.accounts.proposal;

    require!(now >= proposal.vote_start, AttnError::VotingNotStarted);
    require!(now <= proposal.vote_end, AttnError::VotingEnded);

    let weight = ctx.accounts.voter_token_account.amount;
    require!(weight > 0, AttnError::ZeroVoteWeight);

    let record = &mut ctx.accounts.vote_record;
    record.voter = ctx.accounts.voter.key();
    record.proposal = ctx.accounts.proposal.key();
    record.vote_weight = weight;
    record.vote_for = vote_for;
    record.bump = ctx.bumps.vote_record;

    let proposal = &mut ctx.accounts.proposal;
    if vote_for {
        proposal.votes_for = proposal.votes_for.saturating_add(weight);
    } else {
        proposal.votes_against = proposal.votes_against.saturating_add(weight);
    }

    emit!(VoteCastEvent {
        voter: ctx.accounts.voter.key(),
        proposal_id,
        weight,
        vote_for,
        votes_for_total: proposal.votes_for,
        votes_against_total: proposal.votes_against,
    });

    Ok(())
}

// ─── Finalize proposal ────────────────────────────────────────────────────────

#[derive(Accounts)]
#[instruction(proposal_id: u64)]
pub struct FinalizeProposal<'info> {
    /// Anyone can finalize after the voting period ends.
    #[account(mut)]
    pub finalizer: Signer<'info>,

    #[account(
        mut,
        seeds = [b"proposal", proposal_id.to_le_bytes().as_ref()],
        bump = proposal.bump,
        constraint = proposal.status == ProposalStatus::Active @ AttnError::ProposalNotActive,
    )]
    pub proposal: Account<'info, GovernanceProposal>,

    #[account(seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,
}

pub fn finalize_proposal(ctx: Context<FinalizeProposal>, proposal_id: u64) -> Result<()> {
    let now = Clock::get()?.unix_timestamp;
    let proposal = &mut ctx.accounts.proposal;

    require!(now > proposal.vote_end, AttnError::VotingNotEnded);

    let total_supply = ctx.accounts.global_state.total_supply;
    let quorum_met = proposal.is_quorum_met(total_supply);
    let approved = proposal.is_approved();

    if quorum_met && approved {
        proposal.status = ProposalStatus::Passed;
    } else {
        proposal.status = ProposalStatus::Rejected;
    }

    emit!(ProposalFinalizedEvent {
        proposal_id,
        status: proposal.status,
        votes_for: proposal.votes_for,
        votes_against: proposal.votes_against,
        quorum_met,
    });

    Ok(())
}

// ─── Execute proposal ─────────────────────────────────────────────────────────

#[derive(Accounts)]
#[instruction(proposal_id: u64)]
pub struct ExecuteProposal<'info> {
    #[account(mut)]
    pub executor: Signer<'info>,

    #[account(
        mut,
        seeds = [b"proposal", proposal_id.to_le_bytes().as_ref()],
        bump = proposal.bump,
        constraint = proposal.status == ProposalStatus::Passed @ AttnError::ProposalNotPassed,
    )]
    pub proposal: Account<'info, GovernanceProposal>,

    #[account(
        init_if_needed,
        payer = executor,
        space = ActiveWeights::LEN,
        seeds = [b"active_weights"],
        bump,
    )]
    pub active_weights: Account<'info, ActiveWeights>,

    #[account(mut, seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,

    pub system_program: Program<'info, System>,
}

pub fn execute_proposal(ctx: Context<ExecuteProposal>, proposal_id: u64) -> Result<()> {
    let now = Clock::get()?.unix_timestamp;
    let proposal = &ctx.accounts.proposal;

    require!(now >= proposal.execution_after, AttnError::TimelockNotExpired);

    // Deserialise the payload as a flat list of (weight_index: u8, value: i64) pairs.
    // Each pair is 9 bytes; weight_index maps to the ActiveWeights fields in order.
    let payload = &proposal.payload[..proposal.payload_len as usize];
    let weights = &mut ctx.accounts.active_weights;

    let mut offset = 0usize;
    while offset + 9 <= payload.len() {
        let idx = payload[offset];
        let val = i64::from_le_bytes(
            payload[offset + 1..offset + 9].try_into().unwrap(),
        );
        apply_weight_update(weights, idx, val)?;
        offset += 9;
    }

    weights.last_updated = now;

    let proposal = &mut ctx.accounts.proposal;
    proposal.status = ProposalStatus::Executed;

    emit!(ProposalExecutedEvent {
        proposal_id,
        executor: ctx.accounts.executor.key(),
        timestamp: now,
    });

    Ok(())
}

fn apply_weight_update(w: &mut ActiveWeights, idx: u8, val: i64) -> Result<()> {
    match idx {
        0 => w.favorite = val as u64,
        1 => w.reply = val as u64,
        2 => w.retweet = val as u64,
        3 => w.photo_expand = val as u64,
        4 => w.click = val as u64,
        5 => w.profile_click = val as u64,
        6 => w.vqv = val as u64,
        7 => w.share = val as u64,
        8 => w.share_via_dm = val as u64,
        9 => w.share_via_copy_link = val as u64,
        10 => w.dwell = val as u64,
        11 => w.quote = val as u64,
        12 => w.quoted_click = val as u64,
        13 => w.cont_dwell_time = val as u64,
        14 => w.follow_author = val as u64,
        15 => w.not_interested = val,
        16 => w.block_author = val,
        17 => w.mute_author = val,
        18 => w.report = val,
        _ => return err!(AttnError::UnknownWeightIndex),
    }
    Ok(())
}

// ─── Events ──────────────────────────────────────────────────────────────────

#[event]
pub struct ProposalCreatedEvent {
    pub proposal_id: u64,
    pub proposer: Pubkey,
    pub vote_end: i64,
    pub execution_after: i64,
}

#[event]
pub struct VoteCastEvent {
    pub voter: Pubkey,
    pub proposal_id: u64,
    pub weight: u64,
    pub vote_for: bool,
    pub votes_for_total: u64,
    pub votes_against_total: u64,
}

#[event]
pub struct ProposalFinalizedEvent {
    pub proposal_id: u64,
    pub status: ProposalStatus,
    pub votes_for: u64,
    pub votes_against: u64,
    pub quorum_met: bool,
}

#[event]
pub struct ProposalExecutedEvent {
    pub proposal_id: u64,
    pub executor: Pubkey,
    pub timestamp: i64,
}
