use kaspa_consensus_core::{
    BlockHashMap, BlockHashSet,
    coinbase::*,
    config::params::{ForkActivation, ForkedParam},
    errors::coinbase::{CoinbaseError, CoinbaseResult},
    shielded::{SHIELDED_RECORD_SPK_VERSION, SHIELDED_REWARD_SPK_VERSION},
    subnets,
    tx::{ScriptPublicKey, ScriptVec, Transaction, TransactionOutput},
};
use std::convert::TryInto;

use crate::{constants, model::stores::ghostdag::GhostdagData};

const LENGTH_OF_BLUE_SCORE: usize = size_of::<u64>();
const LENGTH_OF_SUBSIDY: usize = size_of::<u64>();
const LENGTH_OF_SCRIPT_PUB_KEY_VERSION: usize = size_of::<u16>();
const LENGTH_OF_SCRIPT_PUB_KEY_LENGTH: usize = size_of::<u8>();

const MIN_PAYLOAD_LENGTH: usize =
    LENGTH_OF_BLUE_SCORE + LENGTH_OF_SUBSIDY + LENGTH_OF_SCRIPT_PUB_KEY_VERSION + LENGTH_OF_SCRIPT_PUB_KEY_LENGTH;

// We define a year as 365.25 days and a month as 365.25 / 12 = 30.4375
// SECONDS_PER_MONTH = 30.4375 * 24 * 60 * 60
const SECONDS_PER_MONTH: u64 = 2629800;

// 197 years of rewards and a last year of zero
pub const SUBSIDY_BY_MONTH_TABLE_SIZE: usize = 198 * 12;
pub type SubsidyByMonthTable = [u64; SUBSIDY_BY_MONTH_TABLE_SIZE];

#[derive(Clone)]
pub struct CoinbaseManager {
    coinbase_payload_script_public_key_max_len: u8,
    max_coinbase_payload_len: usize,
    deflationary_phase_daa_score: u64,
    pre_deflationary_phase_base_subsidy: u64,
    bps_history: ForkedParam<u64>,
    /// Whether a miner may name a public script for its reward (see `Params::public_rewards`)
    public_rewards: bool,
    /// From when a block's payload ends with its reward script (see `Params::untagged_blocks_activation`)
    untagged_blocks_activation: ForkActivation,

    /// Precomputed subsidy by month tables (for before and after the Crescendo hardfork)
    subsidy_by_month_table_before: SubsidyByMonthTable,
    subsidy_by_month_table_after: SubsidyByMonthTable,

    /// The crescendo activation DAA score where BPS increased from 1 to 10.
    /// This score is required here long-term (and not only for the actual forking), in
    /// order to correctly determine the subsidy month from the live DAA score of the network   
    crescendo_activation_daa_score: u64,

    /// From when a block pays the lower reward (see `Params::lower_reward_activation`)
    lower_reward_activation: ForkActivation,
    /// What a block pays from then on, one entry for each year since the launch phase ended, down
    /// to the first year that pays nothing
    lower_reward_by_year: Vec<u64>,
}

/// Struct used to streamline payload parsing
struct PayloadParser<'a> {
    remaining: &'a [u8], // The unparsed remainder
}

impl<'a> PayloadParser<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { remaining: data }
    }

    /// Returns a slice with the first `n` bytes of `remaining`, while setting `remaining` to the remaining part
    fn take(&mut self, n: usize) -> &[u8] {
        let (segment, remaining) = self.remaining.split_at(n);
        self.remaining = remaining;
        segment
    }
}

impl CoinbaseManager {
    pub fn new(
        coinbase_payload_script_public_key_max_len: u8,
        max_coinbase_payload_len: usize,
        deflationary_phase_daa_score: u64,
        pre_deflationary_phase_base_subsidy: u64,
        bps_history: ForkedParam<u64>,
        public_rewards: bool,
        untagged_blocks_activation: ForkActivation,
        lower_reward_activation: ForkActivation,
    ) -> Self {
        // Precomputed subsidy by month table for the actual block per second rate
        // Here values are rounded up so that we keep the same number of rewarding months as in the original 1 BPS table.
        // In a 10 BPS network the rounding adds a few dozen coins to the total, which the table allows for
        // (see tests::schedule_leaves_room_under_the_cap)
        let subsidy_by_month_table_before: SubsidyByMonthTable =
            core::array::from_fn(|i| SUBSIDY_BY_MONTH_TABLE[i].div_ceil(bps_history.before()));
        let subsidy_by_month_table_after: SubsidyByMonthTable =
            core::array::from_fn(|i| SUBSIDY_BY_MONTH_TABLE[i].div_ceil(bps_history.after()));
        Self {
            coinbase_payload_script_public_key_max_len,
            max_coinbase_payload_len,
            deflationary_phase_daa_score,
            pre_deflationary_phase_base_subsidy,
            bps_history,
            public_rewards,
            untagged_blocks_activation,
            subsidy_by_month_table_before,
            subsidy_by_month_table_after,
            crescendo_activation_daa_score: bps_history.activation().daa_score(),
            lower_reward_activation,
            // Rounded up to whole sompi a block, as the tables above are
            lower_reward_by_year: lower_reward_by_year().map(|a_second| a_second.div_ceil(bps_history.after())).collect(),
        }
    }

    #[cfg(test)]
    #[inline]
    pub fn bps(&self) -> ForkedParam<u64> {
        self.bps_history
    }

