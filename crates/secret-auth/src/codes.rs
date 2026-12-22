//! Random tokens for programs and random codes for people.

use sha2::{Digest, Sha256};

/// No I, L, O, or U, which are easily misread.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LENGTH: usize = 16;

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the operating system provides randomness");
    bytes
}

pub const SESSION_PREFIX: &str = "secret_session_";
pub const API_PREFIX: &str = "secret_api_";

/// 256 random bits. The prefix lets people and secret scanners recognise it.
pub fn new_token(prefix: &str) -> String {
    let hex: String = random::<32>().iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}{hex}")
}

/// 80 random bits, like `7K3M-Q2ZX-90RT-VWBA`.
pub fn new_code() -> String {
    let bytes = random::<CODE_LENGTH>();
    let chars: Vec<char> = bytes
        .iter()
        .map(|b| ALPHABET[usize::from(b % 32)] as char)
        .collect();
    let groups: Vec<String> = chars.chunks(4).map(|c| c.iter().collect()).collect();
    groups.join("-")
}

pub fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Hashes a code as typed by a person: any case, with or without separators,
/// and with misread letters corrected.
pub fn hash_code(typed: &str) -> Vec<u8> {
    let code: String = typed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect();
    hash(&code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_survive_being_typed_by_a_person() {
        let code = new_code();
        assert_eq!(code.len(), 19);
        let sloppy = code
            .to_lowercase()
            .replace('-', " ")
            .replace('1', "l")
            .replace('0', "o");
        assert_eq!(hash_code(&code), hash_code(&sloppy));
        assert_ne!(hash_code(&code), hash_code(&new_code()));
    }
}
