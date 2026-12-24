//! Passwords, and the codes and tokens that the server makes.

use anyhow::{Result, anyhow};
use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;

use crate::error::{self, refuse};

/// As NIST asks for when there is nothing besides the password.
const LEAST_CHARACTERS: usize = 15;

/// Each takes 19 MB and some time.
static HASHING: Semaphore = Semaphore::const_new(4);

/// Without letters that look like digits.
const LETTERS: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("The system has no random numbers: {error}"))?;
    Ok(bytes)
}

/// Something that nobody guesses, for programs to keep. The name says what it is, should it be found somewhere.
pub fn token(name: &str) -> Result<String> {
    let bytes: String = random::<32>()?.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("hangar-{name}-{bytes}"))
}

/// The same for a person to pass on, which works once.
pub fn code() -> Result<String> {
    let letters: Vec<_> = random::<20>()?.iter().map(|byte| char::from(LETTERS[usize::from(byte % 32)])).collect();
    Ok(letters.chunks(5).map(String::from_iter).collect::<Vec<_>>().join("-"))
}

/// A short name for something, that nothing else has.
pub fn id() -> Result<String> {
    Ok(random::<6>()?.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// What is kept of a code or a token. They are random, so they need no slow hash.
pub fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.trim()).to_vec()
}

/// Refuses a password that others would guess.
pub fn check_password(password: &str, name: &str) -> error::Result<()> {
    if password.chars().count() < LEAST_CHARACTERS {
        refuse!(BAD_REQUEST, "The password needs {LEAST_CHARACTERS} characters or more. A few words are easy to remember");
    }
    if password.len() > 1000 {
        refuse!(BAD_REQUEST, "The password is too long");
    }
    // It looks only at the start, as it takes longer the more there is.
    let start: String = password.chars().take(60).collect();
    if u8::from(zxcvbn::zxcvbn(&start, &[name, "hangar"]).score()) < 3 {
        refuse!(BAD_REQUEST, "The password is easy to guess. Take one that is less common, such as a few random words");
    }
    Ok(())
}

pub async fn hash_password(password: String) -> Result<String> {
    let _turn = HASHING.acquire().await?;
    spawn_blocking(move || {
        // By default it is Argon2id, with as much work as OWASP asks for.
        let hash = Argon2::default().hash_password(password.as_bytes()).map_err(|error| anyhow!("Couldn't hash a password: {error}"))?;
        Ok(hash.to_string())
    })
    .await?
}

/// Takes as long if there is no hash, so that nobody learns whether there is.
pub async fn verify_password(password: String, hash: Option<String>) -> Result<bool> {
    let _turn = HASHING.acquire().await?;
    spawn_blocking(move || {
        let Some(hash) = hash else {
            let _ = Argon2::default().hash_password(password.as_bytes());
            return Ok(false);
        };
        let hash = PasswordHash::new(&hash).map_err(|error| anyhow!("A password's hash is damaged: {error}"))?;
        Ok(Argon2::default().verify_password(password.as_bytes(), &hash).is_ok())
    })
    .await?
}
