pub use super::{
    bps::{Bps, TenBps},
    checkpoints::CHECKPOINTS,
    constants::consensus::*,
    genesis::{DEVNET_GENESIS, GENESIS, GenesisBlock, SIMNET_GENESIS, TESTNET_GENESIS},
    launch_chain::LAUNCH_CHAIN,
};
use crate::{
    BlockLevel, KType,
    constants::{BLOCK_VERSION, STORAGE_MASS_PARAMETER},
    header::Header,
    mass::{BlockLaneLimits, BlockMassLimits, MassCofactors},
    network::{NetworkId, NetworkType},
};
use kaspa_addresses::Prefix;
use kaspa_math::Uint256;
use serde::{Deserialize, Serialize};
use std::{
    cmp::min,
    ops::{Deref, DerefMut},
};

// Increased for stark proofs. This value is effectively covered by the
// transient block mass limit: 1_000_000 transient mass / 4 grams-per-byte = 250_000
// bytes for the entire block, so a larger signature script cannot be accepted anyway.
// TODO: check whether this early signature-script length guard can be
// removed entirely, or whether it remains useful as cheap early protection.
const MAX_SIGNATURE_SCRIPT_LEN: usize = 250_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkActivation(u64);

impl ForkActivation {
    const NEVER: u64 = u64::MAX;
    const ALWAYS: u64 = 0;

    pub const fn new(daa_score: u64) -> Self {
        Self(daa_score)
    }

    pub const fn never() -> Self {
        Self(Self::NEVER)
    }

    pub const fn always() -> Self {
        Self(Self::ALWAYS)
    }

    /// Returns the actual DAA score triggering the activation. Should be used only
    /// for cases where the explicit value is required for computations (e.g., coinbase subsidy).
    /// Otherwise, **activation checks should always go through `self.is_active(..)`**
    pub fn daa_score(self) -> u64 {
        self.0
    }

    pub fn is_active(self, current_daa_score: u64) -> bool {
        current_daa_score >= self.0
    }

    pub fn delayed_by(self, daa_score_delta: u64) -> Self {
        match self.0 {
            Self::ALWAYS | Self::NEVER => self,
            daa_score => Self(daa_score.saturating_add(daa_score_delta)),
        }
    }

    pub fn early_by(self, daa_score_delta: u64) -> Self {
        match self.0 {
            Self::ALWAYS | Self::NEVER => self,
            daa_score => Self(daa_score.saturating_sub(daa_score_delta)),
        }
    }

    /// Checks if the fork was "recently" activated, i.e., in the time frame of the provided range.
    /// This function returns false for forks that were always active, since they were never activated.
    pub fn is_within_range_from_activation(self, current_daa_score: u64, range: u64) -> bool {
        self != Self::always() && self.is_active(current_daa_score) && current_daa_score < self.0 + range
    }

    /// Checks if the fork is expected to be activated "soon", i.e., in the time frame of the provided range.
    /// Returns the distance from activation if so, or `None` otherwise.
    pub fn is_within_range_before_activation(self, current_daa_score: u64, range: u64) -> Option<u64> {
        if !self.is_active(current_daa_score) && current_daa_score + range > self.0 { Some(self.0 - current_daa_score) } else { None }
    }
}

/// A consensus parameter which depends on forking activation
#[derive(Clone, Copy, Debug)]
pub struct ForkedParam<T: Copy> {
    pre: T,
    post: T,
    activation: ForkActivation,
}

impl<T: Copy> ForkedParam<T> {
    const fn new(pre: T, post: T, activation: ForkActivation) -> Self {
        Self { pre, post, activation }
    }

    pub const fn new_const(val: T) -> Self {
        Self { pre: val, post: val, activation: ForkActivation::never() }
    }

    pub fn activation(&self) -> ForkActivation {
        self.activation
    }

    pub fn get(&self, daa_score: u64) -> T {
        if self.activation.is_active(daa_score) { self.post } else { self.pre }
    }

    pub fn with_delayed_activation(&self, delay_daa_score: u64) -> Self {
        Self::new(self.pre, self.post, self.activation.delayed_by(delay_daa_score))
    }

    /// Returns the value before activation (=pre unless activation = always)
    pub fn before(&self) -> T {
        match self.activation.0 {
            ForkActivation::ALWAYS => self.post,
            _ => self.pre,
        }
    }

    /// Returns the permanent long-term value after activation (=post unless the activation is never scheduled)
    pub fn after(&self) -> T {
        match self.activation.0 {
            ForkActivation::NEVER => self.pre,
            _ => self.post,
        }
    }

    /// Returns the configured post-fork value regardless of whether activation is scheduled.
    pub fn raw_post(&self) -> T {
        self.post
    }

    /// Maps the ForkedParam<T> to a new ForkedParam<U> by applying a map function on both pre and post
    pub fn map<U: Copy, F: Fn(T) -> U>(&self, f: F) -> ForkedParam<U> {
        ForkedParam::new(f(self.pre), f(self.post), self.activation)
    }
}

impl<T: Copy> From<T> for ForkedParam<T> {
    fn from(value: T) -> Self {
        Self::new_const(value)
    }
}

impl<T: Copy + Ord> ForkedParam<T> {
    /// Returns the min of `pre` and `post` values. Useful for non-consensus initializations
    /// which require knowledge of the value bounds.
    ///
    /// Note that if activation is not scheduled (set to never) then pre is always returned,
    /// and if activation is set to always (since inception), post will be returned.
    pub fn lower_bound(&self) -> T {
        match self.activation.0 {
            ForkActivation::NEVER => self.pre,
            ForkActivation::ALWAYS => self.post,
            _ => self.pre.min(self.post),
        }
    }

    /// Returns the max of `pre` and `post` values. Useful for non-consensus initializations
    /// which require knowledge of the value bounds.
    ///
    /// Note that if activation is not scheduled (set to never) then pre is always returned,
    /// and if activation is set to always (since inception), post will be returned.
    pub fn upper_bound(&self) -> T {
        match self.activation.0 {
            ForkActivation::NEVER => self.pre,
            ForkActivation::ALWAYS => self.post,
            _ => self.pre.max(self.post),
        }
    }
}

