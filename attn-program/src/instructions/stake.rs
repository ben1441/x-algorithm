use anchor_lang::prelude::*;
use anchor_spl::token::{self, Token, TokenAccount, Transfer};

use crate::errors::AttnError;
use crate::state::{CreatorStake, GlobalState};

// ─── Stake ────────────────────────────────────────────────────────────────────

#[derive(Accounts)]
pub struct Stake<'info> {
    #[account(mut)]
    pub creator: Signer<'info>,

    #[account(
        init_if_needed,
        payer = creator,
        space = CreatorStake::LEN,
        seeds = [b"creator_stake", creator.key().as_ref()],
        bump,
    )]
    pub creator_stake: Account<'info, CreatorStake>,

    /// Creator's ATTN token account — tokens are pulled from here.
    #[account(mut, constraint = creator_token_account.owner == creator.key())]
    pub creator_token_account: Account<'info, TokenAccount>,

    /// Protocol vault that holds staked tokens.
    #[account(mut, constraint = stake_vault.owner == global_state.key())]
    pub stake_vault: Account<'info, TokenAccount>,

    #[account(seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,

    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

pub fn stake(ctx: Context<Stake>, amount: u64) -> Result<()> {
    require!(amount > 0, AttnError::ZeroAmount);

    let now = Clock::get()?.unix_timestamp;

    token::transfer(
        CpiContext::new(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.creator_token_account.to_account_info(),
                to: ctx.accounts.stake_vault.to_account_info(),
                authority: ctx.accounts.creator.to_account_info(),
            },
        ),
        amount,
    )?;

    let stake_acct = &mut ctx.accounts.creator_stake;
    stake_acct.creator = ctx.accounts.creator.key();
    stake_acct.staked_amount = stake_acct.staked_amount.saturating_add(amount);
    stake_acct.staked_at = now;
    stake_acct.lockup_seconds = ctx.accounts.global_state.default_lockup_seconds;
    stake_acct.bump = ctx.bumps.creator_stake;

    let global = &mut ctx.accounts.global_state;
    // global_state is not `mut` here — emit event only; total_staked update
    // handled via CPI to a separate update_global instruction if needed.

    emit!(StakeEvent {
        creator: ctx.accounts.creator.key(),
        amount,
        total_staked: stake_acct.staked_amount,
        tier: stake_acct.stake_tier() as u8,
        timestamp: now,
    });

    Ok(())
}

// ─── Unstake ─────────────────────────────────────────────────────────────────

#[derive(Accounts)]
pub struct Unstake<'info> {
    #[account(mut)]
    pub creator: Signer<'info>,

    #[account(
        mut,
        seeds = [b"creator_stake", creator.key().as_ref()],
        bump = creator_stake.bump,
        has_one = creator,
    )]
    pub creator_stake: Account<'info, CreatorStake>,

    #[account(mut, constraint = creator_token_account.owner == creator.key())]
    pub creator_token_account: Account<'info, TokenAccount>,

    #[account(mut)]
    pub stake_vault: Account<'info, TokenAccount>,

    #[account(seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,

    pub token_program: Program<'info, Token>,
}

pub fn unstake(ctx: Context<Unstake>, amount: u64) -> Result<()> {
    let now = Clock::get()?.unix_timestamp;
    let stake_acct = &ctx.accounts.creator_stake;

    require!(
        stake_acct.is_unlocked(now),
        AttnError::LockupNotExpired
    );
    require!(
        amount <= stake_acct.staked_amount,
        AttnError::InsufficientStake
    );

    let seeds: &[&[u8]] = &[
        b"global_state",
        &[ctx.accounts.global_state.bump],
    ];
    let signer = &[seeds];

    token::transfer(
        CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.stake_vault.to_account_info(),
                to: ctx.accounts.creator_token_account.to_account_info(),
                authority: ctx.accounts.global_state.to_account_info(),
            },
            signer,
        ),
        amount,
    )?;

    let stake_acct = &mut ctx.accounts.creator_stake;
    stake_acct.staked_amount = stake_acct.staked_amount.saturating_sub(amount);

    emit!(UnstakeEvent {
        creator: ctx.accounts.creator.key(),
        amount,
        remaining_staked: stake_acct.staked_amount,
        timestamp: now,
    });

    Ok(())
}

// ─── Claim creator rewards ────────────────────────────────────────────────────

/// Oracle-attested creator reward claim.
/// The oracle signs (creator, epoch, reward_amount) with its Ed25519 keypair.
/// The program verifies the signature against the registered oracle pubkey.
#[derive(Accounts)]
#[instruction(epoch: u64, reward_amount: u64)]
pub struct ClaimCreatorReward<'info> {
    #[account(mut)]
    pub creator: Signer<'info>,

    #[account(
        mut,
        seeds = [b"creator_stake", creator.key().as_ref()],
        bump = creator_stake.bump,
        has_one = creator,
    )]
    pub creator_stake: Account<'info, CreatorStake>,

    #[account(mut, constraint = creator_token_account.owner == creator.key())]
    pub creator_token_account: Account<'info, TokenAccount>,

    /// Protocol reward vault — tokens are disbursed from here.
    #[account(mut, constraint = reward_vault.key() == global_state.reward_vault)]
    pub reward_vault: Account<'info, TokenAccount>,

    #[account(seeds = [b"global_state"], bump = global_state.bump)]
    pub global_state: Account<'info, GlobalState>,

    pub token_program: Program<'info, Token>,

    /// Ed25519 instruction used to verify oracle signature.
    /// Must be the instruction immediately before this one in the transaction.
    /// CHECK: verified manually via load_instruction_at_checked
    #[account(address = anchor_lang::solana_program::sysvar::instructions::ID)]
    pub instructions_sysvar: AccountInfo<'info>,
}

