use alloy::providers::{Provider, ProviderBuilder};
use alloy::primitives::Address;
use alloy::sol;
use eyre::Result;

// Define smart contract interfaces similar to how you'd define a REST API client in web2
// The sol! macro generates Rust types from Solidity interface definitions
sol! {
    #[sol(rpc)]
    interface IUniswapV3Pool {
        // slot0 is like a GET endpoint that returns the current pool state
        // sqrtPriceX96 is the current price encoded in a special format (explained below)
        function slot0() external view returns (
            uint160 sqrtPriceX96,
            int24 tick,
            uint16 observationIndex,
            uint16 observationCardinality,
            uint16 observationCardinalityNext,
            uint8 feeProtocol,
            bool unlocked
        );

        // These are like GET endpoints that return the token contract addresses in the pool
        function token0() external view returns (address);
        function token1() external view returns (address);
    }

    #[sol(rpc)]
    interface IERC20 {
        // Returns how many decimal places the token uses (e.g., USDC uses 6, ETH uses 18)
        // Similar to how currency APIs return precision info
        function decimals() external view returns (uint8);

        // Returns the token symbol (e.g., "WETH", "USDC")
        function symbol() external view returns (string);
    }
}

// Computes the smart contract address of a Uniswap pool without making a blockchain call
// Think of this like computing a deterministic URL from parameters
// In Ethereum, contract addresses can be deterministically calculated using CREATE2
fn compute_pool_address(
    token_a: Address,
    token_b: Address,
    fee: u32, // Fee tier in basis points (e.g., 3000 = 0.3%)
) -> Address {
    use alloy::primitives::{keccak256, B256};

    // Uniswap always sorts tokens by address to ensure the same pool for TokenA-TokenB and TokenB-TokenA
    // Like normalizing query parameters in a URL
    let (token0, token1) = if token_a < token_b {
        (token_a, token_b)
    } else {
        (token_b, token_a)
    };

    // The factory contract address that creates all Uniswap pools on Base
    // Think of this as the base URL for the API
    let factory = "0x33128a8fC17869897dcE68Ed026d694621f6FDfD".parse::<Address>().unwrap();

    // A unique hash for the pool contract bytecode - like a version identifier
    let pool_init_code_hash: B256 = "0xe34f199b19b2b4f47f68442619d555527d244f78a3297ea89325f843f87b8b54"
        .parse()
        .unwrap();

    // CREATE2 uses a "salt" (unique identifier) to compute the address
    // The salt is: keccak256(abi.encode(token0, token1, fee))
    // This is similar to hashing parameters to create a deterministic cache key

    // In Ethereum's ABI encoding, all parameters are padded to 32 bytes
    let mut encoded = Vec::new();
    // Addresses are 20 bytes, so pad with 12 zeros
    encoded.extend_from_slice(&[0u8; 12]);
    encoded.extend_from_slice(token0.as_slice());
    encoded.extend_from_slice(&[0u8; 12]);
    encoded.extend_from_slice(token1.as_slice());
    // Fee is uint24 (3 bytes), so pad with 29 zeros
    encoded.extend_from_slice(&[0u8; 29]);
    encoded.extend_from_slice(&fee.to_be_bytes()[1..]); // Skip first byte to get 3 bytes

    // Hash the encoded parameters to create the salt
    let salt = keccak256(&encoded);

    // CREATE2 address formula: keccak256(0xff ++ factory ++ salt ++ initCodeHash)
    // This is a deterministic way to compute where a contract will be deployed
    let mut create2_input = Vec::new();
    create2_input.push(0xff); // Special prefix for CREATE2
    create2_input.extend_from_slice(factory.as_slice());
    create2_input.extend_from_slice(salt.as_slice());
    create2_input.extend_from_slice(pool_init_code_hash.as_slice());

    let hash = keccak256(&create2_input);
    // Addresses are the last 20 bytes of the hash (skip first 12 bytes)
    Address::from_slice(&hash[12..])
}

