//! Twelve digits that somebody can read out. The first four say where to meet
//! and are known to the server, the other eight are only for the two devices.
use anyhow::Result;

const SECRET: u32 = 100_000_000;
#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    pub place: u16,
    secret: u32,
}
impl Code {
    pub fn new(place: u16) -> Result<Self> {
        // Values at the end would make some secrets more likely than others.
        let secret = loop {
            let n = u32::from_le_bytes(crate::random()?);
            if n < u32::MAX - u32::MAX % SECRET {
                break n % SECRET;
            }
        };
        Ok(Self { place, secret })
    }
    pub fn show(&self) -> String {
        let (a, b) = (self.secret / 10_000, self.secret % 10_000);
        format!("{:04} {a:04} {b:04}", self.place)
    }
    pub fn link(&self, server: &str) -> String {
        format!("{server}/holen#{}", self.show().replace(' ', "-"))
    }
    /// Takes a code as people type it, or a whole link with its server.
    pub fn read(typed: &str) -> Option<(Option<String>, Self)> {
        let typed: String = typed.chars().filter(|c| !c.is_whitespace()).collect();
        let (server, digits) = match typed.split_once('#') {
            Some((page, d)) => (Some(server(page.strip_suffix("/holen")?)?), d),
            None => (None, &*typed),
        };
        if digits.chars().any(|c| !c.is_ascii_digit() && c != '-') {
            return None;
        }
        let digits: String = digits.chars().filter(char::is_ascii_digit).collect();
        if digits.len() != 12 {
            return None;
        }
        let place = digits[..4].parse().ok()?;
        let secret = digits[4..].parse().ok()?;
        Some((server, Self { place, secret }))
    }
    pub(crate) fn password(&self) -> [u8; 4] {
        self.secret.to_be_bytes()
    }
}
/// Cleans up an address as people type it. None if it would be unencrypted.
pub fn server(typed: &str) -> Option<String> {
    let s = typed.trim().trim_end_matches('/');
    let s = if s.contains("://") {
        s.to_owned()
    } else {
        format!("https://{s}")
    };
    let here = |n: &&str| {
        let port = n.strip_prefix("127.0.0.1:");
        port.is_some_and(|p| p.parse::<u16>().is_ok())
    };
    let name = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://").filter(here))?;
    let fine = |c: char| c.is_ascii_alphanumeric() || ".-:[]".contains(c);
    (!name.is_empty() && name.len() < 254 && name.chars().all(fine)).then_some(s)
}
#[test]
fn codes_survive_talking_and_typing() {
    let c = Code {
        place: 7,
        secret: 1_200_034,
    };
    assert_eq!(c.show(), "0007 0120 0034");
    for s in ["0007 0120 0034", "000701200034", " 0007-0120-0034\n"] {
        let (server, read) = Code::read(s).unwrap();
        assert!(server.is_none() && read == c);
    }
    let link = c.link("https://drop.example");
    assert_eq!(link, "https://drop.example/holen#0007-0120-0034");
    let (server, read) = Code::read(&link).unwrap();
    assert!(server.as_deref() == Some("https://drop.example") && read == c);
    for bad in [
        "",
        "0007 0120 003",
        "0007 0120 00345",
        "0007 0120 003x",
        "http://drop.example/holen#0007-0120-0034",
        "https://drop.example/x#0007-0120-0034",
    ] {
        assert!(Code::read(bad).is_none(), "{bad}");
    }
}
