//! An address range, such as `192.0.2.0/24` or `2001:db8::/32`, and
//! whether it holds an address or another range.

use std::{
    fmt,
    net::{IpAddr, Ipv6Addr},
};

use anyhow::{Context, bail};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Prefix {
    address: IpAddr,
    len: u8,
}

impl Prefix {
    /// Parses `address/len`, or a bare address as a range of one. The
    /// address is kept as written; only its first `len` bits count.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let (address, len) = match text.split_once('/') {
            Some((address, len)) => (address, Some(len)),
            None => (text, None),
        };
        let address: IpAddr = address
            .parse()
            .with_context(|| format!("{text:?} is not an address range"))?;
        let max = Self::bits(address);
        let len = match len {
            Some(len) => len
                .parse::<u8>()
                .with_context(|| format!("{text:?} has no prefix length"))?,
            None => max,
        };
        if len > max {
            bail!("{text:?} is longer than its address");
        }
        Ok(Self { address, len })
    }

    /// The range of just `address`.
    pub fn single(address: IpAddr) -> Self {
        Self {
            address,
            len: Self::bits(address),
        }
    }

    /// The /56 starting at `address`, as api-v2 counts an IPv6 caller.
    pub fn v6_56(address: Ipv6Addr) -> Self {
        Self {
            address: IpAddr::V6(address),
            len: 56,
        }
    }

    fn bits(address: IpAddr) -> u8 {
        match address {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        }
    }

    /// Whether `address` is in the range.
    pub fn contains(&self, address: IpAddr) -> bool {
        match (self.address, address) {
            (IpAddr::V4(range), IpAddr::V4(address)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.len)).unwrap_or(0);
                u32::from(range) & mask == u32::from(address) & mask
            }
            (IpAddr::V6(range), IpAddr::V6(address)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.len))
                    .unwrap_or(0);
                u128::from(range) & mask == u128::from(address) & mask
            }
            _ => false,
        }
    }

    /// Whether every address of `other` is in this range.
    pub fn covers(&self, other: &Self) -> bool {
        other.len >= self.len && self.contains(other.address)
    }

    /// Whether this range and `other` share any address.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.covers(other) || other.covers(self)
    }
}

impl fmt::Display for Prefix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.address, self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefix(text: &str) -> Prefix {
        Prefix::parse(text).unwrap()
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn holds_the_addresses_in_its_range() {
        let range = prefix("192.0.2.0/24");
        assert!(range.contains(ip("192.0.2.0")));
        assert!(range.contains(ip("192.0.2.255")));
        assert!(!range.contains(ip("192.0.3.0")));
        assert!(!range.contains(ip("2001:db8::1")));
        let v6 = prefix("2001:db8:1200::/40");
        assert!(v6.contains(ip("2001:db8:12ff::1")));
        assert!(!v6.contains(ip("2001:db8:1300::1")));
    }

    #[test]
    fn a_bare_address_is_a_range_of_one() {
        let one = prefix("192.0.2.7");
        assert_eq!(one.len, 32);
        assert!(one.contains(ip("192.0.2.7")));
        assert!(!one.contains(ip("192.0.2.8")));
    }

    #[test]
    fn zero_bits_hold_everything_of_their_family() {
        assert!(prefix("0.0.0.0/0").contains(ip("198.51.100.1")));
        assert!(prefix("::/0").contains(ip("2001:db8::1")));
        assert!(!prefix("::/0").contains(ip("198.51.100.1")));
    }

    #[test]
    fn covers_and_overlaps_compare_ranges() {
        let wide = prefix("2001:db8::/32");
        let narrow = prefix("2001:db8:1200::/56");
        assert!(wide.covers(&narrow));
        assert!(!narrow.covers(&wide));
        assert!(narrow.overlaps(&wide));
        assert!(!prefix("2001:db9::/32").overlaps(&narrow));
    }

    #[test]
    fn refuses_what_is_not_a_range() {
        for text in [
            "",
            "192.0.2.0/33",
            "2001:db8::/129",
            "192.0.2.0/x",
            "example.com",
        ] {
            assert!(Prefix::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn shows_as_address_and_length() {
        assert_eq!(prefix("2001:db8::/32").to_string(), "2001:db8::/32");
    }
}
