//! Runs the compiled program in LiteSVM. Build it first with `anchor build`.

use anchor_lang::{
    prelude::Pubkey,
    solana_program::{
        bpf_loader_upgradeable,
        instruction::{AccountMeta, Instruction},
    },
    AccountDeserialize, AnchorDeserialize, Discriminator, InstructionData, ToAccountMetas,
};
use anchor_spl::{
    associated_token::{self, get_associated_token_address},
    token::{self, Mint, TokenAccount},
};
use axon_bridge::{burn_transfer_id, Burned, Config, Minted, BURN_DOMAIN, MINT_SEED};
use litesvm::{types::TransactionMetadata, LiteSVM};
use solana_keypair::Keypair;
use solana_message::{Message, VersionedMessage};
use solana_signer::Signer;
use solana_transaction::versioned::VersionedTransaction;

const UNIT: u64 = 1_000_000_000;
const MIN: u64 = UNIT;
const MAX: u64 = 10_000 * UNIT;
const ETH: [u8; 20] = [0xAB; 20];
const SYSTEM: Pubkey = anchor_lang::system_program::ID;

struct Bridge {
    svm: LiteSVM,
    admin: Keypair,
    relayer: Keypair,
    user: Keypair,
}

fn pda(seeds: &[&[u8]]) -> Pubkey {
    Pubkey::find_program_address(seeds, &axon_bridge::ID).0
}
fn config() -> Pubkey {
    pda(&[Config::SEED])
}
fn mint() -> Pubkey {
    pda(&[MINT_SEED])
}
fn event_authority() -> Pubkey {
    pda(&[b"__event_authority"])
}
fn program_data() -> Pubkey {
    Pubkey::find_program_address(&[axon_bridge::ID.as_ref()], &bpf_loader_upgradeable::ID).0
}

fn ix(accounts: Vec<AccountMeta>, data: impl InstructionData) -> Instruction {
    Instruction::new_with_bytes(axon_bridge::ID, &data.data(), accounts)
}

impl Bridge {
    /// Deploys the program with `admin` as upgrade authority, without initializing it.
    fn deploy() -> Self {
        let mut svm = LiteSVM::new();
        let (admin, relayer, user) = (Keypair::new(), Keypair::new(), Keypair::new());
        for key in [&admin, &relayer, &user] {
            svm.airdrop(&key.pubkey(), 10 * UNIT).unwrap();
        }
        svm.add_program(
            axon_bridge::ID,
            include_bytes!("../../../target/deploy/axon_bridge.so"),
        )
        .unwrap();

        // LiteSVM deploys without an upgrade authority. ProgramData layout:
        // u32 variant, u64 slot, then Option<Pubkey> at byte 12.
        let mut account = svm.get_account(&program_data()).unwrap();
        account.data[12] = 1;
        account.data[13..45].copy_from_slice(admin.pubkey().as_ref());
        svm.set_account(program_data(), account).unwrap();

        Self {
            svm,
            admin,
            relayer,
            user,
        }
    }

    fn new() -> Self {
        let mut bridge = Self::deploy();
        let admin = bridge.admin.insecure_clone();
        bridge.initialize(&admin, MIN, MAX).unwrap();
        bridge
    }

    fn send(&mut self, ix: Instruction, signer: &Keypair) -> Result<TransactionMetadata, String> {
        self.svm.expire_blockhash();
        let msg = Message::new_with_blockhash(
            &[ix],
            Some(&signer.pubkey()),
            &self.svm.latest_blockhash(),
        );
        let tx = VersionedTransaction::try_new(VersionedMessage::Legacy(msg), &[signer]).unwrap();
        self.svm
            .send_transaction(tx)
            .map_err(|e| format!("{:?} {}", e.err, e.meta.logs.join("\n")))
    }

