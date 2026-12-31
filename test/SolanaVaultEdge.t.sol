// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test, Vm} from "forge-std/Test.sol";
import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {IERC20Errors} from "@openzeppelin/contracts/interfaces/draft-IERC6093.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {MockERC20} from "../src/MockERC20.sol";
import {SolanaVault} from "../src/SolanaVault.sol";

/// Calls back into the vault during a transfer.
contract ReentrantToken is ERC20("Re", "RE") {
    address public target;
    bytes public payload;
    bytes public result;
    bool public succeeded;

    function mint(address to, uint256 amount) external {
        _mint(to, amount);
    }

    function arm(address target_, bytes calldata payload_) external {
        target = target_;
        payload = payload_;
    }

    function _update(address from, address to, uint256 value) internal override {
        super._update(from, to, value);
        if (target != address(0)) {
            address t = target;
            target = address(0);
            (succeeded, result) = t.call(payload);
        }
    }
}

/// Returns false instead of reverting.
contract FalseToken is ERC20("False", "F") {
    function transferFrom(address, address, uint256) public pure override returns (bool) {
        return false;
    }

    function transfer(address, uint256) public pure override returns (bool) {
        return false;
    }
}

/// Keeps 1% of each transfer.
contract FeeToken is ERC20("Fee", "FEE") {
    function mint(address to, uint256 amount) external {
        _mint(to, amount);
    }

    function _update(address from, address to, uint256 value) internal override {
        if (from != address(0) && to != address(0)) {
            super._update(from, address(0xFEE), value / 100);
            value -= value / 100;
        }
        super._update(from, to, value);
    }
}