/// Blockrate-related consensus params.
/// Grouped together under a single struct because they are logically related and
/// in order to easily support **future BPS acceleration hardforks** (by simply adding
/// a forked instance of blockrate params to the main [`Params`]).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockrateParams {
    pub target_time_per_block: u64, // (milliseconds)
    pub ghostdag_k: KType,
    pub past_median_time_sample_rate: u64,
    pub difficulty_sample_rate: u64,
    pub max_block_parents: u8,
    pub mergeset_size_limit: u64,
    pub merge_depth: u64,
    pub finality_depth: u64,
    pub pruning_depth: u64,
    pub coinbase_maturity: u64,
}

impl BlockrateParams {
    pub const fn new<const BPS: u64>() -> Self {
        Self {
            target_time_per_block: Bps::<BPS>::target_time_per_block(),
            ghostdag_k: Bps::<BPS>::ghostdag_k(),
            past_median_time_sample_rate: Bps::<BPS>::past_median_time_sample_rate(),
            difficulty_sample_rate: Bps::<BPS>::difficulty_adjustment_sample_rate(),
            max_block_parents: Bps::<BPS>::max_block_parents(),
            mergeset_size_limit: Bps::<BPS>::mergeset_size_limit(),
            merge_depth: Bps::<BPS>::merge_depth_bound(),
            finality_depth: Bps::<BPS>::finality_depth(),
            pruning_depth: Bps::<BPS>::pruning_depth(),
            coinbase_maturity: Bps::<BPS>::coinbase_maturity(),
        }
    }

