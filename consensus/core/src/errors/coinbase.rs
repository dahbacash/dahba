use thiserror::Error;

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum CoinbaseError {
    #[error("coinbase payload length is {0} while the minimum allowed length is {1}")]
    PayloadLenBelowMin(usize, usize),

    #[error("coinbase payload length is {0} while the maximum allowed length is {1}")]
    PayloadLenAboveMax(usize, usize),

    #[error("coinbase payload script public key length is {0} while the maximum allowed length is {1}")]
    PayloadScriptPublicKeyLenAboveMax(usize, u8),

    #[error(
        "coinbase payload length is {0} bytes but it needs to be at least {1} bytes long in order to accommodate the script public key"
    )]
    PayloadCantContainScriptPublicKey(usize, usize),

    #[error("coinbase payload script public key version {0} is reserved")]
    PayloadScriptPublicKeyReservedVersion(u16),

    #[error("coinbase payload does not name a valid shielded address for the block reward")]
    PayloadBadRewardAddress,

    #[error("coinbase payload names a public script for the block reward, and this network pays rewards to shielded addresses only")]
    PayloadPublicReward,

    #[error("coinbase payload carries {0} bytes after the reward script, and blocks on this network carry no tag")]
    PayloadTagged(usize),
}

pub type CoinbaseResult<T> = std::result::Result<T, CoinbaseError>;