contract SolanaVaultEdgeTest is Test {
    uint256 internal constant MIN = 1 ether;
    uint256 internal constant MAX = 10_000 ether;
    bytes32 internal constant TO = keccak256("solana wallet");

    MockERC20 internal token;
    SolanaVault internal vault;
    address internal relayer = makeAddr("relayer");
    address internal user = makeAddr("user");

    function setUp() public {
        token = new MockERC20();
        vault = new SolanaVault(address(token), relayer, MIN, MAX);
        token.mint(user, 100_000 ether);
        vm.prank(user);
        token.approve(address(vault), type(uint256).max);
    }

    function _lock(uint256 amount) internal returns (bytes32) {
        vm.prank(user);
        return vault.lock(amount, TO);
    }

    function _release(address to, uint256 amount, bytes32 id) internal {
        vm.prank(relayer);
        vault.release(to, amount, id);
    }

    // --- tokens ---

    function testLockNeedsAllowanceAndBalance() public {
        address poor = makeAddr("poor");
        vm.prank(poor);
        vm.expectRevert(
            abi.encodeWithSelector(IERC20Errors.ERC20InsufficientAllowance.selector, address(vault), 0, MIN)
        );
        vault.lock(MIN, TO);

        vm.startPrank(poor);
        token.approve(address(vault), MIN);
        vm.expectRevert(abi.encodeWithSelector(IERC20Errors.ERC20InsufficientBalance.selector, poor, 0, MIN));
        vault.lock(MIN, TO);
        vm.stopPrank();
        assertEq(vault.nonce(), 0, "a failed lock must not use a nonce");
    }

    function testFalseReturningTokenReverts() public {
        FalseToken bad = new FalseToken();
        SolanaVault v = new SolanaVault(address(bad), relayer, MIN, MAX);
        vm.expectRevert();
        v.lock(MIN, TO);
        vm.prank(relayer);
        vm.expectRevert();
        v.release(user, MIN, TO);
        assertFalse(v.processedTransfers(TO));
    }

    function testReentrancyIsBlocked() public {
        ReentrantToken re = new ReentrantToken();
        // The token is also the relayer, so only the guard can stop a nested release.
        SolanaVault v = new SolanaVault(address(re), address(re), MIN, MAX);
        re.mint(address(this), 100 ether);
        re.approve(address(v), type(uint256).max);
        bytes memory guard = abi.encodeWithSelector(ReentrancyGuard.ReentrancyGuardReentrantCall.selector);

        re.arm(address(v), abi.encodeCall(v.release, (user, MIN, bytes32("nested"))));
        v.lock(10 ether, TO);
        assertFalse(re.succeeded());
        assertEq(re.result(), guard);

        re.arm(address(v), abi.encodeCall(v.release, (user, MIN, bytes32("outer"))));
        vm.prank(address(re));
        v.release(user, MIN, bytes32("outer"));
        assertFalse(re.succeeded());
        assertEq(re.result(), guard);
        assertEq(re.balanceOf(user), MIN);
    }

    /// Known limit: TT takes no fee. With a token that does, the vault announces more than it holds.
    function testFeeOnTransferTokenWouldBeUnderbacked() public {
        FeeToken fee = new FeeToken();
        SolanaVault v = new SolanaVault(address(fee), relayer, MIN, MAX);
        fee.mint(address(this), 100 ether);
        fee.approve(address(v), 100 ether);
        v.lock(100 ether, TO);
        assertEq(fee.balanceOf(address(v)), 99 ether);
    }

    // --- release ---

    function testReleaseOfWholeBalanceThenNothingLeft() public {
        _lock(5 ether);
        _release(user, 5 ether, bytes32("a"));
        assertEq(token.balanceOf(address(vault)), 0);
        vm.prank(relayer);
        vm.expectRevert(
            abi.encodeWithSelector(IERC20Errors.ERC20InsufficientBalance.selector, address(vault), 0, 1 ether)
        );
        vault.release(user, 1 ether, bytes32("b"));
    }

    function testOwnerCannotReleaseOrWithdraw() public {
        _lock(5 ether);
        vm.expectRevert("SolanaVault: caller is not relayer");
        vault.release(address(this), 5 ether, bytes32("a"));
    }

    // --- limits ---

    function testLargestAllowedMaximumDoesNotTruncate() public {
        uint256 most = uint256(type(uint64).max) * 1e9;
        vault.setTransferLimits(1, most);
        token.mint(user, most);
        vm.recordLogs();
        _lock(most);
        (, uint64 sol,) = abi.decode(_lastLogData(), (uint256, uint64, uint256));
        assertEq(sol, type(uint64).max);

        vm.expectRevert("SolanaVault: maximum exceeds uint64");
        vault.setTransferLimits(1, most + 1e9);
    }

    function _lastLogData() internal view returns (bytes memory) {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        return logs[logs.length - 1].data;
    }

    /// Lowering the limit holds back payouts for burns that were valid when made.
    function testLoweredMaximumDelaysInFlightRelease() public {
        _lock(MAX);
        vault.setTransferLimits(MIN, 100 ether);
        vm.prank(relayer);
        vm.expectRevert("SolanaVault: amount above maximum");
        vault.release(user, MAX, bytes32("burn"));

        vault.setTransferLimits(MIN, MAX);
        _release(user, MAX, bytes32("burn"));
    }

    // --- ownership ---

    function testOwnershipTransferMovesControl() public {
        address next = makeAddr("next");
        vault.transferOwnership(next);
        vm.expectRevert(abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, address(this)));
        vault.setPaused(true);
        vm.prank(next);
        vault.setPaused(true);
        assertTrue(vault.paused());
    }

    /// Known limit: renouncing ownership while paused strands every locked token.
    function testRenouncingWhilePausedStrandsFunds() public {
        _lock(5 ether);
        vault.setPaused(true);
        vault.renounceOwnership();
        vm.expectRevert(abi.encodeWithSelector(Ownable.OwnableUnauthorizedAccount.selector, address(this)));
        vault.setPaused(false);
        assertEq(token.balanceOf(address(vault)), 5 ether);
    }

    // --- accounting over random sequences ---

    function testFuzzBackingMatchesLocksMinusReleases(uint256 seed) public {
        uint256 held;
        for (uint256 i; i < 30; i++) {
            uint256 r = uint256(keccak256(abi.encode(seed, i)));
            uint256 amount = bound(r >> 1, MIN / 1e9, 500 ether / 1e9) * 1e9;
            if (r & 1 == 0) {
                _lock(amount);
                held += amount;
            } else if (amount <= held) {
                _release(address(0xBEEF), amount, bytes32(i));
                held -= amount;
            }
            assertEq(token.balanceOf(address(vault)), held);
        }
        assertEq(token.balanceOf(user) + held + token.balanceOf(address(0xBEEF)), 100_000 ether);
    }
}
