# Copyright 2026 X.AI Corp.
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0

"""ATTN Quality Score — Sybil-resistant content quality metric.

Converts Phoenix per-action engagement predictions into a single quality score
suitable for on-chain publishing and $ATTN reward distribution.

Design principles:
  1. Bot resistance: bots generate likes but not dwell, shares, or follows.
     The authenticity multiplier (dwell / like ratio) suppresses bot-inflated scores.
  2. Governance-compatible: the 19 action weights mirror the GovernanceWeights
     struct in home-mixer/token_economics/governance_weights.rs.  When the DAO
     votes to change weights on-chain, the same weights are passed here.
  3. Normalised output in [0, 1], published as a u64 scaled by 1e9 on Solana.

Usage (standalone oracle mode):
    python attn_quality_score.py \\
        --artifacts_dir ./artifacts \\
        --sequence_file ./artifacts/example_sequence.json \\
        --corpus_file ./artifacts/sports_corpus.npz \\
        --top_k 200

The script runs the full retrieval + ranking pipeline, computes ATTN quality
scores for every ranked candidate, and prints a JSON oracle payload that the
indexer service can sign and archive to Solana.
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import logging
import os
import time
from typing import List

import numpy as np

log = logging.getLogger(__name__)

# Action indices matching run_pipeline.py and the Phoenix training vocabulary.
IDX_FAV = 1           # SERVER_TWEET_FAV
IDX_REPLY = 4         # SERVER_TWEET_REPLY
IDX_QUOTE = 5         # SERVER_TWEET_QUOTE
IDX_RT = 6            # SERVER_TWEET_RETWEET
IDX_DWELL = 11        # CLIENT_TWEET_RECAP_DWELLED
IDX_VQV = 13          # CLIENT_TWEET_VIDEO_QUALITY_VIEW
IDX_SHARE = 15        # CLIENT_TWEET_SHARE (send to DMs)
IDX_FOLLOW = 17       # SERVER_FOLLOW_AUTHOR
IDX_NOT_INTERESTED = 18   # CLIENT_NOT_INTERESTED
IDX_BLOCK = 19        # SERVER_BLOCK_AUTHOR
IDX_MUTE = 20         # SERVER_MUTE_AUTHOR
IDX_REPORT = 21       # CLIENT_REPORT_TWEET

# Fixed-point scale matching the Solana program (u64 precision).
QUALITY_SCALE: int = 1_000_000_000


@dataclasses.dataclass
class AttnWeights:
    """Scoring weights for the ATTN quality metric.

    Defaults match GovernanceWeights::default() in governance_weights.rs.
    Pass an updated instance when governance weights change on-chain.
    """

    favorite: float = 0.5
    reply: float = 1.0
    retweet: float = 0.4
    share_via_dm: float = 2.5
    dwell: float = 0.4
    quote: float = 1.5
    follow_author: float = 4.0
    not_interested: float = -0.05
    block_author: float = -0.8
    mute_author: float = -0.3
    report: float = -2.0


def compute_raw_score(probs: np.ndarray, weights: AttnWeights) -> np.ndarray:
    """Compute the unclipped linear combination of engagement probabilities.

    Args:
        probs: float32 array of shape (N, num_actions) with sigmoid probabilities.
        weights: governance-controlled action weights.

    Returns:
        float32 array of shape (N,) with raw quality scores (may be negative).
    """
    n_actions = probs.shape[1]

    def safe(idx: int) -> np.ndarray:
        return probs[:, idx] if idx < n_actions else np.zeros(probs.shape[0], dtype=np.float32)

    return (
        safe(IDX_FAV) * weights.favorite
        + safe(IDX_REPLY) * weights.reply
        + safe(IDX_RT) * weights.retweet
        + safe(IDX_SHARE) * weights.share_via_dm
        + safe(IDX_DWELL) * weights.dwell
        + safe(IDX_QUOTE) * weights.quote
        + safe(IDX_FOLLOW) * weights.follow_author
        + safe(IDX_NOT_INTERESTED) * weights.not_interested
        + safe(IDX_BLOCK) * weights.block_author
        + safe(IDX_MUTE) * weights.mute_author
        + safe(IDX_REPORT) * weights.report
    )


def authenticity_multiplier(probs: np.ndarray) -> np.ndarray:
    """Compute per-candidate bot-resistance multiplier in [0, 1].

    Organic users who like content also dwell on it; automated accounts
    typically do not. The dwell/like ratio captures this distinction.

    A multiplier of 1.0 means fully authentic engagement; 0.0 means
    pure bot-like pattern (high likes, zero dwell).
    """
    n_actions = probs.shape[1]
    like = probs[:, IDX_FAV] if IDX_FAV < n_actions else np.full(probs.shape[0], 1e-6)
    dwell = probs[:, IDX_DWELL] if IDX_DWELL < n_actions else np.zeros(probs.shape[0])
    return np.minimum(1.0, dwell / np.maximum(like, 1e-6))


def compute_attn_quality_score(
    probs: np.ndarray,
    weights: AttnWeights | None = None,
) -> np.ndarray:
    """Compute the ATTN quality score for a batch of candidates.

    This is the canonical quality metric used by both:
      - home-mixer/token_economics/attn_boost_scorer.rs  (Rust, live pipeline)
      - home-mixer/token_economics/quality_oracle_side_effect.rs  (Rust, oracle)

    Args:
        probs: float32 array (N, num_actions) of Phoenix sigmoid probabilities.
        weights: governance weights — uses protocol defaults if None.

    Returns:
        float32 array (N,) of quality scores in [0, 1].
    """
    if weights is None:
        weights = AttnWeights()
    raw = compute_raw_score(probs, weights)
    auth = authenticity_multiplier(probs)
    return np.clip(raw * auth, 0.0, 1.0).astype(np.float32)


def to_fixed_point(scores: np.ndarray) -> np.ndarray:
    """Convert [0, 1] float scores to u64 fixed-point (scale 1e9)."""
    return (scores * QUALITY_SCALE).astype(np.uint64)


@dataclasses.dataclass
class OracleRecord:
    tweet_id: int
    author_id: int
    quality_score_fixed: int
    quality_score_float: float
    timestamp_ms: int


def build_oracle_payload(
    post_ids: np.ndarray,
    author_ids: np.ndarray,
    probs: np.ndarray,
    weights: AttnWeights | None = None,
) -> List[dict]:
    """Build the signed oracle payload for the ATTN indexer.

    Args:
        post_ids: int64 array (N,) of tweet IDs.
        author_ids: int64 array (N,) of author user IDs.
        probs: float32 array (N, num_actions) of Phoenix probabilities.
        weights: governance-controlled weights.

    Returns:
        List of record dicts ready for JSON serialisation and oracle signing.
    """
    scores = compute_attn_quality_score(probs, weights)
    fixed = to_fixed_point(scores)
    ts_ms = int(time.time() * 1000)

    return [
        {
            "tweet_id": int(post_ids[i]),
            "author_id": int(author_ids[i]),
            "quality_score_fixed": int(fixed[i]),
            "quality_score_float": float(scores[i]),
            "timestamp_ms": ts_ms,
        }
        for i in range(len(post_ids))
    ]


def main() -> None:
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(message)s")
    logging.getLogger("jax").setLevel(logging.WARNING)

    parser = argparse.ArgumentParser(
        description="Compute ATTN quality scores and emit an oracle payload"
    )
    parser.add_argument("--artifacts_dir", default="./artifacts")
    parser.add_argument("--sequence_file", default=None)
    parser.add_argument("--corpus_file", default=None)
    parser.add_argument("--top_k", type=int, default=200)
    parser.add_argument("--out", default=None, help="Write JSON oracle payload to this file")
    args = parser.parse_args()

    # Import heavy deps lazily so the module remains importable without JAX.
    import haiku as hk
    import jax
    import jax.numpy as jnp

    from run_pipeline import (
        build_hash_functions,
        build_model_config,
        build_unified_emb_table,
    )
    from recsys_model import HashConfig, PhoenixModelConfig, RecsysBatch, RecsysEmbeddings
    from recsys_retrieval_model import PhoenixRetrievalModelConfig
    from runners import load_embedding_table, load_model_params

    artifacts = args.artifacts_dir
    seq_file = args.sequence_file or os.path.join(artifacts, "example_sequence.json")
    corpus_file = args.corpus_file or os.path.join(artifacts, "sports_corpus.npz")

    with open(os.path.join(artifacts, "retrieval", "config.json")) as f:
        ret_cfg = json.load(f)
    with open(os.path.join(artifacts, "ranker", "config.json")) as f:
        rank_cfg = json.load(f)

    hist_len = ret_cfg["history_seq_len"]
    cand_len = ret_cfg["candidate_seq_len"]
    num_actions = ret_cfg["num_actions"]
    emb_size = ret_cfg["emb_size"]

    ret_params = load_model_params(os.path.join(artifacts, "retrieval", "model_params.npz"))
    ret_emb = build_unified_emb_table(
        load_embedding_table(os.path.join(artifacts, "retrieval", "embedding_tables.npz")),
        ret_cfg,
    )
    rank_params = load_model_params(os.path.join(artifacts, "ranker", "model_params.npz"))
    rank_emb = build_unified_emb_table(
        load_embedding_table(os.path.join(artifacts, "ranker", "embedding_tables.npz")),
        rank_cfg,
    )

    corpus = np.load(corpus_file, allow_pickle=True)
    corpus_post_ids = corpus["post_ids"]
    corpus_repr = corpus["candidate_representations"]
    corpus_author_ids = corpus["author_ids"]
    log.info("Corpus: %d posts", len(corpus_post_ids))

    with open(seq_file) as f:
        seq = json.load(f)
    user_id = seq["user_id"]
    history = seq["history"]

    hash_user, hash_item, hash_author = build_hash_functions(ret_cfg)
    rk_hash_user, rk_hash_item, rk_hash_author = build_hash_functions(rank_cfg)

    history_post_ids = np.zeros(hist_len, dtype=np.uint64)
    history_author_ids = np.zeros(hist_len, dtype=np.uint64)
    history_actions = np.zeros((hist_len, num_actions), dtype=np.float32)
    for i, item in enumerate(history[:hist_len]):
        history_post_ids[i] = item["post_id"]
        history_author_ids[i] = item["author_id"]
        for act_idx_str, act_val in item.get("actions", {}).items():
            idx = int(act_idx_str)
            if idx < num_actions:
                history_actions[i, idx] = float(act_val)

    user_h = hash_user(np.array([user_id], dtype=np.uint64))
    hist_ph = hash_item(history_post_ids).reshape(1, hist_len, -1)
    hist_ah = hash_author(history_author_ids).reshape(1, hist_len, -1)

    ret_cfg_obj = build_model_config(ret_cfg, PhoenixRetrievalModelConfig)
    N_neg = 64

    def ret_fwd(batch, embs, gn_p, gn_a):
        model = ret_cfg_obj.make()
        user_repr, _ = model.build_user_representation(batch, embs)
        return user_repr

    ret_fn = hk.without_apply_rng(hk.transform(ret_fwd))
    C = cand_len
    batch0 = RecsysBatch(
        user_hashes=jnp.asarray(user_h),
        history_post_hashes=jnp.asarray(hist_ph),
        history_author_hashes=jnp.asarray(hist_ah),
        history_actions=jnp.asarray(history_actions.reshape(1, hist_len, num_actions)),
        history_product_surface=jnp.zeros((1, hist_len), dtype=jnp.int32),
        candidate_post_hashes=jnp.zeros((1, C, 2), dtype=jnp.int32),
        candidate_author_hashes=jnp.zeros((1, C, 2), dtype=jnp.int32),
        candidate_product_surface=jnp.zeros((1, C), dtype=jnp.int32),
    )
    emb0 = RecsysEmbeddings(
        user_embeddings=jnp.asarray(ret_emb[user_h]),
        history_post_embeddings=jnp.asarray(ret_emb[hist_ph]),
        candidate_post_embeddings=jnp.zeros((1, C, 2, emb_size)),
        history_author_embeddings=jnp.asarray(ret_emb[hist_ah]),
        candidate_author_embeddings=jnp.zeros((1, C, 2, emb_size)),
    )
    dummy_gn = jnp.zeros((1, N_neg, 2, emb_size))
    user_repr = ret_fn.apply(ret_params, batch0, emb0, dummy_gn, dummy_gn)

    TOP_K = min(args.top_k, len(corpus_post_ids))
    scores = corpus_repr @ np.asarray(user_repr[0])
    top_idx = np.argpartition(scores, -TOP_K)[-TOP_K:]
    top_idx = top_idx[np.argsort(-scores[top_idx])]
    ret_post_ids = corpus_post_ids[top_idx]
    ret_author_ids = corpus_author_ids[top_idx]

    rank_cfg_obj = build_model_config(rank_cfg, PhoenixModelConfig)

    def rank_fwd(b, e):
        return rank_cfg_obj.make()(b, e)

    rank_fn = hk.without_apply_rng(hk.transform(rank_fwd))
    rk_user_h = rk_hash_user(np.array([user_id], dtype=np.uint64))
    rk_hist_ph = rk_hash_item(history_post_ids).reshape(1, hist_len, -1)
    rk_hist_ah = rk_hash_author(history_author_ids).reshape(1, hist_len, -1)

    all_probs: list[np.ndarray] = []
    for i in range(0, TOP_K, cand_len):
        j = min(i + cand_len, TOP_K)
        cs = j - i
        cph = rk_hash_item(ret_post_ids[i:j]).reshape(1, cs, -1)
        cah = rk_hash_author(ret_author_ids[i:j]).reshape(1, cs, -1)
        if cs < cand_len:
            cph = np.pad(cph, ((0, 0), (0, cand_len - cs), (0, 0)))
            cah = np.pad(cah, ((0, 0), (0, cand_len - cs), (0, 0)))
        rb = RecsysBatch(
            user_hashes=jnp.asarray(rk_user_h),
            history_post_hashes=jnp.asarray(rk_hist_ph),
            history_author_hashes=jnp.asarray(rk_hist_ah),
            history_actions=jnp.asarray(history_actions.reshape(1, hist_len, num_actions)),
            history_product_surface=jnp.zeros((1, hist_len), dtype=jnp.int32),
            candidate_post_hashes=jnp.asarray(cph),
            candidate_author_hashes=jnp.asarray(cah),
            candidate_product_surface=jnp.zeros((1, cand_len), dtype=jnp.int32),
        )
        re = RecsysEmbeddings(
            user_embeddings=jnp.asarray(rank_emb[rk_user_h]),
            history_post_embeddings=jnp.asarray(rank_emb[rk_hist_ph]),
            candidate_post_embeddings=jnp.asarray(rank_emb[cph]),
            history_author_embeddings=jnp.asarray(rank_emb[rk_hist_ah]),
            candidate_author_embeddings=jnp.asarray(rank_emb[cah]),
        )
        out = rank_fn.apply(rank_params, rb, re)
        probs = jax.nn.sigmoid(out.logits)
        all_probs.append(np.asarray(probs[0, :cs, :]))

    all_probs_arr = np.concatenate(all_probs)
    quality_scores = compute_attn_quality_score(all_probs_arr)
    oracle_records = build_oracle_payload(ret_post_ids, ret_author_ids, all_probs_arr)

    # Sort by quality descending for display
    order = np.argsort(-quality_scores)

    print("\n" + "=" * 100)
    print(f"ATTN QUALITY ORACLE PAYLOAD — User {user_id}")
    print(f"Ranked {TOP_K} candidates | Scored {len(oracle_records)} oracle records")
    print("=" * 100)
    print(f"{'Rank':<5} {'QScore':<10} {'Fixed (u64)':<20} {'Auth×':<8} Post")
    print("-" * 100)
    for rank, idx in enumerate(order[:30]):
        pid = int(ret_post_ids[idx])
        qs = float(quality_scores[idx])
        fixed = int(quality_scores[idx] * QUALITY_SCALE)
        like = float(all_probs_arr[idx, IDX_FAV]) if IDX_FAV < all_probs_arr.shape[1] else 0.0
        dwell = float(all_probs_arr[idx, IDX_DWELL]) if IDX_DWELL < all_probs_arr.shape[1] else 0.0
        auth = min(1.0, dwell / max(like, 1e-6))
        print(f"{rank+1:<5} {qs:<10.6f} {fixed:<20d} {auth:<8.3f} tweet/{pid}")

    payload = {"user_id": user_id, "records": oracle_records}
    if args.out:
        with open(args.out, "w") as f:
            json.dump(payload, f, indent=2)
        log.info("Oracle payload written to %s", args.out)
    else:
        print("\n--- Oracle JSON (first 3 records) ---")
        print(json.dumps({"records": oracle_records[:3]}, indent=2))
    print("=" * 100)


if __name__ == "__main__":
    main()
