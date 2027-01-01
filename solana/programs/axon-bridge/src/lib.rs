//! Solana side of the Axon Sepolia <-> Solana route.
//!
//! `SolanaVault` on Sepolia locks TT; this program mints the matching wTT. Burning wTT here
//! lets the relayer release TT from the vault. Amounts are wTT base units (9 decimals), so
//! 1 unit equals 1e9 TT base units.

use anchor_lang::prelude::*;
use anchor_lang::solana_program::bpf_loader_upgradeable;
use anchor_spl::{
    associated_token::AssociatedToken,
    token::{self, Burn, Mint, MintTo, Token, TokenAccount},
};

declare_id!("qRHSMJTZ8rMehGBPv94cbPQmwFbEBhUm4BBNFo8dFKB");

pub const WRAPPED_DECIMALS: u8 = 9;
pub const BURN_DOMAIN: &[u8] = b"AXON_SOLANA_TO_SEPOLIA_V1";

#[program]
pub mod axon_bridge {
    use super::*;

    /// Creates the config and the wTT mint. Only the program's upgrade authority can call this,
    /// so nobody can front-run the deployment and make themselves admin.
    pub fn initialize(
        ctx: Context<Initialize>,
        relayer: Pubkey,
        min_transfer: u64,
        max_transfer: u64,
    ) -> Result<()> {
        require_keys_neq!(relayer, Pubkey::default(), BridgeError::InvalidRelayer);
        check_limits(min_transfer, max_transfer)?;

        ctx.accounts.config.set_inner(Config {
            admin: ctx.accounts.admin.key(),
            pending_admin: None,
            relayer,
            mint: ctx.accounts.mint.key(),
            min_transfer,
            max_transfer,
            burn_nonce: 0,
            paused: false,
            bump: ctx.bumps.config,
        });
        Ok(())
    }

    /// Mints wTT for a lock on Sepolia. The `processed` account makes each ID usable once.
    pub fn mint_wrapped(
        ctx: Context<MintWrapped>,
        transfer_id: [u8; 32],
        amount: u64,
    ) -> Result<()> {
        ctx.accounts.config.check_transfer(amount)?;
        ctx.accounts.processed.bump = ctx.bumps.processed;

        let seeds: &[&[u8]] = &[Config::SEED, &[ctx.accounts.config.bump]];
        token::mint_to(
            CpiContext::new_with_signer(
                ctx.accounts.token_program.key(),
                MintTo {
                    mint: ctx.accounts.mint.to_account_info(),
                    to: ctx.accounts.recipient_token.to_account_info(),
                    authority: ctx.accounts.config.to_account_info(),
                },
                &[seeds],
            ),
            amount,
        )?;

        emit_cpi!(Minted {
            transfer_id,
            recipient: ctx.accounts.recipient.key(),
            amount,
        });
        Ok(())
    }

    /// Burns wTT so the relayer releases TT to `eth_recipient` on Sepolia.
    pub fn burn_wrapped(
        ctx: Context<BurnWrapped>,
        amount: u64,
        eth_recipient: [u8; 20],
    ) -> Result<()> {
        require!(eth_recipient != [0u8; 20], BridgeError::InvalidRecipient);
        ctx.accounts.config.check_transfer(amount)?;

        let nonce = ctx.accounts.config.burn_nonce;
        ctx.accounts.config.burn_nonce = nonce.checked_add(1).ok_or(BridgeError::NonceOverflow)?;

        token::burn(
            CpiContext::new(
                ctx.accounts.token_program.key(),
                Burn {
                    mint: ctx.accounts.mint.to_account_info(),
                    from: ctx.accounts.owner_token.to_account_info(),
                    authority: ctx.accounts.owner.to_account_info(),
                },
            ),
            amount,
        )?;

        let sender = ctx.accounts.owner.key();
        emit_cpi!(Burned {
            transfer_id: burn_transfer_id(nonce, &sender, &eth_recipient, amount),
            sender,
            eth_recipient,
            amount,
            nonce,
        });
        Ok(())
    }

    /// Names the next admin, who takes over by calling `accept_admin`. Until then nothing changes,
    /// so a mistyped key cannot lock everyone out. `None` cancels a pending change.
    pub fn propose_admin(ctx: Context<AdminOnly>, new_admin: Option<Pubkey>) -> Result<()> {
        ctx.accounts.config.pending_admin = new_admin;
        Ok(())
    }

    pub fn accept_admin(ctx: Context<AcceptAdmin>) -> Result<()> {
        let config = &mut ctx.accounts.config;
        config.admin = ctx.accounts.new_admin.key();
        config.pending_admin = None;
        Ok(())
    }

    pub fn set_relayer(ctx: Context<AdminOnly>, new_relayer: Pubkey) -> Result<()> {
        require_keys_neq!(new_relayer, Pubkey::default(), BridgeError::InvalidRelayer);
        ctx.accounts.config.relayer = new_relayer;
        Ok(())
    }

    pub fn set_paused(ctx: Context<AdminOnly>, paused: bool) -> Result<()> {
        ctx.accounts.config.paused = paused;
        Ok(())
    }

    pub fn set_transfer_limits(
        ctx: Context<AdminOnly>,
        min_transfer: u64,
        max_transfer: u64,
    ) -> Result<()> {
        check_limits(min_transfer, max_transfer)?;
        ctx.accounts.config.min_transfer = min_transfer;
        ctx.accounts.config.max_transfer = max_transfer;
        Ok(())
    }
}