    pub fn expected_coinbase_transaction<T: AsRef<[u8]>>(
        &self,
        daa_score: u64,
        miner_data: MinerData<T>,
        ghostdag_data: &GhostdagData,
        mergeset_rewards: &BlockHashMap<BlockRewardData>,
        mergeset_non_daa: &BlockHashSet,
        reward_payout: Option<&[(ScriptPublicKey, u64)]>,
    ) -> CoinbaseResult<CoinbaseTransactionTemplate> {
        // On a chain that adds its rewards up, the coinbase transaction pays the list of rewards
        // owed where its block is one that pays it out, and nothing where it is not. What the
        // block's own mergeset is owed goes on the list (`seal_owed_rewards`). Nothing of it
        // depends on who mines the block.
        if let Some(payout) = reward_payout {
            let outputs = payout.iter().map(|(script, amount)| TransactionOutput::new(*amount, script.clone())).collect();
            let subsidy = self.calc_block_subsidy(daa_score);
            let payload =
                self.serialize_coinbase_payload(&CoinbaseData { blue_score: ghostdag_data.blue_score, subsidy, miner_data })?;
            return Ok(CoinbaseTransactionTemplate {
                tx: Transaction::new(constants::TX_VERSION_TOCCATA, vec![], outputs, 0, subnets::SUBNETWORK_ID_COINBASE, 0, payload),
                has_red_reward: false,
            });
        }

        let mut outputs = Vec::with_capacity(ghostdag_data.mergeset_blues.len() + 1); // + 1 for possible red reward

        // Add an output for each mergeset blue block (∩ DAA window), paying to the script reported by the block.
        // Note that combinatorically it is nearly impossible for a blue block to be non-DAA
        for blue in ghostdag_data.mergeset_blues.iter().filter(|h| !mergeset_non_daa.contains(h)) {
            let reward_data = mergeset_rewards.get(blue).unwrap();
            if reward_data.subsidy + reward_data.total_fees > 0 {
                outputs
                    .push(TransactionOutput::new(reward_data.subsidy + reward_data.total_fees, reward_data.script_public_key.clone()));
            }
        }

        // Collect all rewards from mergeset reds ∩ DAA window and create a
        // single output rewarding all to the current block (the "merging" block)
        let mut red_reward = 0u64;

        for red in ghostdag_data.mergeset_reds.iter() {
            let reward_data = mergeset_rewards.get(red).unwrap();
            if mergeset_non_daa.contains(red) {
                red_reward += reward_data.total_fees;
            } else {
                red_reward += reward_data.subsidy + reward_data.total_fees;
            }
        }

        if red_reward > 0 {
            outputs.push(TransactionOutput::new(red_reward, miner_data.script_public_key.clone()));
        }

        // Build the current block's payload
        let subsidy = self.calc_block_subsidy(daa_score);
        let payload = self.serialize_coinbase_payload(&CoinbaseData { blue_score: ghostdag_data.blue_score, subsidy, miner_data })?;

        Ok(CoinbaseTransactionTemplate {
            tx: Transaction::new(constants::TX_VERSION_TOCCATA, vec![], outputs, 0, subnets::SUBNETWORK_ID_COINBASE, 0, payload),
            has_red_reward: red_reward > 0,
        })
    }

    /// The script a miner names is paid by the coinbase outputs of later blocks, so it has to be one an
    /// output may carry. The version of shielded pool records is not: a block naming it could not be
    /// merged by any valid block.
    fn check_script_public_key_version(version: u16) -> CoinbaseResult<()> {
        if version == SHIELDED_RECORD_SPK_VERSION {
            return Err(CoinbaseError::PayloadScriptPublicKeyReservedVersion(version));
        }
        Ok(())
    }

    /// Whether a block may name this script for its reward. A reward is paid into the shielded pool,
    /// to the shielded address the script holds; a public script passes only where the network
    /// allows public rewards. Every block is held to this when its body is validated, and so is every
    /// template built or changed here. (Writing out the payload of a block already accepted is not:
    /// that only has to reproduce what the block said.)
    pub fn check_miner_script(&self, script_public_key: &ScriptPublicKey) -> CoinbaseResult<()> {
        Self::check_script_public_key_version(script_public_key.version())?;
        if script_public_key.version() == SHIELDED_REWARD_SPK_VERSION {
            return match dahba_shielded::reward::reward_address(script_public_key.script()) {
                Some(_) => Ok(()),
                None => Err(CoinbaseError::PayloadBadRewardAddress),
            };
        }
        if self.public_rewards { Ok(()) } else { Err(CoinbaseError::PayloadPublicReward) }
    }

    /// Whether a block at this DAA score may carry this text after its reward script. From
    /// `Params::untagged_blocks_activation` on it may carry none, so nothing in a block tells which
    /// software found it or groups one pool's blocks. Checked like `check_miner_script`: on every
    /// block body, and before a template is built.
    pub fn check_untagged(&self, daa_score: u64, extra_data: &[u8]) -> CoinbaseResult<()> {
        if !extra_data.is_empty() && self.untagged_blocks_activation.is_active(daa_score) {
            return Err(CoinbaseError::PayloadTagged(extra_data.len()));
        }
        Ok(())
    }

    pub fn serialize_coinbase_payload<T: AsRef<[u8]>>(&self, data: &CoinbaseData<T>) -> CoinbaseResult<Vec<u8>> {
        Self::check_script_public_key_version(data.miner_data.script_public_key.version())?;
        let script_pub_key_len = data.miner_data.script_public_key.script().len();
        if script_pub_key_len > self.coinbase_payload_script_public_key_max_len as usize {
            return Err(CoinbaseError::PayloadScriptPublicKeyLenAboveMax(
                script_pub_key_len,
                self.coinbase_payload_script_public_key_max_len,
            ));
        }
        let payload: Vec<u8> = data.blue_score.to_le_bytes().iter().copied()                    // Blue score                   (u64)
            .chain(data.subsidy.to_le_bytes().iter().copied())                                  // Subsidy                      (u64)
            .chain(data.miner_data.script_public_key.version().to_le_bytes().iter().copied())   // Script public key version    (u16)
            .chain((script_pub_key_len as u8).to_le_bytes().iter().copied())                    // Script public key length     (u8)
            .chain(data.miner_data.script_public_key.script().iter().copied())                  // Script public key            
            .chain(data.miner_data.extra_data.as_ref().iter().copied())                         // Extra data
            .collect();

        Ok(payload)
    }

    pub fn modify_coinbase_payload<T: AsRef<[u8]>>(&self, mut payload: Vec<u8>, miner_data: &MinerData<T>) -> CoinbaseResult<Vec<u8>> {
        self.check_miner_script(&miner_data.script_public_key)?;
        let script_pub_key_len = miner_data.script_public_key.script().len();
        if script_pub_key_len > self.coinbase_payload_script_public_key_max_len as usize {
            return Err(CoinbaseError::PayloadScriptPublicKeyLenAboveMax(
                script_pub_key_len,
                self.coinbase_payload_script_public_key_max_len,
            ));
        }

        // Keep only blue score and subsidy. Note that truncate does not modify capacity, so
        // the usual case where the payloads are the same size will not trigger a reallocation
        payload.truncate(LENGTH_OF_BLUE_SCORE + LENGTH_OF_SUBSIDY);
        payload.extend(
            miner_data.script_public_key.version().to_le_bytes().iter().copied() // Script public key version (u16)
                .chain((script_pub_key_len as u8).to_le_bytes().iter().copied()) // Script public key length  (u8)
                .chain(miner_data.script_public_key.script().iter().copied())    // Script public key
                .chain(miner_data.extra_data.as_ref().iter().copied()), // Extra data
        );

        Ok(payload)
    }

