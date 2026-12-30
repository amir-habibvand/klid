//! Random passwords.
use anyhow::{Result, anyhow, bail};
use zeroize::Zeroizing;

const LOWER: &str = "abcdefghijklmnopqrstuvwxyz";
const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const DIGITS: &str = "0123456789";
const SYMBOLS: &str = "!@#$%^&*-_=+?";

pub const LENGTH: usize = 20;

/// A password with at least one character of every kind.
pub fn password(length: usize, symbols: bool) -> Result<Zeroizing<String>> {
    if !(8..=256).contains(&length) {
        bail!("the length must be between 8 and 256");
    }
    let kinds = if symbols { &[LOWER, UPPER, DIGITS, SYMBOLS][..] } else { &[LOWER, UPPER, DIGITS] };
    let all: Vec<u8> = kinds.concat().into_bytes();
    // Bytes above the last full multiple would make some characters more likely.
    let limit = 256 / all.len() * all.len();
    loop {
        let mut out = Zeroizing::new(String::with_capacity(length));
        while out.len() < length {
            let mut b = [0u8; 1];
            getrandom::fill(&mut b).map_err(|e| anyhow!("no randomness available: {e}"))?;
            if (b[0] as usize) < limit {
                out.push(all[b[0] as usize % all.len()] as char);
            }
        }
        // Starting over, instead of replacing characters, keeps every valid password equally likely.
        if kinds.iter().all(|k| out.chars().any(|c| k.contains(c))) {
            return Ok(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_have_every_kind() {
        for _ in 0..200 {
            let p = password(8, true).unwrap();
            assert_eq!(p.len(), 8);
            assert!([LOWER, UPPER, DIGITS, SYMBOLS].iter().all(|k| p.chars().any(|c| k.contains(c))));
            assert!(password(30, false).unwrap().chars().all(|c| c.is_ascii_alphanumeric()));
        }
        assert_ne!(password(20, true).unwrap(), password(20, true).unwrap());
        assert!(password(7, true).is_err() && password(257, true).is_err());
    }
}