pub fn claim_creator_reward(
    ctx: Context<ClaimCreatorReward>,
    epoch: u64,
    reward_amount: u64,
) -> Result<()> {
    let stake_acct = &ctx.accounts.creator_stake;

    require!(
        epoch > stake_acct.last_claimed_epoch,
        AttnError::EpochAlreadyClaimed
    );
    require!(reward_amount > 0, AttnError::ZeroAmount);

    // Verify oracle Ed25519 signature over (creator || epoch || reward_amount).
    // The oracle signs the canonical message: creator_pubkey (32B) || epoch (8B LE) || amount (8B LE)
    verify_oracle_signature(
        &ctx.accounts.instructions_sysvar,
        &ctx.accounts.global_state.oracle,
        &ctx.accounts.creator.key(),
        epoch,
        reward_amount,
    )?;

    let seeds: &[&[u8]] = &[b"global_state", &[ctx.accounts.global_state.bump]];
    let signer = &[seeds];

    token::transfer(
        CpiContext::new_with_signer(
            ctx.accounts.token_program.to_account_info(),
            Transfer {
                from: ctx.accounts.reward_vault.to_account_info(),
                to: ctx.accounts.creator_token_account.to_account_info(),
                authority: ctx.accounts.global_state.to_account_info(),
            },
            signer,
        ),
        reward_amount,
    )?;

    let stake_acct = &mut ctx.accounts.creator_stake;
    stake_acct.last_claimed_epoch = epoch;

    emit!(CreatorRewardEvent {
        creator: ctx.accounts.creator.key(),
        epoch,
        reward_amount,
        timestamp: Clock::get()?.unix_timestamp,
    });

    Ok(())
}

/// Verify that the preceding Ed25519 instruction in the transaction was signed
/// by the registered oracle over the canonical message:
///   creator_pubkey (32B) || epoch (8B LE) || reward_amount (8B LE)
fn verify_oracle_signature(
    instructions_sysvar: &AccountInfo,
    oracle_pubkey: &Pubkey,
    creator: &Pubkey,
    epoch: u64,
    reward_amount: u64,
) -> Result<()> {
    use anchor_lang::solana_program::ed25519_program;
    use anchor_lang::solana_program::sysvar::instructions::{
        load_instruction_at_checked, load_current_index_checked,
    };

    let idx = load_current_index_checked(instructions_sysvar)? as usize;
    require!(idx > 0, AttnError::MissingOracleSignature);

    let ed25519_ix = load_instruction_at_checked(idx - 1, instructions_sysvar)
        .map_err(|_| error!(AttnError::MissingOracleSignature))?;

    require!(
        ed25519_ix.program_id == ed25519_program::ID,
        AttnError::InvalidOracleSignature
    );

    // Ed25519 instruction layout: [count(1), padding(1), sig_offset(2), sig_key_offset(2),
    // msg_offset(2), msg_len(2), padding(2), ...signature(64)...pubkey(32)...message]
    let data = &ed25519_ix.data;
    require!(data.len() >= 16 + 64 + 32, AttnError::InvalidOracleSignature);

    let sig_pubkey_offset = u16::from_le_bytes([data[4], data[5]]) as usize;
    let msg_offset = u16::from_le_bytes([data[6], data[7]]) as usize;
    let msg_len = u16::from_le_bytes([data[8], data[9]]) as usize;

    require!(
        data.len() >= sig_pubkey_offset + 32,
        AttnError::InvalidOracleSignature
    );
    let signed_pubkey = Pubkey::try_from(&data[sig_pubkey_offset..sig_pubkey_offset + 32])
        .map_err(|_| error!(AttnError::InvalidOracleSignature))?;
    require!(signed_pubkey == *oracle_pubkey, AttnError::InvalidOracleSignature);

    require!(msg_len == 48, AttnError::InvalidOracleSignature); // 32 + 8 + 8
    require!(
        data.len() >= msg_offset + msg_len,
        AttnError::InvalidOracleSignature
    );
    let msg = &data[msg_offset..msg_offset + msg_len];
    let expected: Vec<u8> = creator
        .as_ref()
        .iter()
        .chain(epoch.to_le_bytes().iter())
        .chain(reward_amount.to_le_bytes().iter())
        .copied()
        .collect();
    require!(msg == expected.as_slice(), AttnError::InvalidOracleSignature);

    Ok(())
}

// ─── Events ──────────────────────────────────────────────────────────────────

#[event]
pub struct StakeEvent {
    pub creator: Pubkey,
    pub amount: u64,
    pub total_staked: u64,
    pub tier: u8,
    pub timestamp: i64,
}

#[event]
pub struct UnstakeEvent {
    pub creator: Pubkey,
    pub amount: u64,
    pub remaining_staked: u64,
    pub timestamp: i64,
}

#[event]
pub struct CreatorRewardEvent {
    pub creator: Pubkey,
    pub epoch: u64,
    pub reward_amount: u64,
    pub timestamp: i64,
}
