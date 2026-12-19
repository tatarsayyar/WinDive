//! Offline packaging only. Secret seed arrives on an anonymous pipe, never argv.
use ed25519_dalek::{Signer, SigningKey};
use std::io::Read;
fn main() -> std::io::Result<()> {
    let mut seed = [0; 32];
    std::io::stdin().read_exact(&mut seed)?;
    let key = SigningKey::from_bytes(&seed);
    seed.fill(0);
    let payload = std::fs::read(std::env::args_os().nth(1).expect("payload path"))?;
    let b64 = data_encoding::BASE64;
    println!("{}", b64.encode(key.verifying_key().as_bytes()));
    println!("{}", b64.encode(&key.sign(&payload).to_bytes()));
    Ok(())
}
