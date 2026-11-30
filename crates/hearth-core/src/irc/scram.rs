//! SASL SCRAM-SHA-256 and SCRAM-SHA-512 (RFC 5802 / RFC 7677), client side,
//! without channel binding.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256, Sha512};

/// The hash a SCRAM mechanism is built on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hash {
    Sha256,
    Sha512,
}

impl Hash {
    /// The SASL mechanism name.
    pub fn mechanism(self) -> &'static str {
        match self {
            Hash::Sha256 => "SCRAM-SHA-256",
            Hash::Sha512 => "SCRAM-SHA-512",
        }
    }

    fn hmac(self, key: &[u8], data: &[u8]) -> Vec<u8> {
        fn run<M: Mac + KeyInit>(key: &[u8], data: &[u8]) -> Vec<u8> {
            let mut mac = <M as KeyInit>::new_from_slice(key).expect("HMAC accepts any key length");
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }
        match self {
            Hash::Sha256 => run::<Hmac<Sha256>>(key, data),
            Hash::Sha512 => run::<Hmac<Sha512>>(key, data),
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha256 => Sha256::digest(data).to_vec(),
            Hash::Sha512 => Sha512::digest(data).to_vec(),
        }
    }

    /// PBKDF2 with this hash's HMAC: the slow step, hundreds of milliseconds
    /// at the iteration counts servers ask for.
    fn salted_password(self, password: &[u8], salt: &[u8], iterations: u32) -> Result<Vec<u8>, String> {
        let failed = |_| "key derivation failed".to_string();
        match self {
            Hash::Sha256 => {
                let mut out = [0u8; 32];
                pbkdf2::pbkdf2::<Hmac<Sha256>>(password, salt, iterations, &mut out).map_err(failed)?;
                Ok(out.to_vec())
            }
            Hash::Sha512 => {
                let mut out = [0u8; 64];
                pbkdf2::pbkdf2::<Hmac<Sha512>>(password, salt, iterations, &mut out).map_err(failed)?;
                Ok(out.to_vec())
            }
        }
    }
}

pub struct Scram {
    hash: Hash,
    password: String,
    client_first_bare: String,
    cnonce: String,
    /// Expected server signature, known after the client-final message.
    server_signature: Option<Vec<u8>>,
}

impl Scram {
    pub fn new(hash: Hash, user: &str, password: &str) -> Self {
        let mut bytes = [0u8; 18];
        if getrandom::fill(&mut bytes).is_err() {
            // getrandom only fails on exotic platforms; fall back to a v4 UUID.
            bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        }
        Self::with_nonce(hash, user, password, &B64.encode(bytes))
    }

    pub fn with_nonce(hash: Hash, user: &str, password: &str, cnonce: &str) -> Self {
        let name = user.replace('=', "=3D").replace(',', "=2C");
        Scram { hash, password: password.to_string(), client_first_bare: format!("n={name},r={cnonce}"), cnonce: cnonce.to_string(), server_signature: None }
    }

    pub fn hash(&self) -> Hash {
        self.hash
    }

    pub fn client_first(&self) -> String {
        format!("n,,{}", self.client_first_bare)
    }