    fn initialize(
        &mut self,
        signer: &Keypair,
        min_transfer: u64,
        max_transfer: u64,
    ) -> Result<TransactionMetadata, String> {
        let accounts = axon_bridge::accounts::Initialize {
            admin: signer.pubkey(),
            config: config(),
            mint: mint(),
            program_data: program_data(),
            token_program: token::ID,
            system_program: SYSTEM,
        };
        let data = axon_bridge::instruction::Initialize {
            relayer: self.relayer.pubkey(),
            min_transfer,
            max_transfer,
        };
        self.send(ix(accounts.to_account_metas(None), data), signer)
    }

    fn mint_as(
        &mut self,
        signer: &Keypair,
        id: [u8; 32],
        amount: u64,
    ) -> Result<TransactionMetadata, String> {
        let recipient = self.user.pubkey();
        let accounts = axon_bridge::accounts::MintWrapped {
            relayer: signer.pubkey(),
            config: config(),
            mint: mint(),
            processed: pda(&[b"processed", &id]),
            recipient,
            recipient_token: get_associated_token_address(&recipient, &mint()),
            token_program: token::ID,
            associated_token_program: associated_token::ID,
            system_program: SYSTEM,
            event_authority: event_authority(),
            program: axon_bridge::ID,
        };
        let data = axon_bridge::instruction::MintWrapped {
            transfer_id: id,
            amount,
        };
        self.send(ix(accounts.to_account_metas(None), data), signer)
    }

    fn mint(&mut self, id: u8, amount: u64) -> Result<TransactionMetadata, String> {
        let relayer = self.relayer.insecure_clone();
        self.mint_as(&relayer, [id; 32], amount)
    }

    /// `signer` tries to burn from the user's token account.
    fn burn_as(
        &mut self,
        signer: &Keypair,
        amount: u64,
        eth_recipient: [u8; 20],
    ) -> Result<TransactionMetadata, String> {
        let accounts = axon_bridge::accounts::BurnWrapped {
            owner: signer.pubkey(),
            config: config(),
            mint: mint(),
            owner_token: get_associated_token_address(&self.user.pubkey(), &mint()),
            token_program: token::ID,
            event_authority: event_authority(),
            program: axon_bridge::ID,
        };
        let data = axon_bridge::instruction::BurnWrapped {
            amount,
            eth_recipient,
        };
        self.send(ix(accounts.to_account_metas(None), data), signer)
    }

    fn burn(&mut self, amount: u64) -> Result<TransactionMetadata, String> {
        let user = self.user.insecure_clone();
        self.burn_as(&user, amount, ETH)
    }

    fn admin_call(
        &mut self,
        signer: &Keypair,
        data: impl InstructionData,
    ) -> Result<TransactionMetadata, String> {
        let accounts = axon_bridge::accounts::AdminOnly {
            admin: signer.pubkey(),
            config: config(),
        };
        self.send(ix(accounts.to_account_metas(None), data), signer)
    }

    fn accept_admin(&mut self, signer: &Keypair) -> Result<TransactionMetadata, String> {
        let accounts = axon_bridge::accounts::AcceptAdmin {
            new_admin: signer.pubkey(),
            config: config(),
        };
        let data = axon_bridge::instruction::AcceptAdmin {};
        self.send(ix(accounts.to_account_metas(None), data), signer)
    }

    fn read<T: AccountDeserialize>(&self, address: &Pubkey) -> T {
        let account = self.svm.get_account(address).unwrap();
        T::try_deserialize(&mut account.data.as_slice()).unwrap()
    }

    fn balance(&self) -> u64 {
        let address = get_associated_token_address(&self.user.pubkey(), &mint());
        self.read::<TokenAccount>(&address).amount
    }

    fn supply(&self) -> u64 {
        self.read::<Mint>(&mint()).supply
    }
}

/// Reads an `emit_cpi!` event the way the watcher will: from inner instruction data,
/// after the 8-byte event-CPI tag and the 8-byte event discriminator.
fn event<T: AnchorDeserialize + Discriminator>(meta: &TransactionMetadata) -> T {
    meta.inner_instructions
        .iter()
        .flatten()
        .find_map(|inner| {
            let data = inner.instruction.data.get(8..)?;
            let body = data.strip_prefix(T::DISCRIMINATOR)?;
            T::try_from_slice(body).ok()
        })
        .expect("event not found")
}

