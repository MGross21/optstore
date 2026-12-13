pub const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";

pub fn encode(bytes: &[u8]) -> String {
    let len = (bytes.len() * 8 - 1) / 5 + 1;
    (0..len)
        .rev()
        .map(|n| {
            let (i, j) = (n * 5 / 8, n * 5 % 8);
            let mut c = u16::from(bytes[i]) >> j;
            if i + 1 < bytes.len() {
                c |= u16::from(bytes[i + 1]) << (8 - j);
            }
            ALPHABET[usize::from(c & 0x1f)] as char
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    #[test]
    fn sha256_of_empty() {
        let digest: [u8; 32] = Sha256::digest(b"").into();
        assert_eq!(
            super::encode(&digest),
            "0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73"
        );
    }
}
