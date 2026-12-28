//! Everything about a transfer that needs no network.
pub mod code;
pub mod files;
pub mod secure;
pub mod store;
pub mod wire;

pub fn random<const N: usize>() -> anyhow::Result<[u8; N]> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(b)
}
