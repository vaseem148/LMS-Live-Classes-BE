//! What the school signs. Everything that stands on the paper stands in the code on it as well, together with a signature
//! (Ed25519). Whoever has the public key of the school can check it without asking the school, and without a network.

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD as BASE64};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::Serialize;

use crate::Dice;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Certificate {
    pub number: String,
    pub school: String,
    pub name: String,
    pub course: String,
    /// Days since 1970.
    pub day: u32,
    /// Of a hundred.
    pub score: u8,
    /// How long the learner has listened in class.
    pub minutes: u32,
}

/// The first byte. Another way to write a certificate gets another one.
const FORM: u8 = 1;
const SIGNED: usize = 64;
/// More does not fit into a code that a phone can still read from paper.
pub const LONGEST_NAME: usize = 60;

/// Without letters that look like others.
const LETTERS: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

/// A number that one can read out on the phone.
pub fn new_number(seed: u64) -> String {
    let mut dice = Dice::new(seed);
    let mut four = || (0..4).map(|_| char::from(LETTERS[dice.below(LETTERS.len())])).collect::<String>();
    format!("{}-{}", four(), four())
}

fn cut(text: &str) -> &str {
    text.char_indices().nth(LONGEST_NAME).map_or(text, |(end, _)| &text[..end])
}

impl Certificate {
    fn write(&self) -> Vec<u8> {
        let mut out = vec![FORM];
        out.extend(self.day.to_be_bytes());
        out.push(self.score);
        out.extend(self.minutes.to_be_bytes());
        for text in [&self.number, &self.school, &self.name, &self.course] {
            let text = cut(text).as_bytes();
            out.push(text.len() as u8);
            out.extend(text);
        }
        out
    }

    fn read(bytes: &[u8]) -> Option<Self> {
        let mut rest = bytes;
        let mut take = |count: usize| {
            let (head, tail) = rest.split_at_checked(count)?;
            rest = tail;
            Some(head)
        };
        if take(1)?[0] != FORM {
            return None;
        }
        let day = u32::from_be_bytes(take(4)?.try_into().ok()?);
        let score = take(1)?[0];
        let minutes = u32::from_be_bytes(take(4)?.try_into().ok()?);
        let mut text = || {
            let long = usize::from(take(1)?[0]);
            String::from_utf8(take(long)?.to_vec()).ok()
        };
        let (number, school, name, course) = (text()?, text()?, text()?, text()?);
        rest.is_empty().then_some(Self { number, school, name, course, day, score, minutes })
    }

    /// The text that stands in the code on the paper.
    pub fn sign(&self, key: &SigningKey) -> String {
        let mut bytes = self.write();
        let signature = key.sign(&bytes);
        bytes.extend(signature.to_bytes());
        BASE64.encode(bytes)
    }

    /// What was signed, if it was this school that has signed it, and nobody has changed a letter since then.
    pub fn check(text: &str, key: &VerifyingKey) -> Option<Self> {
        let bytes = BASE64.decode(text.trim()).ok()?;
        let (content, signature) = bytes.split_at_checked(bytes.len().checked_sub(SIGNED)?)?;
        let signature = Signature::from_slice(signature).ok()?;
        key.verify_strict(content, &signature).ok()?;
        Self::read(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }
    fn paper() -> Certificate {
        Certificate {
            number: new_number(5),
            school: "Sabbura Evening School".into(),
            name: "ليلى Haddad".into(),
            course: "The moon and the sky".into(),
            day: 20_817,
            score: 91,
            minutes: 312,
        }
    }

    #[test]
    fn what_was_signed_can_be_read_again() {
        let text = paper().sign(&key(1));
        assert_eq!(Certificate::check(&text, &key(1).verifying_key()), Some(paper()));
        assert!(text.len() < 240, "{} letters are too many for a code on paper", text.len());
    }

    #[test]
    fn no_letter_can_be_changed() {
        let text = paper().sign(&key(1));
        let mut bytes = BASE64.decode(&text).unwrap();
        for i in 0..bytes.len() {
            for bit in [1, 16, 128] {
                bytes[i] ^= bit;
                assert_eq!(Certificate::check(&BASE64.encode(&bytes), &key(1).verifying_key()), None, "byte {i}");
                bytes[i] ^= bit;
            }
        }
        for long in 0..bytes.len() {
            assert_eq!(Certificate::check(&BASE64.encode(&bytes[..long]), &key(1).verifying_key()), None);
        }
        assert_eq!(Certificate::check("no certificate at all", &key(1).verifying_key()), None);
    }

    #[test]
    fn another_school_cannot_sign_for_us() {
        let text = paper().sign(&key(2));
        assert_eq!(Certificate::check(&text, &key(1).verifying_key()), None);
    }

    #[test]
    fn a_long_name_is_cut_between_two_letters() {
        let long = Certificate { name: "م".repeat(300), ..paper() };
        let read = Certificate::check(&long.sign(&key(1)), &key(1).verifying_key()).unwrap();
        assert_eq!(read.name.chars().count(), LONGEST_NAME);
    }

    #[test]
    fn numbers_can_be_read_out() {
        let number = new_number(77);
        assert!(number.len() == 9 && !number.contains(['0', 'O', '1', 'I']), "{number}");
        assert_ne!(number, new_number(78));
    }
}