    pub const fn increase_max_block_parents(mut self, max_block_parents: u8) -> Self {
        if self.max_block_parents < max_block_parents {
            self.max_block_parents = max_block_parents;
        }
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverrideParams {
    /// Timestamp deviation tolerance (in seconds)
    pub timestamp_deviation_tolerance: Option<u64>,

    /// Size of the sampled block window that is used to calculate the past median time of each block
    pub past_median_time_window_size: Option<usize>,

    /// Size of the sampled block window that is used to calculate the required difficulty of each block
    pub difficulty_window_size: Option<usize>,

    /// The minimum size a difficulty window (full or sampled) must have to trigger a DAA calculation
    pub min_difficulty_window_size: Option<usize>,

    pub coinbase_payload_script_public_key_max_len: Option<u8>,
    pub max_coinbase_payload_len: Option<usize>,

    pub max_tx_inputs: Option<usize>,
    pub max_tx_outputs: Option<usize>,
    pub max_signature_script_len: Option<usize>,
    pub max_script_public_key_len: Option<usize>,
    pub mass_per_tx_byte: Option<u64>,
    pub mass_per_script_pub_key_byte: Option<u64>,
    pub mass_per_sig_op: Option<u64>,
    pub block_mass_limits: Option<BlockMassLimits>,
    pub block_lane_limits: Option<BlockLaneLimits>,

    /// The parameter for scaling inverse KAS value to mass units (KIP-0009)
    pub storage_mass_parameter: Option<u64>,

    /// DAA score after which the pre-deflationary period switches to the deflationary period
    pub deflationary_phase_daa_score: Option<u64>,

    pub pre_deflationary_phase_base_subsidy: Option<u64>,
    pub public_rewards: Option<bool>,

    /// The network's first blocks (`Params::launch_chain`), for test networks
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_chain: Option<Vec<kaspa_hashes::Hash>>,

    /// The blocks a pruning proof has to lead through (`Params::checkpoints`), for test networks
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoints: Option<Vec<kaspa_hashes::Hash>>,

    pub skip_proof_of_work: Option<bool>,
    pub max_block_level: Option<BlockLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_block_level_before: Option<BlockLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more_levels_activation: Option<ForkActivation>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pooled_rewards_activation: Option<ForkActivation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reward_payout_interval: Option<u64>,
    pub pruning_proof_m: Option<u64>,

    /// Blockrate-related params
    pub blockrate: Option<BlockrateParams>,

    /// Target time per block prior to the crescendo hardfork (in milliseconds)
    pub pre_crescendo_target_time_per_block: Option<u64>,

    /// Crescendo activation DAA score
    pub crescendo_activation: Option<ForkActivation>,
}

impl From<Params> for OverrideParams {
    fn from(p: Params) -> Self {
        Self {
            timestamp_deviation_tolerance: Some(p.timestamp_deviation_tolerance),
            pre_crescendo_target_time_per_block: Some(p.pre_crescendo_target_time_per_block),
            difficulty_window_size: Some(p.difficulty_window_size),
            past_median_time_window_size: Some(p.past_median_time_window_size),
            min_difficulty_window_size: Some(p.min_difficulty_window_size),
            coinbase_payload_script_public_key_max_len: Some(p.coinbase_payload_script_public_key_max_len),
            max_coinbase_payload_len: Some(p.max_coinbase_payload_len),
            max_tx_inputs: Some(p.max_tx_inputs),
            max_tx_outputs: Some(p.max_tx_outputs),
            max_signature_script_len: Some(p.max_signature_script_len),
            max_script_public_key_len: Some(p.max_script_public_key_len),
            mass_per_tx_byte: Some(p.mass_per_tx_byte),
            mass_per_script_pub_key_byte: Some(p.mass_per_script_pub_key_byte),
            mass_per_sig_op: Some(p.mass_per_sig_op),
            block_mass_limits: Some(p.block_mass_limits),
            block_lane_limits: Some(p.block_lane_limits),
            storage_mass_parameter: Some(p.storage_mass_parameter),
            deflationary_phase_daa_score: Some(p.deflationary_phase_daa_score),
            pre_deflationary_phase_base_subsidy: Some(p.pre_deflationary_phase_base_subsidy),
            public_rewards: Some(p.public_rewards),
            launch_chain: (!p.launch_chain.is_empty()).then(|| p.launch_chain.to_vec()),
            checkpoints: (!p.checkpoints.is_empty()).then(|| p.checkpoints.to_vec()),
            skip_proof_of_work: Some(p.skip_proof_of_work),
            max_block_level: Some(p.max_block_level),
            max_block_level_before: (p.max_block_level_before != p.max_block_level).then_some(p.max_block_level_before),
            more_levels_activation: (p.more_levels_activation != ForkActivation::always()).then_some(p.more_levels_activation),
            pooled_rewards_activation: (p.pooled_rewards_activation != ForkActivation::never()).then_some(p.pooled_rewards_activation),
            reward_payout_interval: (p.pooled_rewards_activation != ForkActivation::never()).then_some(p.reward_payout_interval),
            pruning_proof_m: Some(p.pruning_proof_m),
            blockrate: Some(p.blockrate),
            crescendo_activation: Some(p.crescendo_activation),
        }
    }
}

/// Consensus parameters. Contains settings and configurations which are consensus-sensitive.
/// Changing one of these on a network node would exclude and prevent it from reaching consensus
/// with the other unmodified nodes.
#[derive(Clone, Debug)]
pub struct Params {
    pub dns_seeders: &'static [&'static str],
    pub net: NetworkId,
    pub genesis: GenesisBlock,

    /// Timestamp deviation tolerance (in seconds)
    pub timestamp_deviation_tolerance: u64,

    /// Defines the highest allowed proof of work difficulty value for a block as a [`Uint256`]
    pub max_difficulty_target: Uint256,

    /// Highest allowed proof of work difficulty as a floating number
    pub max_difficulty_target_f64: f64,

    /// Size of the sampled block window that is used to calculate the past median time of each block
    pub past_median_time_window_size: usize,

    /// Size of the sampled block window that is used to calculate the required difficulty of each block
    pub difficulty_window_size: usize,

    /// The minimum size a difficulty window must have to trigger a DAA calculation
    pub min_difficulty_window_size: usize,

    pub coinbase_payload_script_public_key_max_len: u8,
    pub max_coinbase_payload_len: usize,

    pub max_tx_inputs: usize,
    pub max_tx_outputs: usize,
    pub max_signature_script_len: usize,
    pub max_script_public_key_len: usize,

    pub mass_per_tx_byte: u64,
    pub mass_per_script_pub_key_byte: u64,
    pub mass_per_sig_op: u64,
    pub block_mass_limits: BlockMassLimits,
    pub block_lane_limits: BlockLaneLimits,

    /// The parameter for scaling inverse KAS value to mass units (KIP-0009)
    pub storage_mass_parameter: u64,

    /// DAA score after which the pre-deflationary period switches to the deflationary period
    pub deflationary_phase_daa_score: u64,

    pub pre_deflationary_phase_base_subsidy: u64,

    /// Whether a miner may name a public script for its reward. Off on every network people use:
    /// there a reward is always paid to a shielded address, into the pool. On for the simulation
    /// network and the consensus test harness, whose inherited tests mine to public scripts.
    pub public_rewards: bool,

    /// From this DAA score on, a block's coinbase payload ends with its reward script. Kaspa lets a
    /// miner add text after it (the "extra data"), where its node wrote its version and pool
    /// software wrote its own name and the pool's; every block then said which software found it,
    /// and a pool's blocks could be picked out. Here no block says anything of the kind. The
    /// rule holds from the first block on every network.
    pub untagged_blocks_activation: ForkActivation,

    /// From this DAA score on, tokens have shielded pools: a block may hold transactions that carry a
    /// list of shielded bundles, each for a pool of its own (see `kaspa_consensus_core::shielded`),
    /// and a script may ask how much of a token such a transaction moves into or out of its pool
    /// (`OpCovPoolBalance`). Before it, both are turned down exactly as they always were. On from the
    /// first block on the test networks; never on the main network until a score is set here, which
    /// every node has to be running before the chain gets there.
    pub token_pools_activation: ForkActivation,

    /// From this DAA score on, a block pays the lower reward: the yearly table that starts at
    /// `LOWER_REWARD_INITIAL_SUBSIDY` a second and loses a thirtieth each year, in place of the one
    /// that starts three times as high and loses a tenth (see the reward schedule in
    /// `kaspa_consensus::processes::coinbase`). Both tables end under the same 21 billion. Never on
    /// the networks that are made new for each test.
    pub lower_reward_activation: ForkActivation,

    /// From this DAA score on, a chain block does not pay the blocks it merges in its own coinbase
    /// transaction. What they are owed is added up in a record of the UTXO set, by the script
    /// each miner named, and paid out whole by the coinbase transaction of a chain block every
    /// `reward_payout_interval` of blue score (see `kaspa_consensus_core::shielded::OwedRewards`).
    /// A miner that keeps one address for that long is then paid one coin for the blocks it found
    /// meanwhile, where it was paid one for each.
    pub pooled_rewards_activation: ForkActivation,

    /// How far apart, in blue score, the chain blocks are that pay out the rewards owed. Ten
    /// minutes of blocks on the networks people use: long enough that a miner holds a hundred and
    /// some coins after a day and not hundreds of thousands, short enough that nobody waits long
    /// for the first one. Read from `pooled_rewards_activation` on.
    pub reward_payout_interval: u64,

    /// The public key whose signed messages say which block is final (see
    /// `kaspa_consensus_core::fixed_point`). A node follows no chain that the block of the newest
    /// such message is not on. None where there is no such key: messages of the kind are then not
    /// listened to at all, which is also how a network lets go of its key.
    pub fixed_point_key: Option<[u8; 32]>,

    /// The network's first blocks, in order: entry `i` is the hash of the block whose blue score is
    /// `i + 1`. A block with one of these blue scores is valid only if it is that block. Every other
    /// block then has all of them in its past, so nobody can mine another chain from the genesis
    /// block, nor a block beside one of these (which would be paid the launch reward as well).
    /// A network with such a list takes no pruning proofs: a proof would let a node skip the very
    /// headers the list is checked against, unless the node names a later block of the chain as
    /// well (`checkpoints`). Empty where there is no such list.
    pub launch_chain: &'static [kaspa_hashes::Hash],

    /// Blocks of the chain that are, or will be, pruning points, named by a release whose makers
    /// read every header from the first block up to them. A pruning proof is taken only if every
    /// one of them is in the list of past pruning points that comes with it. That list is tied
    /// together from its newest entry down: the headers above a pruning point are checked to
    /// carry it, and each pruning point's header carries the ones before it. With `launch_chain`
    /// set and no block named here, no proof is taken at all.
    pub checkpoints: &'static [kaspa_hashes::Hash],
    pub skip_proof_of_work: bool,
    /// The figure a block's level is counted down from: the level is this less the bits of the
    /// block's proof of work hash, so a block's lowest level is this less the bits of the target.
    /// The pruning proof is built from the blocks of each level, and it is small only where every
    /// level up to some height has blocks in plenty: the figure has to stand above the target's
    /// bits, as 250 does on a young network.
    pub max_block_level: BlockLevel,
    /// The figure of before `more_levels_activation`, for the blocks under it
    pub max_block_level_before: BlockLevel,
    /// From this DAA score on a block's level is counted from `max_block_level`, under it from
    /// `max_block_level_before`. Always on a network that never had another figure.
    ///
    /// The main network began at 225, the figure of Kaspa's main network, whose target has some
    /// 190 bits. Its own has 240: one block in a hundred thousand was above level 0, the proof had
    /// to hold every header of the chain, and no node could take it. A block's level is not
    /// written in its header, and its parents at each level follow from the levels of the blocks
    /// before it: a node of an older build expects other parents from the second block on, and is
    /// on a chain of its own from there.
    pub more_levels_activation: ForkActivation,
    pub pruning_proof_m: u64,

    /// Blockrate-related params
    pub blockrate: BlockrateParams,

    /// Target time per block prior to the crescendo hardfork (in milliseconds).
    /// Required permanently in order to calculate the subsidy month from the current DAA score
    pub pre_crescendo_target_time_per_block: u64,

    /// Crescendo activation DAA score
    pub crescendo_activation: ForkActivation,
}

/// How a network counts the levels of its blocks (see `Params::more_levels_activation`)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockLevels {
    /// The figure levels are counted from, and the highest level there is
    pub max_block_level: BlockLevel,
    max_block_level_before: BlockLevel,
    more_levels_activation: ForkActivation,
}

