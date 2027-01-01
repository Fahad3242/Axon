//! Attacks and edge cases against the compiled program. Build it first with `anchor build`.

#![allow(dead_code)]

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
use axon_bridge::{Burned, Config, MINT_SEED};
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

const TOKEN_ACCOUNT_RENT: u64 = 2_039_280;

fn mint_accounts(
    relayer: &Pubkey,
    recipient: &Pubkey,
    id: [u8; 32],
) -> axon_bridge::accounts::MintWrapped {
    axon_bridge::accounts::MintWrapped {
        relayer: *relayer,
        config: config(),
        mint: mint(),
        processed: pda(&[b"processed", &id]),
        recipient: *recipient,
        recipient_token: get_associated_token_address(recipient, &mint()),
        token_program: token::ID,
        associated_token_program: associated_token::ID,
        system_program: SYSTEM,
        event_authority: event_authority(),
        program: axon_bridge::ID,
    }
}

fn mint_data(id: [u8; 32]) -> axon_bridge::instruction::MintWrapped {
    axon_bridge::instruction::MintWrapped {
        transfer_id: id,
        amount: UNIT,
    }
}

/// Copies an account to a new address, so it has the right owner and layout but is not the PDA.
fn clone_account(bridge: &mut Bridge, from: &Pubkey) -> Pubkey {
    let copy = Keypair::new().pubkey();
    let account = bridge.svm.get_account(from).unwrap();
    bridge.svm.set_account(copy, account).unwrap();
    copy
}

fn edit_config(bridge: &mut Bridge, address: Pubkey, edit: impl FnOnce(&mut Config)) {
    let mut account = bridge.svm.get_account(&address).unwrap();
    let mut cfg = Config::try_deserialize(&mut account.data.as_slice()).unwrap();
    edit(&mut cfg);
    let mut data = Vec::new();
    anchor_lang::AccountSerialize::try_serialize(&cfg, &mut data).unwrap();
    account.data[..data.len()].copy_from_slice(&data);
    bridge.svm.set_account(address, account).unwrap();
}

#[test]
fn forged_config_cannot_authorize_a_mint_or_admin_call() {
    let mut bridge = Bridge::new();
    let attacker = bridge.user.insecure_clone();
    let fake = clone_account(&mut bridge, &config());
    edit_config(&mut bridge, fake, |c| {
        c.relayer = attacker.pubkey();
        c.admin = attacker.pubkey();
    });

    let mut accounts = mint_accounts(&attacker.pubkey(), &attacker.pubkey(), [1; 32]);
    accounts.config = fake;
    assert_fails(
        bridge.send(
            ix(accounts.to_account_metas(None), mint_data([1; 32])),
            &attacker,
        ),
        "ConstraintSeeds",
    );

    let accounts = axon_bridge::accounts::AdminOnly {
        admin: attacker.pubkey(),
        config: fake,
    };
    let data = axon_bridge::instruction::SetPaused { paused: true };
    assert_fails(
        bridge.send(ix(accounts.to_account_metas(None), data), &attacker),
        "ConstraintSeeds",
    );
}

#[test]
fn mint_rejects_swapped_accounts() {
    let mut bridge = Bridge::new();
    let relayer = bridge.relayer.insecure_clone();
    let user = bridge.user.pubkey();
    let fake_mint = clone_account(&mut bridge, &mint());

    // Another mint, even with the same authority.
    let mut accounts = mint_accounts(&relayer.pubkey(), &user, [1; 32]);
    accounts.mint = fake_mint;
    accounts.recipient_token = get_associated_token_address(&user, &fake_mint);
    assert_fails(
        bridge.send(
            ix(accounts.to_account_metas(None), mint_data([1; 32])),
            &relayer,
        ),
        "ConstraintHasOne",
    );

    // The marker of another transfer, which would allow a replay.
    let mut accounts = mint_accounts(&relayer.pubkey(), &user, [1; 32]);
    accounts.processed = pda(&[b"processed", &[2; 32]]);
    assert_fails(
        bridge.send(
            ix(accounts.to_account_metas(None), mint_data([1; 32])),
            &relayer,
        ),
        "ConstraintSeeds",
    );

    // Someone else's token account.
    bridge.mint(3, UNIT).unwrap();
    let mut accounts = mint_accounts(&relayer.pubkey(), &relayer.pubkey(), [1; 32]);
    accounts.recipient_token = get_associated_token_address(&user, &mint());
    assert!(bridge
        .send(
            ix(accounts.to_account_metas(None), mint_data([1; 32])),
            &relayer
        )
        .is_err());
    assert_eq!(bridge.supply(), UNIT);
}

#[test]
fn relayer_must_sign() {
    let mut bridge = Bridge::new();
    let user = bridge.user.insecure_clone();
    let mut metas =
        mint_accounts(&bridge.relayer.pubkey(), &user.pubkey(), [1; 32]).to_account_metas(None);
    metas[0].is_signer = false;
    assert_fails(
        bridge.send(ix(metas, mint_data([1; 32])), &user),
        "AccountNotSigner",
    );
}

/// The relayer pays out TT on `Burned` events, so nobody may emit one without burning.
#[test]
fn events_cannot_be_forged() {
    let mut bridge = Bridge::new();
    let user = bridge.user.insecure_clone();
    let mut data = anchor_lang::event::EVENT_IX_TAG_LE.to_vec();
    data.extend(anchor_lang::Event::data(&Burned {
        transfer_id: [9; 32],
        sender: user.pubkey(),
        eth_recipient: ETH,
        amount: MAX,
        nonce: 0,
    }));
    let unsigned = Instruction {
        program_id: axon_bridge::ID,
        accounts: vec![AccountMeta::new_readonly(event_authority(), false)],
        data: data.clone(),
    };
    assert_fails(bridge.send(unsigned, &user), "ConstraintSigner");
    let wrong_signer = Instruction {
        program_id: axon_bridge::ID,
        accounts: vec![AccountMeta::new_readonly(user.pubkey(), true)],
        data,
    };
    assert_fails(bridge.send(wrong_signer, &user), "ConstraintSeeds");
}

