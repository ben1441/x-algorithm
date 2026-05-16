use anchor_lang::prelude::*;

#[error_code]
pub enum AttnError {
    #[msg("Amount must be greater than zero")]
    ZeroAmount,
    #[msg("Lockup period has not expired yet")]
    LockupNotExpired,
    #[msg("Insufficient staked balance")]
    InsufficientStake,
    #[msg("Epoch rewards have already been claimed")]
    EpochAlreadyClaimed,
    #[msg("Oracle signature instruction is missing from the transaction")]
    MissingOracleSignature,
    #[msg("Oracle signature is invalid or does not match registered oracle")]
    InvalidOracleSignature,
    #[msg("Caller is not the registered oracle")]
    UnauthorizedOracle,
    #[msg("Curator reward has already been claimed")]
    RewardAlreadyClaimed,
    #[msg("Computed reward is zero — quality delta is insufficient")]
    ZeroReward,
    #[msg("Must hold ≥1 000 ATTN to submit a governance proposal")]
    InsufficientStakeToPropose,
    #[msg("Proposal ID does not match the next expected ID")]
    InvalidProposalId,
    #[msg("Proposal is not in Active status")]
    ProposalNotActive,
    #[msg("Proposal is not in Passed status")]
    ProposalNotPassed,
    #[msg("Voting period has not started yet")]
    VotingNotStarted,
    #[msg("Voting period has already ended")]
    VotingEnded,
    #[msg("Voting period has not ended yet")]
    VotingNotEnded,
    #[msg("Timelock period has not expired yet")]
    TimelockNotExpired,
    #[msg("Vote weight is zero — must hold ATTN tokens to vote")]
    ZeroVoteWeight,
    #[msg("Governance payload exceeds 512-byte limit")]
    PayloadTooLarge,
    #[msg("Unknown weight index in governance payload")]
    UnknownWeightIndex,
}