impl BlockLevels {
    pub const fn new(max_block_level: BlockLevel, max_block_level_before: BlockLevel, more_levels_activation: ForkActivation) -> Self {
        Self { max_block_level, max_block_level_before, more_levels_activation }
    }

    /// The same figure for every block
    pub const fn always(max_block_level: BlockLevel) -> Self {
        Self::new(max_block_level, max_block_level, ForkActivation::always())
    }

    /// The figure the level of this header's block is counted from. The first block stands at
    /// every level, whatever the figure was when the network began.
    pub fn counted_from(&self, header: &Header) -> BlockLevel {
        if header.parents_by_level.is_empty() || self.more_levels_activation.is_active(header.daa_score) {
            self.max_block_level
        } else {
            self.max_block_level_before
        }
    }
}

impl Params {
    pub fn block_levels(&self) -> BlockLevels {
        BlockLevels::new(self.max_block_level, self.max_block_level_before, self.more_levels_activation)
    }

    /// Whether this network takes pruning proofs at all (see `launch_chain` and `checkpoints`)
    #[must_use]
    pub fn takes_pruning_proofs(&self) -> bool {
        self.launch_chain.is_empty() || !self.checkpoints.is_empty()
    }

    /// The first named checkpoint that a list of past pruning points lacks
    #[must_use]
    pub fn missing_checkpoint(&self, past_pruning_points: impl IntoIterator<Item = kaspa_hashes::Hash>) -> Option<kaspa_hashes::Hash> {
        if self.checkpoints.is_empty() {
            return None;
        }
        let listed: std::collections::HashSet<_> = past_pruning_points.into_iter().collect();
        self.checkpoints.iter().copied().find(|checkpoint| !listed.contains(checkpoint))
    }

    /// Returns the past median time sample rate
    #[inline]
    #[must_use]
    pub fn past_median_time_sample_rate(&self) -> u64 {
        self.blockrate.past_median_time_sample_rate
    }

    /// Returns the difficulty sample rate
    #[inline]
    #[must_use]
    pub fn difficulty_sample_rate(&self) -> u64 {
        self.blockrate.difficulty_sample_rate
    }

    /// Returns the target time per block (milliseconds)
    #[inline]
    #[must_use]
    pub fn target_time_per_block(&self) -> u64 {
        self.blockrate.target_time_per_block
    }

    /// Returns the expected number of blocks per second
    #[inline]
    #[must_use]
    pub fn bps(&self) -> u64 {
        1000 / self.blockrate.target_time_per_block
    }

    /// Returns the expected number of blocks per second throughout history (currently represented as [`ForkedParam`]).
    /// Required permanently in order to calculate the subsidy month from the current DAA score.
    #[inline]
    #[must_use]
    pub fn bps_history(&self) -> ForkedParam<u64> {
        ForkedParam::new(
            1000 / self.pre_crescendo_target_time_per_block,
            1000 / self.blockrate.target_time_per_block,
            self.crescendo_activation,
        )
    }

    /// Returns the cofactors for normalizing block mass dimensions.
    #[inline]
    #[must_use]
    pub fn block_mass_cofactors(&self) -> MassCofactors {
        self.block_mass_limits.cofactors()
    }

    pub fn ghostdag_k(&self) -> KType {
        self.blockrate.ghostdag_k
    }

    pub fn max_block_parents(&self) -> u8 {
        self.blockrate.max_block_parents
    }

    pub fn mergeset_size_limit(&self) -> u64 {
        self.blockrate.mergeset_size_limit
    }

    pub fn merge_depth(&self) -> u64 {
        self.blockrate.merge_depth
    }

    pub fn finality_depth(&self) -> u64 {
        self.blockrate.finality_depth
    }

    pub fn pruning_depth(&self) -> u64 {
        self.blockrate.pruning_depth
    }

    pub fn coinbase_maturity(&self) -> u64 {
        self.blockrate.coinbase_maturity
    }

    pub fn finality_duration_in_milliseconds(&self) -> u64 {
        self.blockrate.target_time_per_block * self.blockrate.finality_depth
    }

    pub fn difficulty_window_duration_in_block_units(&self) -> u64 {
        self.blockrate.difficulty_sample_rate * self.difficulty_window_size as u64
    }

