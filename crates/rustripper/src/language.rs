//! The languages of the window.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Words {
    #[default]
    English,
    Vietnamese,
}

impl Words {
    /// Chooses between a text in English and the same in Vietnamese.
    pub fn pick<T>(self, english: T, vietnamese: T) -> T {
        match self {
            Self::English => english,
            Self::Vietnamese => vietnamese,
        }
    }

    pub fn code(self) -> &'static str {
        self.pick("en", "vi")
    }

    pub fn from_code(code: &str) -> Self {
        if code.starts_with("vi") { Self::Vietnamese } else { Self::English }
    }
}

/// A number with spaces between thousands.
pub fn number(value: usize) -> String {
    let digits = value.to_string();
    let mut result = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            result.push(' ');
        }
        result.push(digit);
    }
    result
}

pub fn size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

pub fn duration(seconds: f32) -> String {
    let seconds = seconds.max(0.0);
    format!("{}:{:04.1}", (seconds / 60.0) as u32, seconds % 60.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_readable() {
        assert_eq!(number(1234567), "1 234 567");
        assert_eq!(number(12), "12");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(duration(75.25), "1:15.2");
    }
}
