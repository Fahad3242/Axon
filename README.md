# Axon

Cross-chain bridge prototype between Ethereum Sepolia and Polygon Amoy.

A second route, Ethereum Sepolia to Solana, is in progress. Its contracts are ready to deploy to testnets, but the relayer services and frontend do not support it yet. See [Solana route](#solana-route).

## Deployment

Load environment variables from `.env`, then run the relevant script.

Deploy the mock ERC20 token on Sepolia:

```bash
forge script script/DeployMockERC20.s.sol:DeployMockERC20 --rpc-url $SEPOLIA_RPC_URL --broadcast --verify --etherscan-api-key $ETHERSCAN_API_KEY
```

Deploy BridgeA on Sepolia:

```bash
forge script script/DeployBridgeA.s.sol:DeployBridgeA --rpc-url $SEPOLIA_RPC_URL --broadcast --verify --etherscan-api-key $ETHERSCAN_API_KEY
```

Deploy the wrapped token on Polygon Amoy:

```bash
forge script script/DeployWrappedToken.s.sol:DeployWrappedToken --rpc-url $AMOY_RPC_URL --broadcast --verify --etherscan-api-key $POLYGONSCAN_API_KEY
```

Deploy BridgeB on Polygon Amoy and set it as the wrapped token bridge:

```bash
forge script script/DeployBridgeB.s.sol:DeployBridgeB --rpc-url $AMOY_RPC_URL --broadcast --verify --etherscan-api-key $POLYGONSCAN_API_KEY
```

## Solana route

Testnet only: one relayer key can mint wTT, and another can release TT. Neither contract has been audited.

- `src/SolanaVault.sol` locks and releases TT on Sepolia. It is separate from BridgeA, so the two routes never share collateral.
- `solana/programs/axon-bridge` mints and burns wTT (9 decimals) on Solana.

### Test

The Solana program needs Anchor 1.0.2. Build it before testing, because the tests run the compiled program. `--ignore-keys` is needed because the program's keypair is not in the repo.

```bash
forge test
```

```bash
cd solana && anchor build --ignore-keys && cargo test
```

### Deploy the vault on Sepolia

Set `MOCK_TOKEN_ADDRESS` and `SOLANA_VAULT_RELAYER_ADDRESS`. `SOLANA_MIN_TRANSFER` and `SOLANA_MAX_TRANSFER` are optional and in TT base units (18 decimals).

```bash
forge script script/DeploySolanaVault.s.sol:DeploySolanaVault --rpc-url $SEPOLIA_RPC_URL --broadcast --verify --etherscan-api-key $ETHERSCAN_API_KEY
```

### Deploy the program on Solana devnet

The program's keypair is not in the repo, so create your own the first time. This updates the program ID in the source. Back up `solana/target/deploy/axon_bridge-keypair.json`, and never commit it.

```bash
cd solana && anchor keys sync --provider.cluster devnet && anchor build && anchor deploy --provider.cluster devnet
```

Then initialize it once, with the wallet that deployed it. The transfer limits (`MIN_TRANSFER`, `MAX_TRANSFER`, in whole wTT) must match the vault's, or a lock could be too large to mint.

```bash
cd solana && npm ci && ANCHOR_PROVIDER_URL=https://api.devnet.solana.com ANCHOR_WALLET=~/.config/solana/id.json RELAYER_PUBKEY=<relayer public key> npm run initialize
```

To change the admin later, the current admin calls `propose_admin` with the new key, then the new admin calls `accept_admin`. The admin is separate from the program's upgrade authority, so move that too with `solana program set-upgrade-authority`.
