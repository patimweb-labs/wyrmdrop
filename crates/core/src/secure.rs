//! From the code to an encrypted channel. SPAKE2 turns the few digits into a
//! strong key: whoever sits in between, even the server, can guess once and is
//! noticed. Noise (NNpsk0) then protects every connection with fresh keys.
use crate::code::Code;
use anyhow::{Result, ensure};
use hmac::{Hmac, Mac};
use sha2::Sha256;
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
/// One try with a code. It is used up by `finish`, so nobody gets a second one.
pub struct Meeting(Spake2<Ed25519Group>);
/// Known to both devices only. New connections of the same transfer start here.
#[derive(Clone)]
pub struct Root([u8; 32]);
impl Meeting {
    pub fn start(code: &Code, me: Role) -> (Self, Vec<u8>) {
        let word = Password::new(code.password());
        let a = Identity::new(b"wyrmdrop/0 sender");
        let b = Identity::new(b"wyrmdrop/0 receiver");
        let (state, message) = match me {
            Role::Sender => Spake2::<Ed25519Group>::start_a(&word, &a, &b),
            Role::Receiver => Spake2::<Ed25519Group>::start_b(&word, &a, &b),
        };
        (Self(state), message)
    }
    pub fn finish(self, theirs: &[u8]) -> Result<Root> {
        let key = self.0.finish(theirs).map_err(|_| wrong())?;
        let mut m = Hmac::<Sha256>::new_from_slice(&key).expect("any length");
        m.update(b"wyrmdrop/0 root");
        Ok(Root(m.finalize().into_bytes().into()))
    }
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
        let prologue = [b"wyrmdrop/0 ".as_slice(), way].concat();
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
        let (x, mx) = Meeting::start(a, Sender);
        let (y, my) = Meeting::start(b, Receiver);
        (x.finish(&my).unwrap(), y.finish(&mx).unwrap())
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
        let (x, mx) = Meeting::start(&c, Sender);
        let (z, mz) = Meeting::start(&Code::new(1).unwrap(), Receiver);
        let (a, b) = (x.finish(&mz).unwrap(), z.finish(&mx).unwrap());
        assert!(greet(&a, &b, [b"x", b"x"]).is_err());
        let (x, _) = Meeting::start(&c, Sender);
        assert!(x.finish(&mx).is_err(), "reflected");
        let (x, _) = Meeting::start(&c, Sender);
        assert!(x.finish(b"").is_err());
    }
}