    pub fn expected_difficulty_window_duration_in_milliseconds(&self) -> u64 {
        self.blockrate.target_time_per_block * self.blockrate.difficulty_sample_rate * self.difficulty_window_size as u64
    }

    /// Returns the depth at which the anticone of a chain block is final (i.e., is a permanently closed set).
    /// Based on the analysis at <https://github.com/kaspanet/docs/blob/main/Reference/prunality/Prunality.pdf>
    /// and on the decomposition of merge depth (rule R-I therein) from finality depth (φ)
    pub fn anticone_finalization_depth(&self) -> u64 {
        let anticone_finalization_depth = self.blockrate.finality_depth
            + self.blockrate.merge_depth
            + 4 * self.blockrate.mergeset_size_limit * self.blockrate.ghostdag_k as u64
            + 2 * self.blockrate.ghostdag_k as u64
            + 2;

        // In mainnet it's guaranteed that `self.pruning_depth` is greater
        // than `anticone_finalization_depth`, but for some tests we use
        // a smaller (unsafe) pruning depth, so we return the minimum of
        // the two to avoid a situation where a block can be pruned and
        // not finalized.
        min(self.blockrate.pruning_depth, anticone_finalization_depth)
    }

    pub fn block_version(&self) -> u16 {
        BLOCK_VERSION
    }

    pub fn network_name(&self) -> String {
        self.net.to_prefixed()
    }

    pub fn prefix(&self) -> Prefix {
        self.net.into()
    }

    pub fn default_p2p_port(&self) -> u16 {
        self.net.default_p2p_port()
    }

    pub fn default_rpc_port(&self) -> u16 {
        self.net.default_rpc_port()
    }

    pub fn override_params(self, overrides: OverrideParams) -> Self {
        Self {
            dns_seeders: self.dns_seeders,
            net: self.net,
            genesis: self.genesis.clone(),

            timestamp_deviation_tolerance: overrides.timestamp_deviation_tolerance.unwrap_or(self.timestamp_deviation_tolerance),

            max_difficulty_target: self.max_difficulty_target,
            max_difficulty_target_f64: self.max_difficulty_target_f64,

            difficulty_window_size: overrides.difficulty_window_size.unwrap_or(self.difficulty_window_size),
            past_median_time_window_size: overrides.past_median_time_window_size.unwrap_or(self.past_median_time_window_size),
            min_difficulty_window_size: overrides.min_difficulty_window_size.unwrap_or(self.min_difficulty_window_size),

            coinbase_payload_script_public_key_max_len: overrides
                .coinbase_payload_script_public_key_max_len
                .unwrap_or(self.coinbase_payload_script_public_key_max_len),

            max_coinbase_payload_len: overrides.max_coinbase_payload_len.unwrap_or(self.max_coinbase_payload_len),

            max_tx_inputs: overrides.max_tx_inputs.unwrap_or(self.max_tx_inputs),
            max_tx_outputs: overrides.max_tx_outputs.unwrap_or(self.max_tx_outputs),
            max_signature_script_len: overrides.max_signature_script_len.unwrap_or(self.max_signature_script_len),
            max_script_public_key_len: overrides.max_script_public_key_len.unwrap_or(self.max_script_public_key_len),
            mass_per_tx_byte: overrides.mass_per_tx_byte.unwrap_or(self.mass_per_tx_byte),
            mass_per_script_pub_key_byte: overrides.mass_per_script_pub_key_byte.unwrap_or(self.mass_per_script_pub_key_byte),
            mass_per_sig_op: overrides.mass_per_sig_op.unwrap_or(self.mass_per_sig_op),
            block_mass_limits: overrides.block_mass_limits.unwrap_or(self.block_mass_limits),
            block_lane_limits: overrides.block_lane_limits.unwrap_or(self.block_lane_limits),

            storage_mass_parameter: overrides.storage_mass_parameter.unwrap_or(self.storage_mass_parameter),

            deflationary_phase_daa_score: overrides.deflationary_phase_daa_score.unwrap_or(self.deflationary_phase_daa_score),

            pre_deflationary_phase_base_subsidy: overrides
                .pre_deflationary_phase_base_subsidy
                .unwrap_or(self.pre_deflationary_phase_base_subsidy),

            public_rewards: overrides.public_rewards.unwrap_or(self.public_rewards),

            untagged_blocks_activation: self.untagged_blocks_activation,
            token_pools_activation: self.token_pools_activation,
            lower_reward_activation: self.lower_reward_activation,
            fixed_point_key: self.fixed_point_key,

            // A list from a file lives as long as the program
            launch_chain: overrides.launch_chain.map_or(self.launch_chain, |list| &*list.leak()),
            checkpoints: overrides.checkpoints.map_or(self.checkpoints, |list| &*list.leak()),

            skip_proof_of_work: overrides.skip_proof_of_work.unwrap_or(self.skip_proof_of_work),

            max_block_level: overrides.max_block_level.unwrap_or(self.max_block_level),
            // A file that sets the figure alone sets it for every block, as it did before there were two
            max_block_level_before: overrides
                .max_block_level_before
                .or(overrides.max_block_level.filter(|_| overrides.more_levels_activation.is_none()))
                .unwrap_or(self.max_block_level_before),
            more_levels_activation: overrides.more_levels_activation.unwrap_or(self.more_levels_activation),
            pooled_rewards_activation: overrides.pooled_rewards_activation.unwrap_or(self.pooled_rewards_activation),
            reward_payout_interval: overrides.reward_payout_interval.unwrap_or(self.reward_payout_interval),

            pruning_proof_m: overrides.pruning_proof_m.unwrap_or(self.pruning_proof_m),

            blockrate: overrides.blockrate.clone().unwrap_or(self.blockrate.clone()),

            pre_crescendo_target_time_per_block: overrides
                .pre_crescendo_target_time_per_block
                .unwrap_or(self.pre_crescendo_target_time_per_block),

            crescendo_activation: overrides.crescendo_activation.unwrap_or(self.crescendo_activation),
        }
    }
}

impl Deref for Params {
    type Target = BlockrateParams;

    fn deref(&self) -> &Self::Target {
        &self.blockrate
    }
}

impl DerefMut for Params {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.blockrate
    }
}