/// keccak256(domain || program id || nonce LE || sender || eth recipient || amount LE).
/// Every field has a fixed length, so the encoding is unambiguous.
pub fn burn_transfer_id(
    nonce: u64,
    sender: &Pubkey,
    eth_recipient: &[u8; 20],
    amount: u64,
) -> [u8; 32] {
    solana_keccak_hasher::hashv(&[
        BURN_DOMAIN,
        crate::ID.as_ref(),
        &nonce.to_le_bytes(),
        sender.as_ref(),
        eth_recipient,
        &amount.to_le_bytes(),
    ])
    .to_bytes()
}

fn check_limits(min_transfer: u64, max_transfer: u64) -> Result<()> {
    require!(
        min_transfer > 0 && min_transfer <= max_transfer,
        BridgeError::InvalidLimits
    );
    Ok(())
}

#[account]
#[derive(InitSpace)]
pub struct Config {
    pub admin: Pubkey,
    pub pending_admin: Option<Pubkey>,
    pub relayer: Pubkey,
    pub mint: Pubkey,
    pub min_transfer: u64,
    pub max_transfer: u64,
    pub burn_nonce: u64,
    pub paused: bool,
    pub bump: u8,
}

impl Config {
    pub const SEED: &'static [u8] = b"config";

    fn check_transfer(&self, amount: u64) -> Result<()> {
        require!(!self.paused, BridgeError::Paused);
        require!(amount >= self.min_transfer, BridgeError::AmountBelowMinimum);
        require!(amount <= self.max_transfer, BridgeError::AmountAboveMaximum);
        Ok(())
    }
}

/// Exists only if its transfer ID has been minted.
#[account]
#[derive(InitSpace)]
pub struct ProcessedTransfer {
    pub bump: u8,
}

impl ProcessedTransfer {
    pub const SEED: &'static [u8] = b"processed";
}

pub const MINT_SEED: &[u8] = b"mint";

#[derive(Accounts)]
pub struct Initialize<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(
        init,
        payer = admin,
        space = 8 + Config::INIT_SPACE,
        seeds = [Config::SEED],
        bump
    )]
    pub config: Account<'info, Config>,
    #[account(
        init,
        payer = admin,
        seeds = [MINT_SEED],
        bump,
        mint::decimals = WRAPPED_DECIMALS,
        mint::authority = config,
    )]
    pub mint: Account<'info, Mint>,
    #[account(
        seeds = [crate::ID.as_ref()],
        bump,
        seeds::program = bpf_loader_upgradeable::ID,
        constraint = program_data.upgrade_authority_address == Some(admin.key())
            @ BridgeError::Unauthorized,
    )]
    pub program_data: Account<'info, ProgramData>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[event_cpi]
#[derive(Accounts)]
#[instruction(transfer_id: [u8; 32])]
pub struct MintWrapped<'info> {
    #[account(mut)]
    pub relayer: Signer<'info>,
    #[account(
        seeds = [Config::SEED],
        bump = config.bump,
        has_one = relayer @ BridgeError::Unauthorized,
        has_one = mint,
    )]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub mint: Account<'info, Mint>,
    #[account(
        init,
        payer = relayer,
        space = 8 + ProcessedTransfer::INIT_SPACE,
        seeds = [ProcessedTransfer::SEED, transfer_id.as_ref()],
        bump
    )]
    pub processed: Account<'info, ProcessedTransfer>,
    /// CHECK: any wallet may receive wTT; it is only used to derive the token account.
    pub recipient: UncheckedAccount<'info>,
    #[account(
        init_if_needed,
        payer = relayer,
        associated_token::mint = mint,
        associated_token::authority = recipient,
    )]
    pub recipient_token: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
    pub associated_token_program: Program<'info, AssociatedToken>,
    pub system_program: Program<'info, System>,
}

#[event_cpi]
#[derive(Accounts)]
pub struct BurnWrapped<'info> {
    pub owner: Signer<'info>,
    #[account(
        mut,
        seeds = [Config::SEED],
        bump = config.bump,
        has_one = mint,
    )]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub mint: Account<'info, Mint>,
    #[account(mut, token::mint = mint, token::authority = owner)]
    pub owner_token: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct AdminOnly<'info> {
    pub admin: Signer<'info>,
    #[account(
        mut,
        seeds = [Config::SEED],
        bump = config.bump,
        has_one = admin @ BridgeError::Unauthorized,
    )]
    pub config: Account<'info, Config>,
}

#[derive(Accounts)]
pub struct AcceptAdmin<'info> {
    pub new_admin: Signer<'info>,
    #[account(
        mut,
        seeds = [Config::SEED],
        bump = config.bump,
        constraint = config.pending_admin == Some(new_admin.key()) @ BridgeError::Unauthorized,
    )]
    pub config: Account<'info, Config>,
}

#[event]
pub struct Minted {
    pub transfer_id: [u8; 32],
    pub recipient: Pubkey,
    pub amount: u64,
}

#[event]
pub struct Burned {
    pub transfer_id: [u8; 32],
    pub sender: Pubkey,
    pub eth_recipient: [u8; 20],
    pub amount: u64,
    pub nonce: u64,
}

#[error_code]
pub enum BridgeError {
    #[msg("Caller is not authorized")]
    Unauthorized,
    #[msg("Bridge is paused")]
    Paused,
    #[msg("Amount is below the minimum")]
    AmountBelowMinimum,
    #[msg("Amount is above the maximum")]
    AmountAboveMaximum,
    #[msg("Minimum must be positive and no larger than maximum")]
    InvalidLimits,
    #[msg("Relayer cannot be the default address")]
    InvalidRelayer,
    #[msg("Ethereum recipient cannot be the zero address")]
    InvalidRecipient,
    #[msg("Burn nonce overflow")]
    NonceOverflow,
}