// Fetches the price of one token in terms of another from Uniswap V3
// Similar to calling a price API, but we're reading directly from the blockchain
// Returns (price, symbol_a, symbol_b)
async fn get_token_price<P, T, N>(
    provider: &P, // The blockchain RPC client (like an HTTP client for APIs)
    token_a: Address, // First token address (like a ticker symbol)
    token_b: Address, // Second token address
    fee: u32, // The pool's fee tier (3000 = 0.3%, 500 = 0.05%, 10000 = 1%)
) -> Result<(f64, String, String)>
where
    P: Provider<T, N>,
    T: alloy::transports::Transport + Clone,
    N: alloy::network::Network,
{
    // Step 1: Calculate the pool address (like building an API endpoint URL)
    let pool_address = compute_pool_address(token_a, token_b, fee);
    println!("Pool address: {}", pool_address);

    // Step 2: Create a contract instance (like creating an API client)
    let pool = IUniswapV3Pool::new(pool_address, provider);

    // Step 3: Fetch which token is token0 and which is token1
    // Uniswap sorts tokens alphabetically by address
    let token0 = pool.token0().call().await?._0;
    let token1 = pool.token1().call().await?._0;

    println!("Token0: {}", token0);
    println!("Token1: {}", token1);

    // Step 4: Get the decimal precision and symbols for each token
    // Like finding out if a currency uses 2 decimals (USD) or 0 decimals (JPY)
    let token0_contract = IERC20::new(token0, provider);
    let token1_contract = IERC20::new(token1, provider);

    let decimals0 = token0_contract.decimals().call().await?._0;
    let decimals1 = token1_contract.decimals().call().await?._0;
    let symbol0 = token0_contract.symbol().call().await?._0;
    let symbol1 = token1_contract.symbol().call().await?._0;

    println!("Token0: {} (decimals: {})", symbol0, decimals0);
    println!("Token1: {} (decimals: {})", symbol1, decimals1);

    // Step 5: Get the current price from the pool
    // slot0 returns multiple values, we only need sqrtPriceX96
    let slot0_result = pool.slot0().call().await?;
    let sqrt_price_x96 = slot0_result.sqrtPriceX96;

    println!("sqrtPriceX96: {}", sqrt_price_x96);

    // Step 6: Convert the encoded price to a human-readable number
    //
    // Why is the price encoded as sqrtPriceX96?
    // - Uniswap V3 stores the square root of the price to make math more efficient
    // - X96 means the value is multiplied by 2^96 for precision (like fixed-point math)
    // - Think of it like storing cents instead of dollars, but with way more precision
    //
    // To get the actual price:
    // 1. Divide by 2^96 to remove the fixed-point scaling
    // 2. Square it to undo the square root
    // 3. Adjust for token decimals (like converting between currencies with different precision)

    let sqrt_price = sqrt_price_x96.to_string().parse::<f64>()?;
    let q96 = 2_f64.powi(96); // 2^96 scaling factor

    // Remove the square root by squaring, and remove the X96 scaling
    let price_raw = (sqrt_price / q96).powi(2);

    // Adjust for decimal differences
    // If token0 has 18 decimals and token1 has 6 decimals, multiply by 10^12
    let decimal_adjustment = 10_f64.powi(decimals0 as i32 - decimals1 as i32);
    let price = price_raw * decimal_adjustment;

    // Step 7: Return the price and symbols in the order requested by the caller
    // If they asked for token_a price in terms of token_b, make sure we return it that way
    if token_a == token0 {
        // price already represents token1/token0, which is what we want
        Ok((price, symbol0, symbol1))
    } else {
        // Flip the price to get token0/token1
        Ok((1.0 / price, symbol1, symbol0))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Set up the blockchain RPC connection (like configuring an HTTP client)
    let rpc_url = "https://1rpc.io/base".parse()?;
    let provider = ProviderBuilder::new().on_http(rpc_url);

    // Example token addresses on Base network
    let weth: Address = "0x4200000000000000000000000000000000000006".parse()?; // Wrapped ETH
    let usdc: Address = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".parse()?; // USD Coin
    let fee = 3000u32; // 0.3% fee tier (most common)

    let (price, symbol_a, symbol_b) = get_token_price(&provider, weth, usdc, fee).await?;

    println!("Fetching price of {} in terms of {} on Uniswap V3 (Base)...\n", symbol_a, symbol_b);
    println!("Price: {} {} per {}", price, symbol_b, symbol_a);

    Ok(())
}