    /// Answer the server-first message with the client-final message. This
    /// derives the key, so call it off the async workers.
    pub fn client_final(&mut self, server_first: &str) -> Result<String, String> {
        let attr = |k: &str| {
            server_first
                .split(',')
                .find_map(|kv| kv.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
                .ok_or_else(|| format!("server-first message is missing '{k}'"))
        };
        let nonce = attr("r")?;
        if !nonce.starts_with(&self.cnonce) || nonce.len() <= self.cnonce.len() {
            return Err("server nonce does not extend the client nonce".into());
        }
        let salt = B64.decode(attr("s")?).map_err(|_| "invalid salt".to_string())?;
        let iterations: u32 = attr("i")?.parse().map_err(|_| "invalid iteration count".to_string())?;
        if iterations == 0 || iterations > 1_000_000 {
            return Err("unreasonable iteration count".into());
        }

        let h = self.hash;
        let salted = h.salted_password(self.password.as_bytes(), &salt, iterations)?;
        let client_key = h.hmac(&salted, b"Client Key");
        let stored_key = h.digest(&client_key);
        let without_proof = format!("c=biws,r={nonce}");
        let auth_message = format!("{},{server_first},{without_proof}", self.client_first_bare);
        let signature = h.hmac(&stored_key, auth_message.as_bytes());
        let proof: Vec<u8> = client_key.iter().zip(&signature).map(|(a, b)| a ^ b).collect();
        let server_key = h.hmac(&salted, b"Server Key");
        self.server_signature = Some(h.hmac(&server_key, auth_message.as_bytes()));
        Ok(format!("{without_proof},p={}", B64.encode(proof)))
    }

    /// Check the server-final message proves the server knows the password.
    pub fn verify(&self, server_final: &str) -> Result<(), String> {
        if let Some(e) = server_final.strip_prefix("e=") {
            return Err(format!("server rejected authentication: {e}"));
        }
        let v = server_final.strip_prefix("v=").ok_or("malformed server-final message")?;
        let got = B64.decode(v.split(',').next().unwrap_or("")).map_err(|_| "malformed server signature")?;
        match &self.server_signature {
            Some(want) if *want == got => Ok(()),
            _ => Err("server signature mismatch".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc7677_vector() {
        let mut s = Scram::with_nonce(Hash::Sha256, "user", "pencil", "rOprNGfwEbeRWgbNEkqO");
        assert_eq!(s.client_first(), "n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
        let server_first = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        assert_eq!(
            s.client_final(server_first).unwrap(),
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        assert!(s.verify("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").is_ok());
        assert!(s.verify("v=AAAA").is_err());
        assert!(s.verify("e=invalid-proof").is_err());
    }

    /// The server's side of the exchange, computed independently with PBKDF2
    /// and HMAC over SHA-512.
    #[test]
    fn sha512_exchange_verifies_against_an_independent_server() {
        type H = Hmac<Sha512>;
        let mac = |key: &[u8], data: &[u8]| {
            let mut m = <H as KeyInit>::new_from_slice(key).unwrap();
            m.update(data);
            m.finalize().into_bytes().to_vec()
        };
        let mut s = Scram::with_nonce(Hash::Sha512, "user", "pencil", "abc");
        assert_eq!(s.hash().mechanism(), "SCRAM-SHA-512");
        let server_first = format!("r=abcdef,s={},i=4096", B64.encode(b"salt"));
        let client_final = s.client_final(&server_first).unwrap();
        let (without_proof, proof) = client_final.rsplit_once(",p=").unwrap();

        let mut salted = [0u8; 64];
        pbkdf2::pbkdf2::<H>(b"pencil", b"salt", 4096, &mut salted).unwrap();
        let client_key = mac(&salted, b"Client Key");
        let auth = format!("n=user,r=abc,{server_first},{without_proof}");
        let signature = mac(&Sha512::digest(&client_key), auth.as_bytes());
        let want: Vec<u8> = client_key.iter().zip(&signature).map(|(a, b)| a ^ b).collect();
        assert_eq!(B64.decode(proof).unwrap(), want);
        assert_eq!(want.len(), 64, "a SHA-512 proof, not a SHA-256 one");
        let server_signature = mac(&mac(&salted, b"Server Key"), auth.as_bytes());
        assert!(s.verify(&format!("v={}", B64.encode(server_signature))).is_ok());
    }

    #[test]
    fn rejects_foreign_nonce_and_escapes_names() {
        let mut s = Scram::with_nonce(Hash::Sha256, "a,b=c", "pw", "abc");
        assert_eq!(s.client_first(), "n,,n=a=2Cb=3Dc,r=abc");
        assert!(s.client_final("r=zzz,s=AAAA,i=4096").is_err());
        assert!(s.client_final("r=abcdef,s=AAAA,i=0").is_err());
    }

    #[test]
    fn malformed_server_first_messages_are_reported() {
        let mut s = Scram::with_nonce(Hash::Sha512, "u", "p", "abc");
        assert!(s.client_final("r=abcdef,s=AAAA,i=0").unwrap_err().contains("iteration"));
        assert!(s.client_final("r=abcdef,s=AAAA,i=99999999").unwrap_err().contains("iteration"));
        assert!(s.client_final("r=abcdef,s=AAAA").unwrap_err().contains("missing 'i'"));
        assert!(s.client_final("r=abcdef,s=@@@,i=4096").unwrap_err().contains("salt"));
        // A nonce that merely repeats ours adds nothing from the server.
        assert!(s.client_final("r=abc,s=AAAA,i=4096").is_err());
    }

    #[test]
    fn verify_before_the_client_final_message_fails() {
        assert!(Scram::new(Hash::Sha256, "u", "p").verify("v=AAAA").is_err());
    }

    #[test]
    fn random_nonces_differ() {
        assert_ne!(Scram::new(Hash::Sha256, "u", "p").client_first(), Scram::new(Hash::Sha256, "u", "p").client_first());
    }
}