#[track_caller]
fn assert_fails(result: Result<TransactionMetadata, String>, expected: &str) {
    let error = result.err().expect("transaction should have failed");
    assert!(
        error.contains(expected),
        "expected {expected:?}, got:\n{error}"
    );
}

#[test]
fn initialize_sets_config_and_mint() {
    let bridge = Bridge::new();
    let cfg: Config = bridge.read(&config());
    assert_eq!(cfg.admin, bridge.admin.pubkey());
    assert_eq!(cfg.relayer, bridge.relayer.pubkey());
    assert_eq!((cfg.min_transfer, cfg.max_transfer), (MIN, MAX));
    assert!(!cfg.paused);

    let wtt: Mint = bridge.read(&mint());
    assert_eq!(wtt.decimals, 9);
    assert_eq!(wtt.supply, 0);
    assert_eq!(wtt.mint_authority.unwrap(), config());
    assert!(wtt.freeze_authority.is_none());
}

#[test]
fn only_upgrade_authority_can_initialize_once() {
    let mut bridge = Bridge::deploy();
    let (admin, user) = (bridge.admin.insecure_clone(), bridge.user.insecure_clone());
    assert_fails(bridge.initialize(&user, MIN, MAX), "Unauthorized");
    assert_fails(bridge.initialize(&admin, 0, MAX), "InvalidLimits");
    assert_fails(bridge.initialize(&admin, MAX, MIN), "InvalidLimits");
    bridge.initialize(&admin, MIN, MAX).unwrap();
    assert_fails(bridge.initialize(&admin, MIN, MAX), "already in use");
}

#[test]
fn mint_credits_recipient_and_emits() {
    let mut bridge = Bridge::new();
    let meta = bridge.mint(1, 100 * UNIT).unwrap();
    assert_eq!(bridge.balance(), 100 * UNIT);

    let minted: Minted = event(&meta);
    assert_eq!(minted.transfer_id, [1; 32]);
    assert_eq!(minted.recipient, bridge.user.pubkey());
    assert_eq!(minted.amount, 100 * UNIT);

    // A second transfer reuses the existing token account.
    bridge.mint(2, 5 * UNIT).unwrap();
    assert_eq!(bridge.supply(), 105 * UNIT);
}

#[test]
fn mint_cannot_be_replayed() {
    let mut bridge = Bridge::new();
    bridge.mint(1, 100 * UNIT).unwrap();
    assert_fails(bridge.mint(1, 100 * UNIT), "already in use");
    assert_fails(bridge.mint(1, 50 * UNIT), "already in use");
    assert_eq!(bridge.supply(), 100 * UNIT);
}

/// Someone could send lamports to a future `processed` address to try to block a mint.
#[test]
fn prefunding_the_processed_account_does_not_block_a_mint() {
    let mut bridge = Bridge::new();
    bridge
        .svm
        .airdrop(&pda(&[b"processed", &[1; 32]]), UNIT)
        .unwrap();
    bridge.mint(1, 100 * UNIT).unwrap();
    assert_fails(bridge.mint(1, 100 * UNIT), "already in use");
}

#[test]
fn only_relayer_can_mint() {
    let mut bridge = Bridge::new();
    for signer in [bridge.user.insecure_clone(), bridge.admin.insecure_clone()] {
        assert_fails(bridge.mint_as(&signer, [1; 32], UNIT), "Unauthorized");
    }
}

#[test]
fn mint_enforces_limits_and_leaves_id_usable() {
    let mut bridge = Bridge::new();
    assert_fails(bridge.mint(1, MIN - 1), "AmountBelowMinimum");
    assert_fails(bridge.mint(1, MAX + 1), "AmountAboveMaximum");
    bridge.mint(1, MIN).unwrap();
    bridge.mint(2, MAX).unwrap();
}

