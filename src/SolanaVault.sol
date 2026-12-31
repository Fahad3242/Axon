// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {IERC20Metadata} from "@openzeppelin/contracts/token/ERC20/extensions/IERC20Metadata.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";

/// @title SolanaVault
/// @notice Holds the TT backing wTT on Solana. Separate from BridgeA so the two routes never share collateral.
/// @dev All amounts are in TT base units (18 decimals). wTT on Solana has 9 decimals.
contract SolanaVault is Ownable, Pausable, ReentrancyGuard {
    using SafeERC20 for IERC20;

    uint8 public constant TOKEN_DECIMALS = 18;

    /// @notice TT base units per wTT base unit.
    uint256 public constant SCALE = 1e9;

    bytes32 public constant TRANSFER_DOMAIN = keccak256("AXON_SEPOLIA_TO_SOLANA_V1");

    IERC20 public immutable token;
    address public relayer;
    uint256 public minTransfer;
    uint256 public maxTransfer;
    uint256 public nonce;
    mapping(bytes32 => bool) public processedTransfers;

    /// @param amount TT base units locked.
    /// @param solanaAmount wTT base units to mint.
    event Locked(
        bytes32 indexed transferId,
        address indexed sender,
        bytes32 indexed solanaRecipient,
        uint256 amount,
        uint64 solanaAmount,
        uint256 nonce
    );
    event Released(bytes32 indexed transferId, address indexed recipient, uint256 amount);
    event RelayerUpdated(address indexed oldRelayer, address indexed newRelayer);
    event TransferLimitsUpdated(uint256 minTransfer, uint256 maxTransfer);

    modifier onlyRelayer() {
        require(msg.sender == relayer, "SolanaVault: caller is not relayer");
        _;
    }

    constructor(address _token, address _relayer, uint256 _minTransfer, uint256 _maxTransfer) Ownable(msg.sender) {
        require(_token != address(0), "SolanaVault: token is zero address");
        require(IERC20Metadata(_token).decimals() == TOKEN_DECIMALS, "SolanaVault: token must have 18 decimals");

        token = IERC20(_token);
        _setRelayer(_relayer);
        _setTransferLimits(_minTransfer, _maxTransfer);
    }

    /// @notice Lock TT so the relayer mints wTT to a Solana wallet.
    /// @param amount TT base units. Must be a multiple of SCALE, so nothing is lost to rounding.
    /// @param solanaRecipient Recipient wallet public key, not a token account.
    /// @return transferId Unique ID the Solana program uses to mint exactly once.
    function lock(uint256 amount, bytes32 solanaRecipient)
        external
        nonReentrant
        whenNotPaused
        returns (bytes32 transferId)
    {
        require(solanaRecipient != bytes32(0), "SolanaVault: recipient is zero");
        require(amount >= minTransfer, "SolanaVault: amount below minimum");
        require(amount <= maxTransfer, "SolanaVault: amount above maximum");
        require(amount % SCALE == 0, "SolanaVault: amount too precise");

        uint256 currentNonce = nonce++;
        transferId = keccak256(
            abi.encode(TRANSFER_DOMAIN, block.chainid, address(this), currentNonce, msg.sender, solanaRecipient, amount)
        );

        token.safeTransferFrom(msg.sender, address(this), amount);

        // maxTransfer is bounded in _setTransferLimits, so this cast cannot truncate.
        emit Locked(transferId, msg.sender, solanaRecipient, amount, uint64(amount / SCALE), currentNonce);
    }

    /// @notice Release TT for a burn on Solana. Each transfer ID can be paid out once.
    function release(address recipient, uint256 amount, bytes32 transferId)
        external
        nonReentrant
        whenNotPaused
        onlyRelayer
    {
        require(recipient != address(0), "SolanaVault: recipient is zero address");
        require(amount > 0, "SolanaVault: amount is zero");
        require(amount <= maxTransfer, "SolanaVault: amount above maximum");
        require(!processedTransfers[transferId], "SolanaVault: transfer already processed");

        processedTransfers[transferId] = true;
        token.safeTransfer(recipient, amount);

        emit Released(transferId, recipient, amount);
    }

    function setRelayer(address newRelayer) external onlyOwner {
        _setRelayer(newRelayer);
    }

    function setTransferLimits(uint256 newMin, uint256 newMax) external onlyOwner {
        _setTransferLimits(newMin, newMax);
    }

    function setPaused(bool paused_) external onlyOwner {
        if (paused_) {
            _pause();
        } else {
            _unpause();
        }
    }

    function _setRelayer(address newRelayer) private {
        require(newRelayer != address(0), "SolanaVault: relayer is zero address");

        emit RelayerUpdated(relayer, newRelayer);
        relayer = newRelayer;
    }

    function _setTransferLimits(uint256 newMin, uint256 newMax) private {
        require(newMin > 0 && newMin <= newMax, "SolanaVault: invalid limits");
        require(newMax / SCALE <= type(uint64).max, "SolanaVault: maximum exceeds uint64");

        minTransfer = newMin;
        maxTransfer = newMax;

        emit TransferLimitsUpdated(newMin, newMax);
    }
}