impl From<NetworkType> for Params {
    fn from(value: NetworkType) -> Self {
        match value {
            NetworkType::Mainnet => MAINNET_PARAMS,
            NetworkType::Testnet => TESTNET_PARAMS,
            NetworkType::Devnet => DEVNET_PARAMS,
            NetworkType::Simnet => SIMNET_PARAMS,
        }
    }
}

impl From<NetworkId> for Params {
    fn from(value: NetworkId) -> Self {
        match value.network_type {
            NetworkType::Mainnet => MAINNET_PARAMS,
            NetworkType::Testnet => match value.suffix {
                Some(10) => TESTNET_PARAMS,
                Some(x) => panic!("Testnet suffix {} is not supported", x),
                None => panic!("Testnet suffix not provided"),
            },
            NetworkType::Devnet => DEVNET_PARAMS,
            NetworkType::Simnet => SIMNET_PARAMS,
        }
    }
}

/// The DAA score from which the main network has tokens with their pools and markets
pub const TOKEN_POOLS_FROM: u64 = 1_270_000;

/// The DAA score from which a block of the main network pays the lower reward (Dec 8
/// 2026). It was first set to 3,000,000, and the table's first reward is the largest that keeps the
/// whole schedule under the cap with the switch there. The switch was then moved up, with the test
/// network already paying that reward, so the reward stayed and the schedule pays a little less. A
/// lower score is safe that way; a higher one than 3,000,000 needs a lower first reward.
pub const LOWER_REWARD_FROM: u64 = 2_060_000;

/// The same for the test network, which goes first
pub const TESTNET_LOWER_REWARD_FROM: u64 = 7_900;

/// The DAA score from which a block of the main network has its level counted from 250 (see
/// `Params::more_levels_activation`). The test networks count from 250 from their first block.
pub const MORE_LEVELS_FROM: u64 = 3_000_000;

/// The public key of the main network's fixed points. The secret one is held by one node of the
/// team's and nowhere in this repository.
pub const FIXED_POINT_KEY: [u8; 32] = [
    0x47, 0x5b, 0x4f, 0xf5, 0x68, 0x36, 0xe0, 0xe0, 0x26, 0xeb, 0xb1, 0xea, 0xb0, 0x1c, 0x0a, 0xf3, 0xc7, 0xe1, 0x23, 0xc0, 0x00,
    0xf6, 0xa6, 0x62, 0xc2, 0xcf, 0xc0, 0x14, 0xcc, 0xbe, 0x9e, 0x9a,
];

/// The public key of the test network's fixed points: another key, held by that network's node
pub const TESTNET_FIXED_POINT_KEY: [u8; 32] = [
    0x01, 0x1e, 0xb8, 0xb2, 0x3b, 0xbe, 0x4e, 0xec, 0xa0, 0x57, 0xe7, 0xb0, 0x24, 0xbe, 0x53, 0x52, 0xaa, 0x6d, 0xa7, 0xf1, 0xd2,
    0xb3, 0xeb, 0xc4, 0xfa, 0x93, 0x7e, 0x27, 0x53, 0x8a, 0x05, 0xb2,
];

/// The secret key of the fixed points of the networks that are made new for a test (the simulation
/// network and the development network), for all to read: a test, or whoever runs such a network on
/// one machine, starts a node that signs with it. It says nothing on a network people use.
pub const LOCAL_FIXED_POINT_SECRET: [u8; 32] = [0x46; 32];

/// The public key that goes with `LOCAL_FIXED_POINT_SECRET`
pub const LOCAL_FIXED_POINT_KEY: [u8; 32] = [
    0x4b, 0xc2, 0xa3, 0x12, 0x65, 0x15, 0x3f, 0x07, 0xe7, 0x0e, 0x0b, 0xab, 0x08, 0x72, 0x4e, 0x6b, 0x85, 0xe2, 0x17, 0xf8, 0xcd,
    0x62, 0x8c, 0xeb, 0x62, 0x97, 0x42, 0x47, 0xbb, 0x49, 0x33, 0x82,
];

/// The DAA score from which the main network adds block rewards up and pays them at set blocks
/// (`Params::pooled_rewards_activation`)
pub const POOLED_REWARDS_FROM: u64 = 5_500_000;

/// How far apart, in blue score, the chain blocks of every network are that pay out the rewards
/// owed, unless a test sets another figure: ten minutes at ten blocks a second
pub const REWARD_PAYOUT_INTERVAL: u64 = 6_000;

