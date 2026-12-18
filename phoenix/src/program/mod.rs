pub(crate) mod event_recorder;
pub(crate) mod processor;
pub(crate) mod token_utils;
pub(crate) mod validation;

pub mod accounts;
pub mod dispatch_market;
pub mod error;
pub mod events;
pub mod instruction;
pub mod instruction_builders;
pub mod status;
pub mod system_utils;

pub use accounts::*;
pub use dispatch_market::*;
pub use error::*;
pub use events::*;
pub use instruction::*;
pub use instruction_builders::*;
pub use processor::*;
pub use validation::loaders::*;
pub use validation::*;

/// Associated token account address (replaces the `spl-associated-token-account`
/// dependency, whose versions don't line up with solana-program 1.16).
pub fn get_associated_token_address(
    wallet: &solana_program::pubkey::Pubkey,
    mint: &solana_program::pubkey::Pubkey,
) -> solana_program::pubkey::Pubkey {
    const ATA_PROGRAM: solana_program::pubkey::Pubkey =
        solana_program::pubkey!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL");
    solana_program::pubkey::Pubkey::find_program_address(
        &[wallet.as_ref(), spl_token::id().as_ref(), mint.as_ref()],
        &ATA_PROGRAM,
    )
    .0
}