    pub fn deserialize_coinbase_payload<'a>(&self, payload: &'a [u8]) -> CoinbaseResult<CoinbaseData<&'a [u8]>> {
        if payload.len() < MIN_PAYLOAD_LENGTH {
            return Err(CoinbaseError::PayloadLenBelowMin(payload.len(), MIN_PAYLOAD_LENGTH));
        }

        if payload.len() > self.max_coinbase_payload_len {
            return Err(CoinbaseError::PayloadLenAboveMax(payload.len(), self.max_coinbase_payload_len));
        }

        let mut parser = PayloadParser::new(payload);

        let blue_score = u64::from_le_bytes(parser.take(LENGTH_OF_BLUE_SCORE).try_into().unwrap());
        let subsidy = u64::from_le_bytes(parser.take(LENGTH_OF_SUBSIDY).try_into().unwrap());
        let script_pub_key_version = u16::from_le_bytes(parser.take(LENGTH_OF_SCRIPT_PUB_KEY_VERSION).try_into().unwrap());
        let script_pub_key_len = u8::from_le_bytes(parser.take(LENGTH_OF_SCRIPT_PUB_KEY_LENGTH).try_into().unwrap());

        Self::check_script_public_key_version(script_pub_key_version)?;

        if script_pub_key_len > self.coinbase_payload_script_public_key_max_len {
            return Err(CoinbaseError::PayloadScriptPublicKeyLenAboveMax(
                script_pub_key_len as usize,
                self.coinbase_payload_script_public_key_max_len,
            ));
        }

        if parser.remaining.len() < script_pub_key_len as usize {
            return Err(CoinbaseError::PayloadCantContainScriptPublicKey(
                payload.len(),
                MIN_PAYLOAD_LENGTH + script_pub_key_len as usize,
            ));
        }

        let script_public_key =
            ScriptPublicKey::new(script_pub_key_version, ScriptVec::from_slice(parser.take(script_pub_key_len as usize)));
        let extra_data = parser.remaining;

        Ok(CoinbaseData { blue_score, subsidy, miner_data: MinerData { script_public_key, extra_data } })
    }

    pub fn calc_block_subsidy(&self, daa_score: u64) -> u64 {
        if daa_score < self.deflationary_phase_daa_score {
            return self.pre_deflationary_phase_base_subsidy;
        }

        let subsidy_month = self.subsidy_month(daa_score) as usize;
        if self.lower_reward_activation.is_active(daa_score) {
            // Past the table's last year a block pays nothing
            return self.lower_reward_by_year.get(subsidy_month / 12).copied().unwrap_or(0);
        }
        let subsidy_table = if self.bps_history.activation().is_active(daa_score) {
            &self.subsidy_by_month_table_after
        } else {
            &self.subsidy_by_month_table_before
        };
        subsidy_table[subsidy_month.min(subsidy_table.len() - 1)]
    }

    /// Get the subsidy month as function of the current DAA score.
    ///
    /// Note that this function is called only if daa_score >= self.deflationary_phase_daa_score
    fn subsidy_month(&self, daa_score: u64) -> u64 {
        let seconds_since_deflationary_phase_started = if self.crescendo_activation_daa_score < self.deflationary_phase_daa_score {
            // crescendo_activation < deflationary_phase <= daa_score (activated before deflation)
            (daa_score - self.deflationary_phase_daa_score) / self.bps_history.after()
        } else if daa_score < self.crescendo_activation_daa_score {
            // deflationary_phase <= daa_score < crescendo_activation (pre activation)
            (daa_score - self.deflationary_phase_daa_score) / self.bps_history.before()
        } else {
            // Else - deflationary_phase <= crescendo_activation <= daa_score.
            // Count seconds differently before and after Crescendo activation
            (self.crescendo_activation_daa_score - self.deflationary_phase_daa_score) / self.bps_history.before()
                + (daa_score - self.crescendo_activation_daa_score) / self.bps_history.after()
        };

        seconds_since_deflationary_phase_started / SECONDS_PER_MONTH
    }

    #[cfg(test)]
    pub fn legacy_calc_block_subsidy(&self, daa_score: u64) -> u64 {
        if daa_score < self.deflationary_phase_daa_score {
            return self.pre_deflationary_phase_base_subsidy;
        }

        // Note that this calculation implicitly assumes that block per second = 1 (by assuming daa score diff is in second units).
        let months_since_deflationary_phase_started = (daa_score - self.deflationary_phase_daa_score) / SECONDS_PER_MONTH;
        assert!(months_since_deflationary_phase_started <= usize::MAX as u64);
        let months_since_deflationary_phase_started: usize = months_since_deflationary_phase_started as usize;
        if months_since_deflationary_phase_started >= SUBSIDY_BY_MONTH_TABLE.len() {
            *SUBSIDY_BY_MONTH_TABLE.last().unwrap()
        } else {
            SUBSIDY_BY_MONTH_TABLE[months_since_deflationary_phase_started]
        }
    }
}

