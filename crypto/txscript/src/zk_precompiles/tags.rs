use kaspa_consensus_core::mass::{Gram, ScriptUnits};

use crate::zk_precompiles::error::ZkIntegrityError;

#[derive(Copy, Clone)]
#[repr(u8)]
/// The supported ZK proof tags
pub enum ZkTag {
    Groth16 = 0x20,
    /// Refused on Dahba: no byte of a script reads as this tag (see `TryFrom<u8>` below)
    #[deprecated(note = "Vulnerable to RISC Zero GHSA-g6qg-9j8p-7j87. Do not use for new deployments.")]
    R0Succinct = 0x21,
}

impl TryFrom<u8> for ZkTag {
    type Error = ZkIntegrityError;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x20 => Ok(ZkTag::Groth16),
            // RISC Zero's succinct proofs are refused. The circuit their verifier checks accepts
            // forged claims (GHSA-g6qg-9j8p-7j87), so a coin locked behind one could be taken by
            // anyone. Kaspa keeps the tag for the scripts already on its chain; Dahba has none, and
            // refuses it with no switch. Every reader of a tag comes through here
            0x21 => Err(ZkIntegrityError::RefusedTag(value)),
            _ => Err(ZkIntegrityError::UnknownTag(value)),
        }
    }
}

impl ZkTag {
    /// Returns the cost (in script-units) associated with the ZK tag.
    /// Prices are based on benchmarks and estimations of verification complexity.
    ///
    /// Values are priced in script units.
    #[allow(deprecated)]
    pub fn cost(&self) -> ScriptUnits {
        match self {
            ZkTag::Groth16 => Gram(1000 * 140),
            ZkTag::R0Succinct => Gram(1000 * 250),
        }
        .into()
    }

    pub fn max_cost() -> ScriptUnits {
        Gram(1000 * 250).into() // The highest cost among supported tags
    }
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use kaspa_consensus_core::{
        config::params::MAINNET_PARAMS,
        mass::{SCRIPT_UNITS_PER_GRAM, ScriptUnits},
    };

    use super::ZkTag;
    use crate::zk_precompiles::{compute_zk_cost, error::ZkIntegrityError};

    #[test]
    fn groth16_is_the_only_tag_a_script_can_name() {
        assert!(matches!(ZkTag::try_from(0x20), Ok(ZkTag::Groth16)));
        assert!(matches!(ZkTag::try_from(0x21), Err(ZkIntegrityError::RefusedTag(0x21))));
        for byte in (0..=u8::MAX).filter(|byte| ![0x20, 0x21].contains(byte)) {
            assert!(matches!(ZkTag::try_from(byte), Err(ZkIntegrityError::UnknownTag(unknown)) if unknown == byte));
        }
    }

    #[test]
    fn a_refused_tag_keeps_its_price() {
        // What a script that names the refused tag is charged up front is what it was before
        assert_eq!(compute_zk_cost(0x21), ZkTag::R0Succinct.cost());
        assert_eq!(compute_zk_cost(0x21), ZkTag::max_cost());
    }

    fn expected_max_cost() -> ScriptUnits {
        let mut max_cost = ScriptUnits(0);

        for tag in [ZkTag::Groth16, ZkTag::R0Succinct] {
            // Intentionally exhaustive match so adding a new enum variant
            // fails to compile until this list is updated.
            let cost = match tag {
                ZkTag::Groth16 => ZkTag::Groth16.cost(),
                ZkTag::R0Succinct => ZkTag::R0Succinct.cost(),
            };

            if cost > max_cost {
                max_cost = cost;
            }
        }

        max_cost
    }

    #[test]
    fn max_cost_matches_hardcoded_value() {
        assert_eq!(ZkTag::max_cost(), expected_max_cost());
    }

    fn cost_block_capacity(tag: ZkTag) -> u64 {
        let compute_mass_limit = MAINNET_PARAMS.block_mass_limits.compute;
        let cost_in_compute_mass = u64::from(tag.cost()) / SCRIPT_UNITS_PER_GRAM;
        compute_mass_limit / cost_in_compute_mass
    }

    #[test]
    fn groth16_cost_block_capacity_matches_hardcoded_value() {
        assert_eq!(cost_block_capacity(ZkTag::Groth16), 3);
    }

    #[test]
    fn r0_succinct_cost_block_capacity_matches_hardcoded_value() {
        assert_eq!(cost_block_capacity(ZkTag::R0Succinct), 2);
    }
}
