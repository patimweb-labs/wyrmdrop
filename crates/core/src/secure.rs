//! From the code to an encrypted channel. SPAKE2 turns the few digits into a
//! strong key: whoever sits in between, even the server, can guess once and is
//! noticed. ML-KEM adds a secret that no quantum computer finds later. Noise (NNpsk0) then protects every connection with fresh keys.
use crate::code::Code;
use anyhow::{Result, ensure};
use aws_lc_rs::kem::{DecapsulationKey, EncapsulationKey, ML_KEM_768};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use snow::{HandshakeState, StatelessTransportState};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::sync::Arc;

const NOISE: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
/// Largest message of Noise, and what remains of it for us.
pub const FRAME: usize = 65535;
pub const PLAIN: usize = FRAME - 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Sender,
    Receiver,
}
/// Known to both devices only. New connections of the same transfer start here.
#[derive(Clone)]
pub struct Root([u8; 32]);
/// Length of a message of SPAKE2.
const WORD: usize = 33;
fn spake(code: &Code, me: Role) -> (Spake2<Ed25519Group>, Vec<u8>) {
    let word = Password::new(code.password());
    let a = Identity::new(b"wyrmdrop/1 sender");
    let b = Identity::new(b"wyrmdrop/1 receiver");
    match me {
        Role::Sender => Spake2::<Ed25519Group>::start_a(&word, &a, &b),
        Role::Receiver => Spake2::<Ed25519Group>::start_b(&word, &a, &b),
    }
}
/// The digits decide who may take part, ML-KEM keeps out whoever records all of
/// it today and owns a quantum computer one day. Each protects without the other.
fn root(word: &[u8], kem: &[u8], hello: &[u8], reply: &[u8]) -> Root {
    let mut m = Hmac::<Sha256>::new_from_slice(word).expect("any length");
    m.update(b"wyrmdrop/1 root");
    m.update(kem);
    m.update(&Sha256::digest(hello));
    m.update(&Sha256::digest(reply));
    Root(m.finalize().into_bytes().into())
}
/// One try of the sender. It is used up by `finish`, so nobody gets a second one.
pub struct Meeting {
    word: Spake2<Ed25519Group>,
    key: DecapsulationKey,
    hello: Vec<u8>,
}
impl Meeting {
    pub fn start(code: &Code) -> Result<(Self, Vec<u8>)> {
        let (word, mut hello) = spake(code, Role::Sender);
        let key = DecapsulationKey::generate(&ML_KEM_768)?;
        hello.extend(key.encapsulation_key()?.key_bytes()?.as_ref());
        let me = Self {
            word,
            key,
            hello: hello.clone(),
        };
        Ok((me, hello))
    }
    pub fn finish(self, reply: &[u8]) -> Result<Root> {
        let (theirs, locked) = reply.split_at_checked(WORD).ok_or_else(wrong)?;
        let word = self.word.finish(theirs).map_err(|_| wrong())?;
        let kem = self.key.decapsulate(locked.into()).map_err(|_| wrong())?;
        Ok(root(&word, kem.as_ref(), &self.hello, reply))
    }
}
/// The one try of the receiver, with the message for the sender.
pub fn answer(code: &Code, hello: &[u8]) -> Result<(Root, Vec<u8>)> {
    let (theirs, key) = hello.split_at_checked(WORD).ok_or_else(wrong)?;
    let (word, mut reply) = spake(code, Role::Receiver);
    let word = word.finish(theirs).map_err(|_| wrong())?;
    let key = EncapsulationKey::new(&ML_KEM_768, key).map_err(|_| wrong())?;
    let (locked, kem) = key.encapsulate().map_err(|_| wrong())?;
    reply.extend(locked.as_ref());
    Ok((root(&word, kem.as_ref(), hello, &reply), reply))
}
pub const WRONG: &str = "Der Code stimmt nicht";
fn wrong() -> anyhow::Error {
    anyhow::anyhow!(WRONG)
}
/// The two messages at the start of every connection.
pub struct Greeting(HandshakeState);
impl Greeting {
    /// `way` tells connections apart, so nothing fits into another one.
    pub fn new(root: &Root, me: Role, way: &[u8]) -> Result<Self> {
        let prologue = [b"wyrmdrop/1 ".as_slice(), way].concat();
        let b = snow::Builder::new(NOISE.parse()?)
            .prologue(&prologue)?
            .psk(0, &root.0)?;
        Ok(Self(match me {
            Role::Sender => b.build_initiator()?,
            Role::Receiver => b.build_responder()?,
        }))
    }
    pub fn write(&mut self) -> Result<Vec<u8>> {
        let mut b = vec![0; 256];
        let n = self.0.write_message(&[], &mut b)?;
        b.truncate(n);
        Ok(b)
    }
    pub fn read(&mut self, m: &[u8]) -> Result<()> {
        let mut b = [0; 256];
        self.0.read_message(m, &mut b).map_err(|_| wrong())?;
        Ok(())
    }
    pub fn done(self) -> Result<(Seal, Unseal)> {
        ensure!(self.0.is_handshake_finished(), "Unerwarteter Zustand");
        let s = Arc::new(self.0.into_stateless_transport_mode()?);
        Ok((
            Seal {
                state: s.clone(),
                next: 0,
            },
            Unseal { state: s, next: 0 },
        ))
    }
}
/// Both directions count for themselves. A message that is missing, repeated or
/// in another place does not open.
pub struct Seal {
    state: Arc<StatelessTransportState>,
    next: u64,
}
impl Seal {
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>> {
        ensure!(plain.len() <= PLAIN, "Nachricht zu groß");
        let mut b = vec![0; plain.len() + 16];
        self.state.write_message(self.next, plain, &mut b)?;
        self.next += 1;
        Ok(b)
    }
}
pub struct Unseal {
    state: Arc<StatelessTransportState>,
    next: u64,
}
impl Unseal {
    pub fn open(&mut self, m: &[u8]) -> Result<Vec<u8>> {
        ensure!((16..=FRAME).contains(&m.len()), "Beschädigte Nachricht");
        let mut b = vec![0; m.len() - 16];
        let done = self.state.read_message(self.next, m, &mut b);
        done.map_err(|_| anyhow::anyhow!("Beschädigte Nachricht"))?;
        self.next += 1;
        Ok(b)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use Role::*;
    fn meet(a: &Code, b: &Code) -> (Root, Root) {
        let (x, hello) = Meeting::start(a).unwrap();
        let (y, reply) = answer(b, &hello).unwrap();
        (x.finish(&reply).unwrap(), y)
    }
    fn greet(a: &Root, b: &Root, ways: [&[u8]; 2]) -> Result<[(Seal, Unseal); 2]> {
        let mut a = Greeting::new(a, Sender, ways[0])?;
        let mut b = Greeting::new(b, Receiver, ways[1])?;
        b.read(&a.write()?)?;
        a.read(&b.write()?)?;
        Ok([a.done()?, b.done()?])
    }
    #[test]
    fn the_right_code_opens_and_a_wrong_one_does_not() {
        let c = Code::new(1).unwrap();
        let (a, b) = meet(&c, &c);
        let [(mut seal, _), (_, mut open)] = greet(&a, &b, [b"x", b"x"]).unwrap();
        let m = seal.seal(b"hello").unwrap();
        assert_eq!(open.open(&m).unwrap(), b"hello");
        // Repeated, changed or left out.
        assert!(open.open(&m).is_err());
        let mut bad = seal.seal(b"second").unwrap();
        let good = bad.clone();
        bad[3] ^= 1;
        assert!(open.open(&bad).is_err());
        assert_eq!(open.open(&good).unwrap(), b"second");
        seal.seal(b"lost").unwrap();
        assert!(open.open(&seal.seal(b"late").unwrap()).is_err());
        assert!(greet(&a, &b, [b"x", b"y"]).is_err());
        let (a, b) = meet(&c, &Code::new(1).unwrap());
        assert_eq!(
            greet(&a, &b, [b"x", b"x"]).err().unwrap().to_string(),
            WRONG
        );
    }
    /// The server knows all messages, but not the digits.
    #[test]
    fn somebody_in_between_has_only_one_guess() {
        let c = Code::new(1).unwrap();
        let (x, hello) = Meeting::start(&c).unwrap();
        let (b, reply) = answer(&Code::new(1).unwrap(), &hello).unwrap();
        let a = x.finish(&reply).unwrap();
        assert!(greet(&a, &b, [b"x", b"x"]).is_err());
        let (x, hello) = Meeting::start(&c).unwrap();
        assert!(x.finish(&hello).is_err(), "reflected");
        for bad in [&b""[..], &hello[..WORD], &hello[..hello.len() - 1]] {
            assert!(answer(&c, bad).is_err());
            assert!(Meeting::start(&c).unwrap().0.finish(bad).is_err());
        }
    }
    /// Whoever breaks SPAKE2 or knows the digits afterwards still lacks the
    /// secret of ML-KEM, and a changed part of it is noticed.
    #[test]
    fn both_secrets_count() {
        let same = |a: &Root, b: &Root| a.0 == b.0;
        let r = root(b"word", b"kem", b"hello", b"reply");
        assert!(same(&r, &root(b"word", b"kem", b"hello", b"reply")));
        for o in [
            root(b"other", b"kem", b"hello", b"reply"),
            root(b"word", b"other", b"hello", b"reply"),
            root(b"word", b"kem", b"other", b"reply"),
            root(b"word", b"kem", b"hello", b"other"),
        ] {
            assert!(!same(&r, &o));
        }
        let c = Code::new(1).unwrap();
        let (x, hello) = Meeting::start(&c).unwrap();
        assert_eq!(hello.len(), WORD + 1184);
        let (b, mut reply) = answer(&c, &hello).unwrap();
        assert_eq!(reply.len(), WORD + 1088);
        reply[WORD + 7] ^= 1;
        let a = x.finish(&reply).unwrap();
        assert!(!same(&a, &b) && greet(&a, &b, [b"x", b"x"]).is_err());
    }
}