#[test]
fn burn_destroys_tokens_and_emits() {
    let mut bridge = Bridge::new();
    bridge.mint(1, 100 * UNIT).unwrap();
    let meta = bridge.burn(40 * UNIT).unwrap();
    assert_eq!(bridge.balance(), 60 * UNIT);
    assert_eq!(bridge.supply(), 60 * UNIT);

    let burned: Burned = event(&meta);
    let sender = bridge.user.pubkey();
    assert_eq!(burned.sender, sender);
    assert_eq!(burned.eth_recipient, ETH);
    assert_eq!(burned.amount, 40 * UNIT);
    assert_eq!(burned.nonce, 0);
    assert_eq!(
        burned.transfer_id,
        burn_transfer_id(0, &sender, &ETH, 40 * UNIT)
    );
}

#[test]
fn identical_burns_get_different_ids() {
    let mut bridge = Bridge::new();
    bridge.mint(1, 100 * UNIT).unwrap();
    let first: Burned = event(&bridge.burn(10 * UNIT).unwrap());
    let second: Burned = event(&bridge.burn(10 * UNIT).unwrap());
    assert_ne!(first.transfer_id, second.transfer_id);
    assert_eq!(second.nonce, 1);
}

/// Pins the ID layout, so an accidental change breaks a test rather than the relayer.
#[test]
fn burn_id_layout_is_stable() {
    let sender = Pubkey::new_from_array([7; 32]);
    let mut bytes = BURN_DOMAIN.to_vec();
    bytes.extend_from_slice(axon_bridge::ID.as_ref());
    bytes.extend_from_slice(&3u64.to_le_bytes());
    bytes.extend_from_slice(sender.as_ref());
    bytes.extend_from_slice(&ETH);
    bytes.extend_from_slice(&UNIT.to_le_bytes());
    assert_eq!(
        burn_transfer_id(3, &sender, &ETH, UNIT),
        solana_keccak_hasher::hash(&bytes).to_bytes()
    );
}

#[test]
fn burn_rejects_bad_input() {
    let mut bridge = Bridge::new();
    bridge.mint(1, 10 * UNIT).unwrap();
    let (user, relayer) = (
        bridge.user.insecure_clone(),
        bridge.relayer.insecure_clone(),
    );
    assert_fails(bridge.burn_as(&user, UNIT, [0; 20]), "InvalidRecipient");
    assert_fails(bridge.burn(MIN - 1), "AmountBelowMinimum");
    assert_fails(bridge.burn(MAX + 1), "AmountAboveMaximum");
    assert_fails(bridge.burn(11 * UNIT), "insufficient funds");
    // Even the relayer cannot burn someone else's tokens.
    assert_fails(bridge.burn_as(&relayer, UNIT, ETH), "ConstraintTokenOwner");
    assert_eq!(bridge.balance(), 10 * UNIT);
    assert_eq!(bridge.read::<Config>(&config()).burn_nonce, 0);
}

#[test]
fn pause_stops_both_directions() {
    use axon_bridge::instruction::SetPaused;
    let mut bridge = Bridge::new();
    let admin = bridge.admin.insecure_clone();
    bridge.mint(1, 10 * UNIT).unwrap();

    bridge
        .admin_call(&admin, SetPaused { paused: true })
        .unwrap();
    assert_fails(bridge.mint(2, UNIT), "Paused");
    assert_fails(bridge.burn(UNIT), "Paused");

    bridge
        .admin_call(&admin, SetPaused { paused: false })
        .unwrap();
    bridge.mint(2, UNIT).unwrap();
    bridge.burn(UNIT).unwrap();
}

