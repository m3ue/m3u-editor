//! `Hashids\Hashids` (hashids/hashids 5), the encoding half: a number to a short, salted key,
//! as the short URL package makes its `url_key`s.

const GUARD_DIV: f64 = 12.0;
const SEP_DIV: f64 = 3.5;
const SEPS: &str = "cfhistuCFHISTU";

/// A configured encoder (`new Hashids($salt, $minHashLength, $alphabet)`).
pub struct Hashids {
    salt: Vec<char>,
    min_length: usize,
    alphabet: Vec<char>,
    guards: Vec<char>,
}

impl Hashids {
    /// The constructor's alphabet, separators and guards. The alphabet needs 16 unique
    /// characters and no spaces, as PHP throws otherwise.
    pub fn new(salt: &str, min_length: usize, alphabet: &str) -> Option<Self> {
        let salt: Vec<char> = salt.chars().collect();
        // `array_unique()`: the first of each
        let mut unique: Vec<char> = Vec::new();
        for character in alphabet.chars() {
            if !unique.contains(&character) {
                unique.push(character);
            }
        }
        if unique.len() < 16 || unique.contains(&' ') {
            return None;
        }

        let mut seps: Vec<char> = SEPS.chars().filter(|sep| unique.contains(sep)).collect();
        let mut alphabet: Vec<char> = unique
            .into_iter()
            .filter(|character| !seps.contains(character))
            .collect();
        seps = shuffle(&seps, &salt);

        if seps.is_empty() || alphabet.len() as f64 / seps.len() as f64 > SEP_DIV {
            let seps_length = (alphabet.len() as f64 / SEP_DIV).ceil() as usize;
            if seps_length > seps.len() {
                let diff = seps_length - seps.len();
                seps.extend(alphabet.iter().take(diff));
                alphabet = alphabet[diff.min(alphabet.len())..].to_vec();
            }
        }

        alphabet = shuffle(&alphabet, &salt);
        let guard_count = (alphabet.len() as f64 / GUARD_DIV).ceil() as usize;
        // The separators only join several numbers, which this port doesn't encode
        let guards;
        if alphabet.len() < 3 {
            guards = seps[..guard_count.min(seps.len())].to_vec();
        } else {
            guards = alphabet[..guard_count.min(alphabet.len())].to_vec();
            alphabet = alphabet[guard_count.min(alphabet.len())..].to_vec();
        }

        Some(Self {
            salt,
            min_length,
            alphabet,
            guards,
        })
    }

    /// `encode($number)`, for one number.
    pub fn encode(&self, number: u64) -> String {
        let mut alphabet = self.alphabet.clone();
        let numbers_hash = number % 100;
        let lottery = alphabet[(numbers_hash % alphabet.len() as u64) as usize];
        let mut hash = vec![lottery];

        let mut salt: Vec<char> = vec![lottery];
        salt.extend(&self.salt);
        salt.extend(&alphabet);
        salt.truncate(alphabet.len());
        alphabet = shuffle(&alphabet, &salt);
        hash.extend(encode_number(number, &alphabet));

        if hash.len() < self.min_length {
            let index = (numbers_hash + u64::from(hash[0])) % self.guards.len() as u64;
            hash.insert(0, self.guards[index as usize]);
            if hash.len() < self.min_length {
                let index = (numbers_hash + u64::from(hash[2])) % self.guards.len() as u64;
                hash.push(self.guards[index as usize]);
            }
        }

        let half = alphabet.len() / 2;
        while hash.len() < self.min_length {
            alphabet = shuffle(&alphabet, &alphabet.clone());
            let mut padded: Vec<char> = alphabet[half..].to_vec();
            padded.extend(&hash);
            padded.extend(&alphabet[..half]);
            hash = padded;
            let excess = hash.len().saturating_sub(self.min_length);
            if excess > 0 {
                let start = excess / 2;
                hash = hash[start..start + self.min_length].to_vec();
            }
        }
        hash.into_iter().collect()
    }
}

/// `hash()`: the number in the alphabet's base.
fn encode_number(mut number: u64, alphabet: &[char]) -> Vec<char> {
    let base = alphabet.len() as u64;
    let mut digits = Vec::new();
    loop {
        digits.insert(0, alphabet[(number % base) as usize]);
        number /= base;
        if number == 0 {
            break;
        }
    }
    digits
}

/// `shuffle()`: the alphabet reordered by the salt.
fn shuffle(alphabet: &[char], salt: &[char]) -> Vec<char> {
    let mut alphabet = alphabet.to_vec();
    if salt.is_empty() || alphabet.is_empty() {
        return alphabet;
    }
    let (mut v, mut p) = (0usize, 0u64);
    for i in (1..alphabet.len()).rev() {
        v %= salt.len();
        let int = u64::from(salt[v]);
        p += int;
        let j = ((int + v as u64 + p) % i as u64) as usize;
        alphabet.swap(i, j);
        v += 1;
    }
    alphabet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_encodes_as_the_php_library_does() {
        let short_urls = Hashids::new(
            "AshAllenDesign\\ShortURL",
            5,
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
        )
        .unwrap();
        for (number, expected) in [
            (1, "k4x9e"),
            (2, "AVMle"),
            (7, "RVdR4"),
            (42, "mNBK4"),
            (999, "VpBj4"),
            (12345, "4xEnK"),
            (9_876_543_210, "9kpdo9gn"),
        ] {
            assert_eq!(short_urls.encode(number), expected, "{number}");
        }

        let plain = Hashids::new("", 0, "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890").unwrap();
        assert_eq!(plain.encode(123), "Mj3");
    }
}