pub const MAINNET_PARAMS: Params = Params {
    // A name whose addresses are the team's always-on nodes, on the network's own port. A node
    // asks for it when it starts and whenever it is short of peers; one that hides its address asks
    // through Tor. More names can be added by a release, and the addresses behind a name can change
    // without one.
    dns_seeders: &["seed.dahba.cash"],
    net: NetworkId::new(NetworkType::Mainnet),
    genesis: GENESIS,
    timestamp_deviation_tolerance: TIMESTAMP_DEVIATION_TOLERANCE,
    max_difficulty_target: MAX_DIFFICULTY_TARGET,
    max_difficulty_target_f64: MAX_DIFFICULTY_TARGET_AS_F64,
    past_median_time_window_size: MEDIAN_TIME_SAMPLED_WINDOW_SIZE as usize,
    difficulty_window_size: DIFFICULTY_SAMPLED_WINDOW_SIZE as usize,
    min_difficulty_window_size: MIN_DIFFICULTY_WINDOW_SIZE,
    coinbase_payload_script_public_key_max_len: 150,
    max_coinbase_payload_len: 204,

    // Limit the cost of calculating compute/transient/storage masses
    max_tx_inputs: 1000,
    max_tx_outputs: 1000,
    // Transient mass caps the entire block's transient footprint at 250KB, so no individual signature script can exceed it.
    max_signature_script_len: MAX_SIGNATURE_SCRIPT_LEN,
    // Retain a 10KB per-output guard; compute mass caps aggregate script-public-key bytes at roughly 45.5KB per block.
    // Note that storage mass will kick in and gradually penalize also for lower lengths (generalized KIP-0009, plurality will be high).
    max_script_public_key_len: 10_000,

    mass_per_tx_byte: 1,
    mass_per_script_pub_key_byte: 10,
    mass_per_sig_op: 1000,
    block_mass_limits: BlockMassLimits { compute: 500_000, storage: 500_000, transient: 1_000_000 },
    block_lane_limits: BlockLaneLimits { lanes_per_block: DEFAULT_LANES_PER_BLOCK_LIMIT, gas_per_lane: DEFAULT_GAS_PER_LANE_LIMIT },

    storage_mass_parameter: STORAGE_MASS_PARAMETER,

    // One minute of blocks at the launch reward, then the yearly schedule (10% less each year)
    deflationary_phase_daa_score: TenBps::deflationary_phase_daa_score(),
    pre_deflationary_phase_base_subsidy: TenBps::pre_deflationary_phase_base_subsidy(),
    public_rewards: false,
    untagged_blocks_activation: ForkActivation::always(),
    // Tokens with their pools and markets: from this block on (Dec 7 2026). Every node, miner and
    // wallet of before it has to be of a build that knows the score.
    token_pools_activation: ForkActivation::new(TOKEN_POOLS_FROM),
    // The lower reward: from this block on (Dec 8 2026). A node or miner of an older build pays and
    // expects the reward of before, and is on a chain of its own from this block.
    lower_reward_activation: ForkActivation::new(LOWER_REWARD_FROM),
    fixed_point_key: Some(FIXED_POINT_KEY),
    launch_chain: LAUNCH_CHAIN,
    checkpoints: CHECKPOINTS,
    skip_proof_of_work: false,
    // 250 from the switch on, the 225 the network began with under it
    max_block_level: 250,
    max_block_level_before: 225,
    more_levels_activation: ForkActivation::new(MORE_LEVELS_FROM),
    pooled_rewards_activation: ForkActivation::new(POOLED_REWARDS_FROM),
    reward_payout_interval: REWARD_PAYOUT_INTERVAL,
    pruning_proof_m: 1000,

    blockrate: BlockrateParams::new::<10>(),

    pre_crescendo_target_time_per_block: 1000,

    // A new chain: ten blocks a second from the first block
    crescendo_activation: ForkActivation::always(),
};

pub const TESTNET_PARAMS: Params = Params {
    // The name of the test network's always-on node, on the network's own port
    dns_seeders: &["testnet-seed.dahba.cash"],
    net: NetworkId::with_suffix(NetworkType::Testnet, 10),
    genesis: TESTNET_GENESIS,
    timestamp_deviation_tolerance: TIMESTAMP_DEVIATION_TOLERANCE,
    max_difficulty_target: MAX_DIFFICULTY_TARGET,
    max_difficulty_target_f64: MAX_DIFFICULTY_TARGET_AS_F64,
    past_median_time_window_size: MEDIAN_TIME_SAMPLED_WINDOW_SIZE as usize,
    difficulty_window_size: DIFFICULTY_SAMPLED_WINDOW_SIZE as usize,
    min_difficulty_window_size: MIN_DIFFICULTY_WINDOW_SIZE,
    coinbase_payload_script_public_key_max_len: 150,
    max_coinbase_payload_len: 204,

    // Limit the cost of calculating compute/transient/storage masses
    max_tx_inputs: 1000,
    max_tx_outputs: 1000,
    // Transient mass caps the entire block's transient footprint at 250KB, so no individual signature script can exceed it.
    max_signature_script_len: MAX_SIGNATURE_SCRIPT_LEN,
    // Retain a 10KB per-output guard; compute mass caps aggregate script-public-key bytes at roughly 45.5KB per block.
    // Note that storage mass will kick in and gradually penalize also for lower lengths (generalized KIP-0009, plurality will be high).
    max_script_public_key_len: 10_000,

    mass_per_tx_byte: 1,
    mass_per_script_pub_key_byte: 10,
    mass_per_sig_op: 1000,
    block_mass_limits: BlockMassLimits { compute: 500_000, storage: 500_000, transient: 1_000_000 },
    block_lane_limits: BlockLaneLimits { lanes_per_block: DEFAULT_LANES_PER_BLOCK_LIMIT, gas_per_lane: DEFAULT_GAS_PER_LANE_LIMIT },

    storage_mass_parameter: STORAGE_MASS_PARAMETER,
    // One minute of blocks at the launch reward, then the yearly schedule (10% less each year)
    deflationary_phase_daa_score: TenBps::deflationary_phase_daa_score(),
    pre_deflationary_phase_base_subsidy: TenBps::pre_deflationary_phase_base_subsidy(),
    public_rewards: false,
    untagged_blocks_activation: ForkActivation::always(),
    token_pools_activation: ForkActivation::always(),
    lower_reward_activation: ForkActivation::new(TESTNET_LOWER_REWARD_FROM),
    fixed_point_key: Some(TESTNET_FIXED_POINT_KEY),
    launch_chain: &[],
    checkpoints: &[],
    skip_proof_of_work: false,
    max_block_level: 250,
    max_block_level_before: 250,
    more_levels_activation: ForkActivation::always(),
    pooled_rewards_activation: ForkActivation::never(),
    reward_payout_interval: REWARD_PAYOUT_INTERVAL,
    pruning_proof_m: 1000,

    blockrate: BlockrateParams::new::<10>(),

    pre_crescendo_target_time_per_block: 1000,

    // As on the main network: ten blocks a second from the first block
    crescendo_activation: ForkActivation::always(),
};

