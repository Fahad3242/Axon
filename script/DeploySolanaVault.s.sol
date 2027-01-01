// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Script, console2} from "forge-std/Script.sol";
import {SolanaVault} from "../src/SolanaVault.sol";

contract DeploySolanaVault is Script {
    function run() external {
        address token = vm.envAddress("MOCK_TOKEN_ADDRESS");
        address relayer = vm.envAddress("SOLANA_VAULT_RELAYER_ADDRESS");
        uint256 minTransfer = vm.envOr("SOLANA_MIN_TRANSFER", uint256(1 ether));
        uint256 maxTransfer = vm.envOr("SOLANA_MAX_TRANSFER", uint256(10_000 ether));

        vm.startBroadcast();

        SolanaVault vault = new SolanaVault(token, relayer, minTransfer, maxTransfer);

        vm.stopBroadcast();

        console2.log("SolanaVault deployed at:", address(vault));
    }
}