#[test]
fn relayer_rotation() {
    use axon_bridge::instruction::SetRelayer;
    let mut bridge = Bridge::new();
    let admin = bridge.admin.insecure_clone();
    let replacement = Keypair::new();
    bridge.svm.airdrop(&replacement.pubkey(), UNIT).unwrap();

    assert_fails(
        bridge.admin_call(
            &admin,
            SetRelayer {
                new_relayer: Pubkey::default(),
            },
        ),
        "InvalidRelayer",
    );
    bridge
        .admin_call(
            &admin,
            SetRelayer {
                new_relayer: replacement.pubkey(),
            },
        )
        .unwrap();
    assert_fails(bridge.mint(1, UNIT), "Unauthorized");
    bridge.mint_as(&replacement, [1; 32], UNIT).unwrap();
}

#[test]
fn admin_handover_needs_both_sides() {
    use axon_bridge::instruction::{ProposeAdmin, SetPaused};
    let mut bridge = Bridge::new();
    let (admin, next, other) = (
        bridge.admin.insecure_clone(),
        bridge.user.insecure_clone(),
        bridge.relayer.insecure_clone(),
    );
    let propose = |key: &Keypair| ProposeAdmin {
        new_admin: Some(key.pubkey()),
    };

    // Nobody can accept without a proposal, or propose themselves.
    assert_fails(bridge.accept_admin(&next), "Unauthorized");
    assert_fails(bridge.admin_call(&next, propose(&next)), "Unauthorized");

    // A proposal alone changes nothing, and only its target can accept it.
    bridge.admin_call(&admin, propose(&next)).unwrap();
    assert_fails(
        bridge.admin_call(&next, SetPaused { paused: true }),
        "Unauthorized",
    );
    assert_fails(bridge.accept_admin(&other), "Unauthorized");

    // It can be cancelled, or replaced by a newer one.
    bridge
        .admin_call(&admin, ProposeAdmin { new_admin: None })
        .unwrap();
    assert_fails(bridge.accept_admin(&next), "Unauthorized");
    bridge.admin_call(&admin, propose(&other)).unwrap();
    bridge.admin_call(&admin, propose(&next)).unwrap();
    assert_fails(bridge.accept_admin(&other), "Unauthorized");

    bridge.accept_admin(&next).unwrap();
    let cfg: Config = bridge.read(&config());
    assert_eq!(cfg.admin, next.pubkey());
    assert!(cfg.pending_admin.is_none());

    // The old admin is out, and the used proposal cannot be replayed.
    assert_fails(
        bridge.admin_call(&admin, SetPaused { paused: true }),
        "Unauthorized",
    );
    assert_fails(bridge.accept_admin(&next), "Unauthorized");
    bridge
        .admin_call(&next, SetPaused { paused: true })
        .unwrap();
}

#[test]
fn transfer_limits_can_change() {
    use axon_bridge::instruction::SetTransferLimits;
    let mut bridge = Bridge::new();
    let admin = bridge.admin.insecure_clone();
    let limits = |min_transfer, max_transfer| SetTransferLimits {
        min_transfer,
        max_transfer,
    };
    assert_fails(bridge.admin_call(&admin, limits(0, MAX)), "InvalidLimits");
    assert_fails(bridge.admin_call(&admin, limits(MAX, MIN)), "InvalidLimits");
    bridge.admin_call(&admin, limits(5, 10)).unwrap();
    assert_fails(bridge.mint(1, 11), "AmountAboveMaximum");
    bridge.mint(1, 10).unwrap();
}

#[test]
fn admin_calls_reject_everyone_else() {
    use axon_bridge::instruction::{SetPaused, SetRelayer, SetTransferLimits};
    let mut bridge = Bridge::new();
    let relayer = bridge.relayer.insecure_clone();
    assert_fails(
        bridge.admin_call(&relayer, SetPaused { paused: true }),
        "Unauthorized",
    );
    assert_fails(
        bridge.admin_call(
            &relayer,
            SetRelayer {
                new_relayer: relayer.pubkey(),
            },
        ),
        "Unauthorized",
    );
    assert_fails(
        bridge.admin_call(
            &relayer,
            SetTransferLimits {
                min_transfer: 1,
                max_transfer: u64::MAX,
            },
        ),
        "Unauthorized",
    );
}