/*
    The reward schedule has two parts.

    1. The launch phase: the first minute of blocks (`deflationary_phase_daa_score` of them, 600 at 10 blocks per
       second) each pay the same reward (`pre_deflationary_phase_base_subsidy`), 6,650,000 coins. That is
       3,990,000,000 coins in all, 19% of 21 billion.

    2. After it, this table: the reward per second for each month, one value per year. The first year pays
       `DEFLATIONARY_PHASE_INITIAL_SUBSIDY` a second, and each year after pays nine tenths of the year before
       (rounded down): the reward stays the same for a year and is then cut by 10%, once a year. It reaches zero
       after 197 years; the table's last year is the zero that every later block gets. At 10 blocks per second
       (each block gets a tenth of the entry, rounded up) the table pays 17,003,339,998.36560000 coins.

    Together that is 6,660,000 coins short of 21 billion, on purpose. A block is paid by its place in the DAG, and
    blocks found at the same moment just before the reward steps down all get the higher reward. At most 2K rewarded
    blocks can sit beyond a step (K is the GHOSTDAG parameter, 124 at 10 blocks per second): up to K blue blocks in
    the mergeset of the first chain block past the step, and up to K more blue blocks beside that chain block.

    - The yearly steps of the table are covered in full: all of them together are no more than the table's first
      reward, so they can add at most 2K of those, about 1,336 coins. 10,000 coins of the room are for this.
    - The end of the launch phase is NOT covered in full. Each block found beside the last launch block adds
      6,650,000 coins, and covering 2K of them would take 1,649,200,000 coins (7.9% of the supply) out of the
      schedule. The room holds one such block. With more than one the total passes 21 billion. How many there
      were is a fact of the chain from then on: count the blocks whose reward is the launch reward. No block
      was found beside one of the main network's launch blocks, and the node names them.

    The starting value is the largest that leaves this room.

    3. The lower reward (Dec 2026). From the DAA score `Params::lower_reward_activation` on, a block is paid
       by a second table in place of the one above: `LOWER_REWARD_INITIAL_SUBSIDY` a second in the first
       year, and each year after twenty-nine thirtieths of the year before (rounded down). Its years are
       the same years as the first table's, counted from the end of the launch phase, so the first step
       down comes one year after the launch whenever the switch was. It pays for 546 years.

       The first table paid a third of its coins in its first four years. This one starts at a third of
       that reward and gives the coins out over a far longer time: half of them are out after 20 years.
       The total is the same. On the main network the launch phase, the blocks of the first table up to
       the switch and all of this table together pay 20,989,962,419.08880000 coins, under the same room
       as before (and 3,377,570 under what a switch at 3,000,000 would have paid, see below). The step down at the switch is covered by that room like a yearly step: the blocks
       found at the same moment around it get the higher reward, and all the steps there will ever be
       still add up to no more than 2K times the first table's first reward.

       The starting value is the largest that leaves the room with the switch at 3,000,000, the score
       the main network was first given. Its switch was then moved up and the value kept, which pays
       less and so stays under the room. A later score needs a lower value, worked out again (the test
       `the_lower_reward_leaves_the_same_room` says by how much it misses).
*/
const DEFLATIONARY_PHASE_INITIAL_SUBSIDY: u64 = 5_388_033_310;

/// What the lower reward's table pays a second in its first year: 17.94872903 coins
const LOWER_REWARD_INITIAL_SUBSIDY: u64 = 1_794_872_903;

/// The lower reward a second, year by year, until it is nothing
fn lower_reward_by_year() -> impl Iterator<Item = u64> {
    std::iter::successors(Some(LOWER_REWARD_INITIAL_SUBSIDY), |reward| Some(reward * 29 / 30)).take_while(|reward| *reward > 0)
}

const SUBSIDY_BY_MONTH_TABLE: [u64; SUBSIDY_BY_MONTH_TABLE_SIZE] = subsidy_by_month_table();

