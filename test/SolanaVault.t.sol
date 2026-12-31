// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test, Vm} from "forge-std/Test.sol";
import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {MockERC20} from "../src/MockERC20.sol";
import {SolanaVault} from "../src/SolanaVault.sol";

contract SixDecimalToken is ERC20("Six", "SIX") {
    function decimals() public pure override returns (uint8) {
        return 6;
    }
}

contract SolanaVaultTest is Test {
    MockERC20 internal token;
    SolanaVault internal vault;

    address internal relayer = makeAddr("relayer");
    address internal user = makeAddr("user");
    address internal recipient = makeAddr("recipient");
    bytes32 internal constant SOLANA_RECIPIENT = keccak256("solana wallet");
    bytes32 internal constant BURN_ID = keccak256("burn");

    uint256 internal constant MIN = 1 ether;
    uint256 internal constant MAX = 10_000 ether;
    uint256 internal constant AMOUNT = 100 ether;

    event Locked(
        bytes32 indexed transferId,
        address indexed sender,
        bytes32 indexed solanaRecipient,
        uint256 amount,
        uint64 solanaAmount,
        uint256 nonce
    );
    event Released(bytes32 indexed transferId, address indexed recipient, uint256 amount);

    function setUp() public {
        token = new MockERC20();
        vault = new SolanaVault(address(token), relayer, MIN, MAX);
        token.mint(user, 100_000 ether);
        vm.prank(user);
        token.approve(address(vault), type(uint256).max);
    }

    function _lock(uint256 amount) internal returns (bytes32) {
        vm.prank(user);
        return vault.lock(amount, SOLANA_RECIPIENT);
    }

    // --- lock ---

    function testLockMovesTokensAndEmits() public {
        bytes32 expectedId = keccak256(
            abi.encode(
                keccak256("AXON_SEPOLIA_TO_SOLANA_V1"),
                block.chainid,
                address(vault),
                uint256(0),
                user,
                SOLANA_RECIPIENT,
                AMOUNT
            )
        );
        vm.expectEmit(true, true, true, true, address(vault));
        emit Locked(expectedId, user, SOLANA_RECIPIENT, AMOUNT, 100e9, 0);

        assertEq(_lock(AMOUNT), expectedId);
        assertEq(token.balanceOf(address(vault)), AMOUNT);
        assertEq(token.balanceOf(user), 100_000 ether - AMOUNT);
        assertEq(vault.nonce(), 1);
    }

    /// Identical locks in one block collide in BridgeA; they must not here.
    function testIdenticalLocksInOneBlockGetDifferentIds() public {
        assertNotEq(_lock(AMOUNT), _lock(AMOUNT));
    }

    function testLockRejectsBadInput() public {
        vm.startPrank(user);
        vm.expectRevert("SolanaVault: recipient is zero");
        vault.lock(AMOUNT, bytes32(0));
        vm.expectRevert("SolanaVault: amount below minimum");
        vault.lock(0, SOLANA_RECIPIENT);
        vm.expectRevert("SolanaVault: amount below minimum");
        vault.lock(MIN - 1e9, SOLANA_RECIPIENT);
        vm.expectRevert("SolanaVault: amount above maximum");
        vault.lock(MAX + 1e9, SOLANA_RECIPIENT);
        vm.expectRevert("SolanaVault: amount too precise");
        vault.lock(AMOUNT + 1, SOLANA_RECIPIENT);
        vm.stopPrank();
    }

    function testLockAcceptsLimitBoundaries() public {
        _lock(MIN);
        _lock(MAX);
        assertEq(token.balanceOf(address(vault)), MIN + MAX);
    }

    function testFuzzSolanaAmountIsExact(uint64 solanaAmount) public {
        vm.assume(solanaAmount > 0);
        uint256 amount = uint256(solanaAmount) * 1e9;
        vault.setTransferLimits(1, uint256(type(uint64).max) * 1e9);
        token.mint(user, amount);

        vm.recordLogs();
        _lock(amount);
        // Locked is the last event, after the ERC20 Transfer.
        Vm.Log[] memory logs = vm.getRecordedLogs();
        (uint256 emitted, uint64 emittedSolana,) = abi.decode(logs[logs.length - 1].data, (uint256, uint64, uint256));
        assertEq(emitted, amount);
        assertEq(emittedSolana, solanaAmount);
    }

    // --- release ---

    function testReleasePaysRecipient() public {
        _lock(AMOUNT);
        vm.expectEmit(true, true, false, true, address(vault));
        emit Released(BURN_ID, recipient, 40 ether);
        vm.prank(relayer);
        vault.release(recipient, 40 ether, BURN_ID);

        assertEq(token.balanceOf(recipient), 40 ether);
        assertEq(token.balanceOf(address(vault)), 60 ether);
        assertTrue(vault.processedTransfers(BURN_ID));
    }

    function testReleaseCannotBeReplayed() public {
        _lock(AMOUNT);
        vm.startPrank(relayer);
        vault.release(recipient, 10 ether, BURN_ID);
        vm.expectRevert("SolanaVault: transfer already processed");
        vault.release(recipient, 10 ether, BURN_ID);
        vm.stopPrank();
        assertEq(token.balanceOf(recipient), 10 ether);
    }

    function testReleaseOnlyRelayer() public {
        _lock(AMOUNT);
        vm.expectRevert("SolanaVault: caller is not relayer");
        vault.release(recipient, AMOUNT, BURN_ID);
    }

    function testReleaseRejectsBadInput() public {
        _lock(AMOUNT);
        vm.startPrank(relayer);
        vm.expectRevert("SolanaVault: recipient is zero address");
        vault.release(address(0), AMOUNT, BURN_ID);
        vm.expectRevert("SolanaVault: amount is zero");
        vault.release(recipient, 0, BURN_ID);
        vm.expectRevert("SolanaVault: amount above maximum");
        vault.release(recipient, MAX + 1, BURN_ID);
        vm.stopPrank();
    }

    function testRevertedReleaseLeavesIdUsable() public {
        vm.prank(relayer);
        vm.expectRevert(); // empty vault
        vault.release(recipient, AMOUNT, BURN_ID);
        assertFalse(vault.processedTransfers(BURN_ID));

        _lock(AMOUNT);
        vm.prank(relayer);
        vault.release(recipient, AMOUNT, BURN_ID);
        assertEq(token.balanceOf(recipient), AMOUNT);
    }

    // --- admin ---

    function testPauseStopsBothDirections() public {
        _lock(AMOUNT);
        vault.setPaused(true);

        vm.expectRevert(Pausable.EnforcedPause.selector);
        _lock(AMOUNT);
        vm.prank(relayer);
        vm.expectRevert(Pausable.EnforcedPause.selector);
        vault.release(recipient, AMOUNT, BURN_ID);

        vault.setPaused(false);
        vm.prank(relayer);
        vault.release(recipient, AMOUNT, BURN_ID);
    }

    function testRelayerRotation() public {
        _lock(AMOUNT);
        address newRelayer = makeAddr("new relayer");
        vault.setRelayer(newRelayer);

        vm.prank(relayer);
        vm.expectRevert("SolanaVault: caller is not relayer");
        vault.release(recipient, AMOUNT, BURN_ID);
        vm.prank(newRelayer);
        vault.release(recipient, AMOUNT, BURN_ID);

        vm.expectRevert("SolanaVault: relayer is zero address");
        vault.setRelayer(address(0));
    }

    function testLimitValidation() public {
        vm.expectRevert("SolanaVault: invalid limits");
        vault.setTransferLimits(0, MAX);
        vm.expectRevert("SolanaVault: invalid limits");
        vault.setTransferLimits(MAX, MIN);
        vm.expectRevert("SolanaVault: maximum exceeds uint64");
        vault.setTransferLimits(MIN, (uint256(type(uint64).max) + 1) * 1e9);
    }

    function testAdminFunctionsOnlyOwner() public {
        bytes memory denied = abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, relayer);
        vm.startPrank(relayer);
        vm.expectRevert(denied);
        vault.setRelayer(relayer);
        vm.expectRevert(denied);
        vault.setTransferLimits(MIN, MAX);
        vm.expectRevert(denied);
        vault.setPaused(true);
        vm.stopPrank();
    }

    function testConstructorValidation() public {
        vm.expectRevert("SolanaVault: token is zero address");
        new SolanaVault(address(0), relayer, MIN, MAX);
        SixDecimalToken six = new SixDecimalToken();
        vm.expectRevert("SolanaVault: token must have 18 decimals");
        new SolanaVault(address(six), relayer, MIN, MAX);
        vm.expectRevert("SolanaVault: relayer is zero address");
        new SolanaVault(address(token), address(0), MIN, MAX);
    }
}
