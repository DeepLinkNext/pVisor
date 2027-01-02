//! Match escape keys only on interactive terminals, across read boundaries.
#[derive(Clone, Debug)]
pub(super) struct Keys(Vec<u8>);

impl Default for Keys {
    fn default() -> Self {
        Self(vec![16, 17])
    }
}

impl std::str::FromStr for Keys {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, String> {
        if value.is_empty() {
            return Ok(Self::default());
        }
        value
            .split(',')
            .map(|key| match key.as_bytes() {
                [byte] if byte.is_ascii() => Ok(*byte),
                b"ctrl-@" => Ok(0),
                b"ctrl-[" => Ok(27),
                b"ctrl-\\" => Ok(28),
                b"ctrl-]" => Ok(29),
                b"ctrl-^" => Ok(30),
                b"ctrl-_" => Ok(31),
                b"ctrl-?" => Ok(127),
                b"ctrl- " => Ok(0),
                _ => match key.strip_prefix("ctrl-").map(str::as_bytes) {
                    Some([letter @ b'a'..=b'z']) => Ok(letter - b'a' + 1),
                    _ => Err(format!("invalid detach key: {key:?}")),
                },
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

impl Keys {
    // Retain only a suffix that can still become the escape sequence.
    pub(super) fn split(&self, bytes: &mut Vec<u8>, eof: bool) -> (Vec<u8>, bool) {
        if let Some(pos) = bytes.windows(self.0.len()).position(|w| w == self.0) {
            bytes.truncate(pos);
            return (std::mem::take(bytes), true);
        }
        let keep = if eof {
            0
        } else {
            (1..self.0.len().min(bytes.len() + 1))
                .rev()
                .find(|&n| bytes.ends_with(&self.0[..n]))
                .unwrap_or(0)
        };
        let pending = bytes.split_off(bytes.len() - keep);
        (std::mem::replace(bytes, pending), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_preserves_unmatched_keys_and_handles_split_reads() {
        let keys = Keys::default();
        let mut input = b"cmd\x10".to_vec();
        assert_eq!(keys.split(&mut input, false), (b"cmd".to_vec(), false));
        input.extend(b"x\x10\x10");
        assert_eq!(
            keys.split(&mut input, false),
            (b"\x10x\x10".to_vec(), false)
        );
        input.push(17);
        assert_eq!(keys.split(&mut input, false), (vec![], true));
        let keys = "ctrl-b,ctrl-d".parse::<Keys>().unwrap();
        assert_eq!(
            keys.split(&mut b"go\x02\x04".to_vec(), false),
            (b"go".to_vec(), true)
        );
        assert_eq!(keys.split(&mut vec![2], true), (vec![2], false));
        assert!("ctrl-wrong".parse::<Keys>().is_err());
    }
}