const fn subsidy_by_month_table() -> [u64; SUBSIDY_BY_MONTH_TABLE_SIZE] {
    let mut table = [0; SUBSIDY_BY_MONTH_TABLE_SIZE];
    let mut reward = DEFLATIONARY_PHASE_INITIAL_SUBSIDY;
    let mut month = 0;
    while month < SUBSIDY_BY_MONTH_TABLE_SIZE {
        table[month] = reward;
        month += 1;
        if month % 12 == 0 {
            reward = reward * 9 / 10;
        }
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{DEVNET_PARAMS, MAINNET_PARAMS, TESTNET_PARAMS};
    use kaspa_consensus_core::{
        config::params::{ForkActivation, Params, SIMNET_PARAMS},
        constants::{MAX_SOMPI, SOMPI_PER_KASPA},
        network::{NetworkId, NetworkType},
        tx::scriptvec,
    };

    #[test]
    fn calc_high_bps_total_rewards_delta() {
        let legacy_cbm = create_legacy_manager();
        let pre_deflationary_rewards = legacy_cbm.pre_deflationary_phase_base_subsidy * legacy_cbm.deflationary_phase_daa_score;
        let total_rewards: u64 = pre_deflationary_rewards + SUBSIDY_BY_MONTH_TABLE.iter().map(|x| x * SECONDS_PER_MONTH).sum::<u64>();
        let testnet_11_bps = SIMNET_PARAMS.bps();
        let total_high_bps_rewards_rounded_up: u64 = pre_deflationary_rewards
            + SUBSIDY_BY_MONTH_TABLE.iter().map(|x| (x.div_ceil(testnet_11_bps) * testnet_11_bps) * SECONDS_PER_MONTH).sum::<u64>();

        let cbm = create_manager(&SIMNET_PARAMS);
        let total_high_bps_rewards: u64 = pre_deflationary_rewards
            + cbm.subsidy_by_month_table_before.iter().map(|x| x * SECONDS_PER_MONTH * cbm.bps().before()).sum::<u64>();
        assert_eq!(total_high_bps_rewards_rounded_up, total_high_bps_rewards, "subsidy adjusted to bps must be rounded up");

        let delta = total_high_bps_rewards as i64 - total_rewards as i64;

        println!("Total rewards: {} sompi => {} DAH", total_rewards, total_rewards / SOMPI_PER_KASPA);
        println!("Total high bps rewards: {} sompi => {} DAH", total_high_bps_rewards, total_high_bps_rewards / SOMPI_PER_KASPA);
        println!("Delta: {} sompi => {} DAH", delta, delta / SOMPI_PER_KASPA as i64);
    }

    /// The launch phase pays 19% of the supply in one minute of blocks, and the whole schedule stays
    /// 6,660,000 coins under 21 billion: the room for blocks found at the same moment around a step in the
    /// reward, which all get the higher one. It covers every yearly step in full and one block beside
    /// the end of the launch phase (see the comment on the table).
    #[test]
    fn schedule_leaves_room_under_the_cap() {
        const ROOM: u64 = 6_660_000 * SOMPI_PER_KASPA;
        const NINETEEN_PERCENT: u64 = MAX_SOMPI / 100 * 19;
        const LAUNCH_BLOCKS_COVERED: u64 = 1;
        for network_id in NetworkId::iter() {
            // The first table by itself, as if no block ever paid the lower reward
            let mut params: Params = network_id.into();
            params.lower_reward_activation = ForkActivation::never();
            let cbm = create_manager(&params);
            let bps = cbm.bps().after();

            let (launch_blocks, launch_reward) = (params.deflationary_phase_daa_score, params.pre_deflationary_phase_base_subsidy);
            assert_eq!(launch_blocks, 60 * bps, "{network_id}: one minute of blocks");
            let launch = launch_blocks * launch_reward;
            assert_eq!(launch, NINETEEN_PERCENT, "{network_id}: the launch phase pays {launch}");

            let table: u64 = cbm.subsidy_by_month_table_after.iter().map(|per_block| per_block * bps * SECONDS_PER_MONTH).sum();
            let paid = launch + table;
            assert!(paid <= MAX_SOMPI - ROOM, "{network_id}: the schedule pays {paid}");
            // One more sompi a block through one year is about 3.2 coins: the schedule cannot be relied
            // on to land closer to the room than a step or two of that
            assert!(
                paid > MAX_SOMPI - ROOM - 7 * SOMPI_PER_KASPA,
                "{network_id}: the table starts at the largest reward that leaves the room"
            );
            let widest = 2 * params.ghostdag_k() as u64;
            assert!(
                LAUNCH_BLOCKS_COVERED * launch_reward + widest * cbm.subsidy_by_month_table_after[0] <= ROOM,
                "{network_id}: the room covers one block beside the end of the launch phase, and the widest the DAG can be at the yearly steps"
            );

            // The reward as the blocks go by
            assert_eq!(cbm.calc_block_subsidy(1), launch_reward);
            assert_eq!(cbm.calc_block_subsidy(launch_blocks - 1), launch_reward);
            assert_eq!(cbm.calc_block_subsidy(launch_blocks), cbm.subsidy_by_month_table_after[0]);
            assert_eq!(cbm.calc_block_subsidy(launch_blocks + 12 * SECONDS_PER_MONTH * bps - 1), cbm.subsidy_by_month_table_after[0]);
            assert_eq!(cbm.calc_block_subsidy(launch_blocks + 12 * SECONDS_PER_MONTH * bps), cbm.subsidy_by_month_table_after[12]);
            assert_eq!(launch_reward, 665_000_000_000_000, "6,650,000 coins a block");
            assert_eq!(cbm.subsidy_by_month_table_after[0], 538_803_331, "5.38803331 coins a block");
            assert_eq!(cbm.subsidy_by_month_table_after[11], 538_803_331, "the same all year");
            assert_eq!(cbm.subsidy_by_month_table_after[12], 484_922_998, "10% less from the second year");
            assert_eq!(cbm.subsidy_by_month_table_after[24], 436_430_699, "and 10% less again from the third");
            assert_eq!(cbm.subsidy_by_month_table_after[197 * 12 - 1], 1, "the 197th year still pays");
            assert_eq!(cbm.subsidy_by_month_table_after[197 * 12], 0, "nothing after it");
            assert_eq!(*cbm.subsidy_by_month_table_after.last().unwrap(), 0, "blocks past the table get nothing");
        }
    }

    /// The lower reward: what a block pays around the switch and at the yearly steps, and that the launch
    /// phase, the first table's blocks up to the switch and the whole second table stay under 21 billion
    /// by the same room. On the main network the table also starts at the largest reward that does.
    #[test]
    fn the_lower_reward_leaves_the_same_room() {
        use kaspa_consensus_core::config::params::LOWER_REWARD_FROM;
        const ROOM: u64 = 6_660_000 * SOMPI_PER_KASPA;
        const BLOCKS_PER_YEAR: u64 = 12 * SECONDS_PER_MONTH * 10;

        let main: Params = NetworkId::new(NetworkType::Mainnet).into();
        assert_eq!(main.lower_reward_activation, ForkActivation::new(LOWER_REWARD_FROM));
        // Never on the networks that tests make new, whose tests count the first table's rewards
        assert_eq!(SIMNET_PARAMS.lower_reward_activation, ForkActivation::never());
        assert_eq!(DEVNET_PARAMS.lower_reward_activation, ForkActivation::never());

        // What the whole schedule pays with the switch at `from`
        let paid = |params: &Params, from: u64| -> u128 {
            let cbm = create_manager(params);
            let launch_blocks = params.deflationary_phase_daa_score;
            assert!(from > launch_blocks && from < launch_blocks + BLOCKS_PER_YEAR, "the switch is in the first year");
            let launch = launch_blocks as u128 * params.pre_deflationary_phase_base_subsidy as u128;
            let first_table = (from - launch_blocks) as u128 * cbm.subsidy_by_month_table_after[0] as u128;
            let second_table: u128 = cbm
                .lower_reward_by_year
                .iter()
                .enumerate()
                .map(|(year, a_block)| {
                    let blocks = if year == 0 { BLOCKS_PER_YEAR - (from - launch_blocks) } else { BLOCKS_PER_YEAR };
                    *a_block as u128 * blocks as u128
                })
                .sum();
            launch + first_table + second_table
        };

        // The first reward was worked out for a switch at 3,000,000, where it is the largest that leaves
        // the room. One sompi more a block is ten more a second in the table's first year, and every
        // later year grows with it: about 94 coins over the 546 years. It cannot land closer than that.
        let worked_out_for = paid(&main, 3_000_000);
        assert_eq!(worked_out_for, 2_099_333_998_986_480_000, "20,993,339,989.86480000 coins");
        assert!(worked_out_for <= (MAX_SOMPI - ROOM) as u128);
        assert!(worked_out_for > (MAX_SOMPI - ROOM - 100 * SOMPI_PER_KASPA) as u128, "the largest first reward that leaves the room");
        // The switch came sooner, with the same reward: each block between the two scores pays the
        // lower reward in place of the higher one, so the schedule pays that much less
        let total = paid(&main, LOWER_REWARD_FROM);
        assert_eq!(total, 2_098_996_241_908_880_000, "20,989,962,419.08880000 coins in all");
        assert_eq!(worked_out_for - total, (3_000_000 - LOWER_REWARD_FROM) as u128 * (538_803_331 - 179_487_291));
        assert!(total <= (MAX_SOMPI - ROOM) as u128);

        // The reward as the blocks go by
        let cbm = create_manager(&main);
        let launch_blocks = main.deflationary_phase_daa_score;
        assert_eq!(cbm.calc_block_subsidy(launch_blocks - 1), 665_000_000_000_000, "the launch phase is as it was");
        assert_eq!(cbm.calc_block_subsidy(launch_blocks), 538_803_331);
        assert_eq!(cbm.calc_block_subsidy(LOWER_REWARD_FROM - 1), 538_803_331, "5.38803331 coins up to the switch");
        assert_eq!(cbm.calc_block_subsidy(LOWER_REWARD_FROM), 179_487_291, "1.79487291 coins from it");
        assert_eq!(cbm.calc_block_subsidy(launch_blocks + BLOCKS_PER_YEAR - 1), 179_487_291, "the same to the end of the first year");
        assert_eq!(cbm.calc_block_subsidy(launch_blocks + BLOCKS_PER_YEAR), 173_504_381, "a thirtieth less in the second");
        assert_eq!(cbm.calc_block_subsidy(launch_blocks + 2 * BLOCKS_PER_YEAR), 167_720_902, "and again in the third");
        assert_eq!(cbm.lower_reward_by_year.len(), 546, "546 years of rewards");
        assert_eq!(cbm.calc_block_subsidy(launch_blocks + 546 * BLOCKS_PER_YEAR - 1), 1, "the last of them pays a sompi a block");
        assert_eq!(cbm.calc_block_subsidy(launch_blocks + 546 * BLOCKS_PER_YEAR), 0, "nothing after it");
        assert_eq!(cbm.calc_block_subsidy(u64::MAX), 0);
        // What a day pays at ten blocks a second
        assert_eq!(179_487_291u64 * 10 * 86_400 / SOMPI_PER_KASPA, 1_550_770, "coins a day at ten blocks a second");

        // The test network switches at a score of its own. Its coins are worth nothing and its launch
        // phase is long over, so it is held to the cap, not to the room.
        let testnet: Params = NetworkId::with_suffix(NetworkType::Testnet, 10).into();
        let from = testnet.lower_reward_activation;
        if from != ForkActivation::never() && from != ForkActivation::always() {
            assert!(paid(&testnet, from.daa_score()) <= MAX_SOMPI as u128);
        }

        // A manager that is never switched pays the first table for good
        let mut never = main.clone();
        never.lower_reward_activation = ForkActivation::never();
        assert_eq!(create_manager(&never).calc_block_subsidy(LOWER_REWARD_FROM), 538_803_331);
    }

    #[test]
    fn subsidy_by_month_table_test() {
        let cbm = create_legacy_manager();
        cbm.subsidy_by_month_table_before.iter().enumerate().for_each(|(i, x)| {
            assert_eq!(SUBSIDY_BY_MONTH_TABLE[i], *x, "for 1 BPS, const table and precomputed values must match");
        });

        for network_id in NetworkId::iter() {
            let cbm = create_manager(&network_id.into());
            cbm.subsidy_by_month_table_before.iter().enumerate().for_each(|(i, x)| {
                assert_eq!(
                    SUBSIDY_BY_MONTH_TABLE[i].div_ceil(cbm.bps().before()),
                    *x,
                    "{}: locally computed and precomputed values must match",
                    network_id
                );
            });
            cbm.subsidy_by_month_table_after.iter().enumerate().for_each(|(i, x)| {
                assert_eq!(
                    SUBSIDY_BY_MONTH_TABLE[i].div_ceil(cbm.bps().after()),
                    *x,
                    "{}: locally computed and precomputed values must match",
                    network_id
                );
            });
        }
    }

    /// Takes over 60 seconds, run with the following command line:
    /// `cargo test --release --package kaspa-consensus --lib -- processes::coinbase::tests::verify_crescendo_emission_schedule --exact --nocapture --ignored`
    #[test]
    #[ignore = "long"]
    fn verify_crescendo_emission_schedule() {
        // No need to loop over all nets since the relevant params are only
        // deflation and activation DAA scores (and the test is long anyway)
        for network_id in [NetworkId::new(NetworkType::Mainnet)] {
            let mut params: Params = network_id.into();
            params.crescendo_activation = ForkActivation::never();
            let cbm = create_manager(&params);
            let (baseline_epochs, baseline_total) = calculate_emission(cbm);

            let mut activations = vec![10000, 33444444, 120727479];
            for network_id in NetworkId::iter() {
                let activation = Params::from(network_id).crescendo_activation;
                if activation != ForkActivation::never() && activation != ForkActivation::always() {
                    activations.push(activation.daa_score());
                }
            }

            // Loop over a few random activation points + specified activation points for all nets
            for activation in activations {
                params.crescendo_activation = ForkActivation::new(activation);
                let cbm = create_manager(&params);
                let (new_epochs, new_total) = calculate_emission(cbm);

                // Epochs only represents the number of times the subsidy changed (lower after activation due to rounding)
                println!("BASELINE:\t{}\tepochs, total emission: {}", baseline_epochs, baseline_total);
                println!("CRESCENDO:\t{}\tepochs, total emission: {}, activation: {}", new_epochs, new_total, activation);

                let diff = (new_total as i64 - baseline_total as i64) / SOMPI_PER_KASPA as i64;
                assert!(diff.abs() <= 51, "activation: {}", activation);
                println!("DIFF (KAS): {}", diff);
            }
        }
    }

    fn calculate_emission(cbm: CoinbaseManager) -> (u64, u64) {
        let activation = cbm.bps().activation().daa_score();
        let mut current = 0;
        let mut total = 0;
        let mut epoch = 0u64;
        let mut prev = cbm.calc_block_subsidy(0);
        loop {
            let subsidy = cbm.calc_block_subsidy(current);
            // Pre activation we expect the legacy calc (1bps)
            if current < activation {
                assert_eq!(cbm.legacy_calc_block_subsidy(current), subsidy);
            }
            if subsidy == 0 {
                break;
            }
            total += subsidy;
            if subsidy != prev {
                println!("epoch: {}, subsidy: {}", epoch, subsidy);
                prev = subsidy;
                epoch += 1;
            }
            current += 1;
        }

        (epoch, total)
    }

    #[test]
    fn subsidy_test() {
        // Per second: the launch phase's reward, and the first entry of the yearly table
        const PRE_DEFLATIONARY_PHASE_BASE_SUBSIDY: u64 = 6_650_000_000_000_000;
        const DEFLATIONARY_PHASE_INITIAL_SUBSIDY: u64 = 5388033310;
        const SECONDS_PER_MONTH: u64 = 2629800;
        const SECONDS_PER_YEAR: u64 = SECONDS_PER_MONTH * 12;

        for network_id in NetworkId::iter() {
            let mut params: Params = network_id.into();
            if params.crescendo_activation != ForkActivation::always() {
                // We test activation scenarios in verify_crescendo_emission_schedule
                params.crescendo_activation = ForkActivation::never();
            }
            // The first table (the lower reward has its own test)
            params.lower_reward_activation = ForkActivation::never();
            let cbm = create_manager(&params);
            let bps = params.bps_history().before();

            let pre_deflationary_phase_base_subsidy = PRE_DEFLATIONARY_PHASE_BASE_SUBSIDY / bps;
            // The per-second reward after the given number of yearly 10% cuts, as paid per block
            let cut = |years: u32| (0..years).fold(DEFLATIONARY_PHASE_INITIAL_SUBSIDY, |reward, _| reward * 9 / 10).div_ceil(bps);
            let deflationary_phase_initial_subsidy = cut(0);
            let blocks_per_year = SECONDS_PER_YEAR * bps;

            struct Test {
                name: &'static str,
                daa_score: u64,
                expected: u64,
            }

            let mut tests = vec![
                Test {
                    name: "first mined block",
                    daa_score: 1,
                    expected: if params.deflationary_phase_daa_score > 0 {
                        pre_deflationary_phase_base_subsidy
                    } else {
                        deflationary_phase_initial_subsidy
                    },
                },
                Test {
                    name: "start of deflationary phase",
                    daa_score: params.deflationary_phase_daa_score,
                    expected: deflationary_phase_initial_subsidy,
                },
                Test {
                    name: "after one yearly cut",
                    daa_score: params.deflationary_phase_daa_score + blocks_per_year,
                    expected: cut(1),
                },
                Test {
                    name: "after 2 yearly cuts",
                    daa_score: params.deflationary_phase_daa_score + 2 * blocks_per_year,
                    expected: cut(2),
                },
                Test {
                    name: "after 5 yearly cuts",
                    daa_score: params.deflationary_phase_daa_score + 5 * blocks_per_year,
                    expected: cut(5),
                },
                Test {
                    name: "after 32 yearly cuts",
                    daa_score: params.deflationary_phase_daa_score + 32 * blocks_per_year,
                    expected: cut(32),
                },
                Test {
                    name: "just before subsidy depleted",
                    daa_score: params.deflationary_phase_daa_score + 196 * blocks_per_year,
                    expected: 1,
                },
                Test {
                    name: "after subsidy depleted",
                    daa_score: params.deflationary_phase_daa_score + 197 * blocks_per_year,
                    expected: 0,
                },
            ];

            if params.deflationary_phase_daa_score > 0 {
                tests.push(Test {
                    name: "before deflationary phase",
                    daa_score: params.deflationary_phase_daa_score - 1,
                    expected: pre_deflationary_phase_base_subsidy,
                });
            }

            for t in tests {
                assert_eq!(cbm.calc_block_subsidy(t.daa_score), t.expected, "{} test '{}' failed", network_id, t.name);
                if bps == 1 {
                    assert_eq!(cbm.legacy_calc_block_subsidy(t.daa_score), t.expected, "{} test '{}' failed", network_id, t.name);
                }
            }
        }
    }

    #[test]
    fn payload_serialization_test() {
        let cbm = create_manager(&MAINNET_PARAMS);

        let script_data = [33u8, 255];
        let extra_data = [2u8, 3];
        let data = CoinbaseData {
            blue_score: 56,
            subsidy: 44000000000,
            miner_data: MinerData {
                script_public_key: ScriptPublicKey::new(0, ScriptVec::from_slice(&script_data)),
                extra_data: &extra_data as &[u8],
            },
        };

        let payload = cbm.serialize_coinbase_payload(&data).unwrap();
        let deserialized_data = cbm.deserialize_coinbase_payload(&payload).unwrap();

        assert_eq!(data, deserialized_data);

        // Test an actual mainnet payload
        let payload_hex =
            "b612c90100000000041a763e07000000000022202b32443ff740012157716d81216d09aebc39e5493c93a7181d92cb756c02c560ac302e31322e382f";
        let mut payload = vec![0u8; payload_hex.len() / 2];
        faster_hex::hex_decode(payload_hex.as_bytes(), &mut payload).unwrap();
        let deserialized_data = cbm.deserialize_coinbase_payload(&payload).unwrap();

        let expected_data = CoinbaseData {
            blue_score: 29954742,
            subsidy: 31112698372,
            miner_data: MinerData {
                script_public_key: ScriptPublicKey::new(
                    0,
                    scriptvec![
                        32, 43, 50, 68, 63, 247, 64, 1, 33, 87, 113, 109, 129, 33, 109, 9, 174, 188, 57, 229, 73, 60, 147, 167, 24,
                        29, 146, 203, 117, 108, 2, 197, 96, 172,
                    ],
                ),
                extra_data: &[48u8, 46, 49, 50, 46, 56, 47] as &[u8],
            },
        };
        assert_eq!(expected_data, deserialized_data);
    }

    /// A miner cannot name the script version of shielded pool records: the coinbase of any block
    /// merging its block would have to pay to it, and no transaction may.
    #[test]
    fn reserved_script_version_in_payload_test() {
        let cbm = create_manager(&MAINNET_PARAMS);
        let data = |version| CoinbaseData {
            blue_score: 56,
            subsidy: 44000000000,
            miner_data: MinerData { script_public_key: ScriptPublicKey::new(version, scriptvec![33, 255]), extra_data: &[] as &[u8] },
        };
        let is_reserved = |err| matches!(err, CoinbaseError::PayloadScriptPublicKeyReservedVersion(u16::MAX));

        assert!(cbm.serialize_coinbase_payload(&data(u16::MAX)).is_err_and(is_reserved));
        let payload = cbm.serialize_coinbase_payload(&data(0)).unwrap();
        assert!(cbm.modify_coinbase_payload(payload.clone(), &data(u16::MAX).miner_data).is_err_and(is_reserved));

        // What a miner building the bytes by hand would send
        let mut forged = payload;
        forged[16..18].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(cbm.deserialize_coinbase_payload(&forged).is_err_and(is_reserved));
        forged[16..18].copy_from_slice(&(u16::MAX - 1).to_le_bytes());
        assert!(cbm.deserialize_coinbase_payload(&forged).is_ok());
    }

    /// On the networks people use a block names a shielded address for its reward and nothing else
    #[test]
    fn a_reward_is_paid_to_a_shielded_address() {
        let params = &MAINNET_PARAMS;
        assert!(!params.public_rewards && !DEVNET_PARAMS.public_rewards && !TESTNET_PARAMS.public_rewards);
        let cbm = CoinbaseManager::new(
            params.coinbase_payload_script_public_key_max_len,
            params.max_coinbase_payload_len,
            params.deflationary_phase_daa_score,
            params.pre_deflationary_phase_base_subsidy,
            params.bps_history(),
            params.public_rewards,
            params.untagged_blocks_activation,
            params.lower_reward_activation,
        );
        let private = dahba_shielded::reward::template_only_script();
        let public = ScriptPublicKey::new(0, scriptvec![33, 255]);
        let not_an_address = kaspa_consensus_core::shielded::reward_script(&[0xff; 43]);
        let too_short = ScriptPublicKey::new(SHIELDED_REWARD_SPK_VERSION, ScriptVec::from_slice(&private.script()[1..]));
        let data = |script_public_key: &ScriptPublicKey| CoinbaseData {
            blue_score: 56,
            subsidy: 44000000000,
            miner_data: MinerData { script_public_key: script_public_key.clone(), extra_data: &[] as &[u8] },
        };

        assert_eq!(cbm.check_miner_script(&private), Ok(()));
        assert_eq!(cbm.check_miner_script(&public), Err(CoinbaseError::PayloadPublicReward));
        assert_eq!(cbm.check_miner_script(&not_an_address), Err(CoinbaseError::PayloadBadRewardAddress));
        assert_eq!(cbm.check_miner_script(&too_short), Err(CoinbaseError::PayloadBadRewardAddress));

        // A template is not changed to name a script no block may name
        let payload = cbm.serialize_coinbase_payload(&data(&private)).unwrap();
        assert_eq!(cbm.deserialize_coinbase_payload(&payload).unwrap().miner_data.script_public_key, private);
        assert_eq!(cbm.modify_coinbase_payload(payload.clone(), &data(&public).miner_data), Err(CoinbaseError::PayloadPublicReward));
        assert_eq!(
            cbm.modify_coinbase_payload(payload.clone(), &data(&not_an_address).miner_data),
            Err(CoinbaseError::PayloadBadRewardAddress)
        );

        // The reward of a merged block is an output carrying the script that block named
        let mut ghostdag_data = GhostdagData::default();
        let merged = kaspa_hashes::Hash::from_bytes([3; 32]);
        ghostdag_data.mergeset_blues = std::sync::Arc::new(vec![merged]);
        let mut mergeset_rewards = BlockHashMap::default();
        mergeset_rewards.insert(merged, BlockRewardData::new(700, 5, private.clone()));
        let template = cbm
            .expected_coinbase_transaction(
                100,
                data(&private).miner_data,
                &ghostdag_data,
                &mergeset_rewards,
                &Default::default(),
                None,
            )
            .unwrap();
        assert_eq!(template.tx.outputs.len(), 1);
        assert_eq!((template.tx.outputs[0].value, &template.tx.outputs[0].script_public_key), (705, &private));

        // Where a network allows public rewards, both kinds pass and a bad address still does not
        let permissive = create_manager(&SIMNET_PARAMS);
        let simnet = &SIMNET_PARAMS;
        assert!(simnet.public_rewards);
        assert_eq!(permissive.check_miner_script(&public), Ok(()));
        assert_eq!(permissive.check_miner_script(&private), Ok(()));
        assert_eq!(permissive.check_miner_script(&not_an_address), Err(CoinbaseError::PayloadBadRewardAddress));
    }

    #[test]
    fn modify_payload_test() {
        let cbm = create_manager(&MAINNET_PARAMS);

        let script_data = [33u8, 255];
        let extra_data = [2u8, 3, 23, 98];
        let data = CoinbaseData {
            blue_score: 56345,
            subsidy: 44000000000,
            miner_data: MinerData {
                script_public_key: ScriptPublicKey::new(0, ScriptVec::from_slice(&script_data)),
                extra_data: &extra_data,
            },
        };

        let data2 = CoinbaseData {
            blue_score: data.blue_score,
            subsidy: data.subsidy,
            miner_data: MinerData {
                // Modify only miner data
                script_public_key: ScriptPublicKey::new(0, ScriptVec::from_slice(&[33u8, 255, 33])),
                extra_data: &[2u8, 3, 23, 98, 34, 34] as &[u8],
            },
        };

        let mut payload = cbm.serialize_coinbase_payload(&data).unwrap();
        payload = cbm.modify_coinbase_payload(payload, &data2.miner_data).unwrap(); // Update the payload with the modified miner data
        let deserialized_data = cbm.deserialize_coinbase_payload(&payload).unwrap();

        assert_eq!(data2, deserialized_data);
    }

    #[test]
    fn expected_coinbase_transaction_uses_toccata_version() {
        let params = MAINNET_PARAMS.clone();
        let cbm = create_manager(&params);
        let miner_data = MinerData::new(ScriptPublicKey::new(0, scriptvec![1, 2, 3]), vec![4, 5, 6]);
        let ghostdag_data = GhostdagData::default();
        let mergeset_rewards = Default::default();
        let mergeset_non_daa = Default::default();

        let tx =
            cbm.expected_coinbase_transaction(100, miner_data, &ghostdag_data, &mergeset_rewards, &mergeset_non_daa, None).unwrap();

        assert_eq!(tx.tx.version, constants::TX_VERSION_TOCCATA);
    }

    /// No block carries a tag after its reward script, on any network, from the first block
    #[test]
    fn blocks_carry_no_tag() {
        let tag = b"2.1.0/RK-Stratum/somepool";
        for params in [&MAINNET_PARAMS, &TESTNET_PARAMS, &DEVNET_PARAMS, &SIMNET_PARAMS] {
            let cbm = create_manager(params);
            for daa_score in [0, 1, 100_000, u64::MAX] {
                assert_eq!(cbm.check_untagged(daa_score, b"2.1.0/"), Err(CoinbaseError::PayloadTagged(6)));
                assert_eq!(cbm.check_untagged(daa_score, tag), Err(CoinbaseError::PayloadTagged(tag.len())));
                assert_eq!(cbm.check_untagged(daa_score, &[]), Ok(()));
            }
        }
    }

    fn create_manager(params: &Params) -> CoinbaseManager {
        CoinbaseManager::new(
            params.coinbase_payload_script_public_key_max_len,
            params.max_coinbase_payload_len,
            params.deflationary_phase_daa_score,
            params.pre_deflationary_phase_base_subsidy,
            params.bps_history(),
            // These tests are about payload bytes and amounts, with the public scripts they came with
            true,
            params.untagged_blocks_activation,
            params.lower_reward_activation,
        )
    }

    /// Return a CoinbaseManager with legacy golang 1 BPS properties
    fn create_legacy_manager() -> CoinbaseManager {
        CoinbaseManager::new(
            150,
            204,
            15778800 - 259200,
            50000000000,
            ForkedParam::new_const(1),
            true,
            ForkActivation::never(),
            ForkActivation::never(),
        )
    }
}