pub const SIMNET_PARAMS: Params = Params {
    dns_seeders: &[],
    net: NetworkId::new(NetworkType::Simnet),
    genesis: SIMNET_GENESIS,
    timestamp_deviation_tolerance: TIMESTAMP_DEVIATION_TOLERANCE,
    max_difficulty_target: MAX_DIFFICULTY_TARGET,
    max_difficulty_target_f64: MAX_DIFFICULTY_TARGET_AS_F64,
    past_median_time_window_size: MEDIAN_TIME_SAMPLED_WINDOW_SIZE as usize,
    difficulty_window_size: DIFFICULTY_SAMPLED_WINDOW_SIZE as usize,
    min_difficulty_window_size: MIN_DIFFICULTY_WINDOW_SIZE,

    // The same reward schedule as the main network
    deflationary_phase_daa_score: TenBps::deflationary_phase_daa_score(),
    pre_deflationary_phase_base_subsidy: TenBps::pre_deflationary_phase_base_subsidy(),
    coinbase_payload_script_public_key_max_len: 150,
    max_coinbase_payload_len: 204,

    max_tx_inputs: 1000,
    max_tx_outputs: 1000,
    max_signature_script_len: MAX_SIGNATURE_SCRIPT_LEN,
    max_script_public_key_len: 10_000,

    mass_per_tx_byte: 1,
    mass_per_script_pub_key_byte: 10,
    mass_per_sig_op: 1000,
    // Transient mass is increased for stark proofs
    block_mass_limits: BlockMassLimits { compute: 500_000, storage: 500_000, transient: 1_000_000 },
    block_lane_limits: BlockLaneLimits { lanes_per_block: DEFAULT_LANES_PER_BLOCK_LIMIT, gas_per_lane: DEFAULT_GAS_PER_LANE_LIMIT },

    storage_mass_parameter: STORAGE_MASS_PARAMETER,

    public_rewards: true, // For simnet only, whose inherited tests and simulator mine to public scripts
    untagged_blocks_activation: ForkActivation::always(),
    token_pools_activation: ForkActivation::always(),
    lower_reward_activation: ForkActivation::never(),
    fixed_point_key: Some(LOCAL_FIXED_POINT_KEY),
    launch_chain: &[],
    checkpoints: &[],
    skip_proof_of_work: true, // For simnet only, PoW can be simulated by default
    max_block_level: 250,
    max_block_level_before: 250,
    more_levels_activation: ForkActivation::always(),
    pooled_rewards_activation: ForkActivation::never(),
    reward_payout_interval: REWARD_PAYOUT_INTERVAL,
    pruning_proof_m: PRUNING_PROOF_M,

    // For simnet, we deviate from default 10BPS configuration and allow at least 64 parents in order to support mempool benchmarks out of the box
    blockrate: BlockrateParams::new::<10>().increase_max_block_parents(64),

    pre_crescendo_target_time_per_block: TenBps::target_time_per_block(),

    crescendo_activation: ForkActivation::always(),
};

pub const DEVNET_PARAMS: Params = Params {
    dns_seeders: &[],
    net: NetworkId::new(NetworkType::Devnet),
    genesis: DEVNET_GENESIS,
    timestamp_deviation_tolerance: TIMESTAMP_DEVIATION_TOLERANCE,
    max_difficulty_target: MAX_DIFFICULTY_TARGET,
    max_difficulty_target_f64: MAX_DIFFICULTY_TARGET_AS_F64,
    past_median_time_window_size: MEDIAN_TIME_SAMPLED_WINDOW_SIZE as usize,
    difficulty_window_size: DIFFICULTY_SAMPLED_WINDOW_SIZE as usize,
    min_difficulty_window_size: MIN_DIFFICULTY_WINDOW_SIZE,
    coinbase_payload_script_public_key_max_len: 150,
    max_coinbase_payload_len: 204,

    max_tx_inputs: 1000,
    max_tx_outputs: 1000,
    max_signature_script_len: MAX_SIGNATURE_SCRIPT_LEN,
    max_script_public_key_len: 10_000,

    mass_per_tx_byte: 1,
    mass_per_script_pub_key_byte: 10,
    mass_per_sig_op: 1000,

    // Transient mass is increased for stark proofs
    block_mass_limits: BlockMassLimits { compute: 500_000, storage: 500_000, transient: 1_000_000 },
    block_lane_limits: BlockLaneLimits { lanes_per_block: DEFAULT_LANES_PER_BLOCK_LIMIT, gas_per_lane: DEFAULT_GAS_PER_LANE_LIMIT },

    storage_mass_parameter: STORAGE_MASS_PARAMETER,

    deflationary_phase_daa_score: TenBps::deflationary_phase_daa_score(),
    pre_deflationary_phase_base_subsidy: TenBps::pre_deflationary_phase_base_subsidy(),
    public_rewards: false,
    untagged_blocks_activation: ForkActivation::always(),
    token_pools_activation: ForkActivation::always(),
    lower_reward_activation: ForkActivation::never(),
    fixed_point_key: Some(LOCAL_FIXED_POINT_KEY),
    launch_chain: &[],
    checkpoints: &[],
    skip_proof_of_work: false,
    max_block_level: 250,
    max_block_level_before: 250,
    more_levels_activation: ForkActivation::always(),
    pooled_rewards_activation: ForkActivation::never(),
    reward_payout_interval: REWARD_PAYOUT_INTERVAL,
    pruning_proof_m: 1000,

    blockrate: BlockrateParams::new::<10>(),

    pre_crescendo_target_time_per_block: TenBps::target_time_per_block(),

    crescendo_activation: ForkActivation::always(),
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_params_rejects_unknown_top_level_fields() {
        let err = serde_json::from_str::<OverrideParams>(r#"{"toccata_activation":42}"#).unwrap_err();

        assert!(err.to_string().contains("unknown field `toccata_activation`"), "{err}");
    }

    #[test]
    fn override_params_rejects_unknown_nested_blockrate_fields() {
        let err = serde_json::from_str::<OverrideParams>(
            r#"{
                "blockrate": {
                    "target_time_per_block": 100,
                    "ghostdag_k": 124,
                    "past_median_time_sample_rate": 10,
                    "difficulty_sample_rate": 2,
                    "max_block_parents": 16,
                    "mergeset_size_limit": 248,
                    "merge_depth": 36000,
                    "finality_depth": 432000,
                    "pruning_depth": 1080000,
                    "coinbase_maturity": 200,
                    "unexpected": 1
                }
            }"#,
        )
        .unwrap_err();

        assert!(err.to_string().contains("unknown field `unexpected`"), "{err}");
    }

    #[test]
    fn override_params_rejects_unknown_nested_mass_limit_fields() {
        let err = serde_json::from_str::<OverrideParams>(
            r#"{
                "block_mass_limits": {
                    "storage": 500000,
                    "compute": 500000,
                    "transient": 500000,
                    "unexpected": 1
                }
            }"#,
        )
        .unwrap_err();

        assert!(err.to_string().contains("unknown field `unexpected`"), "{err}");
    }
}