#[test]
fn burn_rejects_another_mints_tokens() {
    let mut bridge = Bridge::new();
    bridge.mint(1, 10 * UNIT).unwrap();
    let user = bridge.user.insecure_clone();
    let fake_mint = clone_account(&mut bridge, &mint());

    // A token account of a worthless mint, holding a large balance.
    let real = get_associated_token_address(&user.pubkey(), &mint());
    let fake_tokens = clone_account(&mut bridge, &real);
    let mut account = bridge.svm.get_account(&fake_tokens).unwrap();
    account.data[..32].copy_from_slice(fake_mint.as_ref());
    bridge.svm.set_account(fake_tokens, account).unwrap();

    for (mint_key, expected) in [
        (mint(), "ConstraintTokenMint"),
        (fake_mint, "ConstraintHasOne"),
    ] {
        let accounts = axon_bridge::accounts::BurnWrapped {
            owner: user.pubkey(),
            config: config(),
            mint: mint_key,
            owner_token: fake_tokens,
            token_program: token::ID,
            event_authority: event_authority(),
            program: axon_bridge::ID,
        };
        let data = axon_bridge::instruction::BurnWrapped {
            amount: UNIT,
            eth_recipient: ETH,
        };
        assert_fails(
            bridge.send(ix(accounts.to_account_metas(None), data), &user),
            expected,
        );
    }
}

#[test]
fn initialize_rejects_default_relayer_and_wrong_program_data() {
    let mut bridge = Bridge::deploy();
    let user = bridge.user.insecure_clone();
    let fake_data = clone_account(&mut bridge, &program_data());
    let mut account = bridge.svm.get_account(&fake_data).unwrap();
    account.data[13..45].copy_from_slice(user.pubkey().as_ref());
    bridge.svm.set_account(fake_data, account).unwrap();

    let mut accounts = axon_bridge::accounts::Initialize {
        admin: user.pubkey(),
        config: config(),
        mint: mint(),
        program_data: fake_data,
        token_program: token::ID,
        system_program: SYSTEM,
    };
    let data = |relayer| axon_bridge::instruction::Initialize {
        relayer,
        min_transfer: MIN,
        max_transfer: MAX,
    };
    assert_fails(
        bridge.send(
            ix(accounts.to_account_metas(None), data(user.pubkey())),
            &user,
        ),
        "ConstraintSeeds",
    );

    let admin = bridge.admin.insecure_clone();
    accounts.admin = admin.pubkey();
    accounts.program_data = program_data();
    assert_fails(
        bridge.send(
            ix(accounts.to_account_metas(None), data(Pubkey::default())),
            &admin,
        ),
        "InvalidRelayer",
    );
}

#[test]
fn supply_and_nonce_cannot_overflow() {
    let mut bridge = Bridge::new();
    edit_config(&mut bridge, config(), |c| c.max_transfer = u64::MAX);
    bridge.mint(1, u64::MAX).unwrap();
    // Token program error 14 is Overflow.
    assert_fails(bridge.mint(2, UNIT), "Custom(14)");

    edit_config(&mut bridge, config(), |c| c.burn_nonce = u64::MAX);
    assert_fails(bridge.burn(UNIT), "NonceOverflow");
    assert_eq!(bridge.balance(), u64::MAX);
}

/// Unlike the vault, a limit change here also holds back mints for locks already made.
#[test]
fn lowered_maximum_delays_in_flight_mint() {
    use axon_bridge::instruction::SetTransferLimits;
    let mut bridge = Bridge::new();
    let admin = bridge.admin.insecure_clone();
    let set = |max_transfer| SetTransferLimits {
        min_transfer: MIN,
        max_transfer,
    };
    bridge.admin_call(&admin, set(100 * UNIT)).unwrap();
    assert_fails(bridge.mint(1, MAX), "AmountAboveMaximum");
    bridge.admin_call(&admin, set(MAX)).unwrap();
    bridge.mint(1, MAX).unwrap();
}

/// Known cost: a recipient can close the token account the relayer paid for and keep its rent,
/// so repeating small transfers drains the relayer's SOL.
#[test]
fn recipient_can_collect_the_token_account_rent_every_transfer() {
    let mut bridge = Bridge::new();
    let user = bridge.user.insecure_clone();
    let tokens = get_associated_token_address(&user.pubkey(), &mint());
    let start = bridge.svm.get_balance(&bridge.relayer.pubkey()).unwrap();
    for id in 1..=3 {
        bridge.mint(id, UNIT).unwrap();
        bridge.burn(UNIT).unwrap();
        // SPL Token CloseAccount is instruction 9.
        let close = Instruction {
            program_id: token::ID,
            accounts: vec![
                AccountMeta::new(tokens, false),
                AccountMeta::new(user.pubkey(), false),
                AccountMeta::new_readonly(user.pubkey(), true),
            ],
            data: vec![9],
        };
        bridge.send(close, &user).unwrap();
    }
    let spent = start - bridge.svm.get_balance(&bridge.relayer.pubkey()).unwrap();
    println!("relayer spent {spent} lamports on 3 transfers");
    assert!(spent > 3 * TOKEN_ACCOUNT_RENT);
}
