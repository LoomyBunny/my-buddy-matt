//! Deterministic SVG placeholders for Artists and Albums.
//!
//! When no downloaded image is available (Phase 2), a placeholder is computed
//! purely from the name: a hash determines the color and shape, and initials
//! are extracted from the name. The same name always produces the same
//! placeholder. Nothing is stored — zero schema changes.
//!
//! Play buttons carry this server-rendered SVG to the persistent player, so
//! Rust remains the single implementation and Unicode behavior cannot drift
//! between server and browser.

/// The geometric shape of the placeholder background.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Shape {
    Circle,
    Square,
    Triangle,
}

impl Shape {
    fn from_hash(hash: u32) -> Self {
        match hash % 3 {
            0 => Self::Circle,
            1 => Self::Square,
            _ => Self::Triangle,
        }
    }
}

/// A computed placeholder for a named entity (Artist or Album).
#[derive(Clone, Debug)]
pub struct Placeholder {
    pub initials: String,
    pub color: String,
    pub shape: Shape,
    pub text_color: String,
}

impl Placeholder {
    /// Compute a deterministic placeholder from a name.
    ///
    /// The same name (case-insensitive) always yields the same color, shape,
    /// and initials.
    pub fn from_name(name: &str) -> Self {
        let hash = name_hash(name);
        let initials = extract_initials(name);
        let shape = Shape::from_hash(hash);

        // Map the hash to an HSL hue. Capping lightness at 30% keeps white
        // initials above a 4.5:1 contrast ratio, including yellow backgrounds.
        let hue = (hash >> 8) % 360;
        let sat = 55 + ((hash >> 16) % 20); // 55-74%
        let light = 24 + ((hash >> 24) % 7); // 24-30%
        let color = format!("hsl({hue}, {sat}%, {light}%)");

        Self {
            initials,
            color,
            shape,
            text_color: "#ffffff".to_string(),
        }
    }

    /// Render an inline SVG string. Uses a 100x100 viewBox so CSS controls
    /// the rendered size. Safe to embed via Askama's `|safe` filter because
    /// all dynamic text is XML-escaped and all other values are computed.
    pub fn svg(&self) -> String {
        let shape_svg = match self.shape {
            Shape::Circle => {
                format!(r#"<circle cx="50" cy="50" r="50" fill="{}"/>"#, self.color)
            }
            Shape::Square => {
                format!(
                    r#"<rect x="0" y="0" width="100" height="100" rx="12" fill="{}"/>"#,
                    self.color
                )
            }
            Shape::Triangle => {
                format!(
                    r#"<polygon points="50,0 100,100 0,100" fill="{}"/>"#,
                    self.color
                )
            }
        };

        // A triangle pointing up has its visual center below its geometric
        // center, so move its initials down and slightly reduce their size.
        let (text_y, font_size) = match self.shape {
            Shape::Triangle => (72, 30),
            _ => (50, 36),
        };
        let initials = escape_xml(&self.initials);

        // Every placement has an adjacent visible name, so the generated
        // artwork is decorative and should not duplicate screen-reader text.
        format!(
            r##"<svg viewBox="0 0 100 100" width="100%" height="100%" aria-hidden="true" focusable="false">{shape_svg}<text x="50" y="{text_y}" text-anchor="middle" dominant-baseline="central" font-family="system-ui, sans-serif" font-size="{font_size}" font-weight="600" fill="{}" stroke="#111318" stroke-width="1" paint-order="stroke">{initials}</text></svg>"##,
            self.text_color,
        )
    }
}

/// FNV-1a over the UTF-8 bytes of the trimmed, lowercased name.
///
/// This is deliberately small and deterministic; it is not intended to be a
/// security boundary.
fn name_hash(name: &str) -> u32 {
    let normalized = name.trim().to_lowercase();
    let mut hash = 2_166_136_261u32;
    for byte in normalized.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    hash
}

/// Extract up to 2 initials from a name.
///
/// - "Pink Floyd" → "PF"
/// - "Cher" → "CH"
/// - "The Beatles" → "TB" (first two words)
/// - "" → "?"
fn extract_initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split_whitespace()
        .filter(|word| !word.is_empty())
        .collect();

    if words.is_empty() {
        return "?".to_string();
    }

    if words.len() == 1 {
        // Single word: take first two chars if available, else first char.
        let chars: Vec<char> = words[0].chars().collect();
        if chars.len() >= 2 {
            chars[..2].iter().collect::<String>().to_uppercase()
        } else {
            chars[0].to_uppercase().to_string()
        }
    } else {
        // Multiple words: first char of first two words.
        let first = words[0].chars().next().unwrap_or('?');
        let second = words[1].chars().next().unwrap_or('?');
        format!("{first}{second}").to_uppercase()
    }
}

/// Minimal XML escaping for text embedded in SVG.
fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::{Placeholder, Shape, extract_initials, name_hash};

    #[test]
    fn initials_single_word() {
        assert_eq!(extract_initials("Cher"), "CH");
        assert_eq!(extract_initials("A"), "A");
        assert_eq!(extract_initials("BJÖRK"), "BJ");
        assert_eq!(extract_initials("Éclair"), "ÉC");
        assert_eq!(extract_initials("🎵"), "🎵");
    }

    #[test]
    fn initials_multiple_words() {
        assert_eq!(extract_initials("Pink Floyd"), "PF");
        assert_eq!(extract_initials("The Beatles"), "TB");
        assert_eq!(extract_initials("A B C"), "AB");
    }

    #[test]
    fn initials_empty() {
        assert_eq!(extract_initials(""), "?");
        assert_eq!(extract_initials("   "), "?");
    }

    #[test]
    fn hash_is_fnv1a() {
        assert_eq!(name_hash(""), 2_166_136_261);
        assert_eq!(name_hash("a"), 3_826_002_220);
        assert_eq!(name_hash(" A "), name_hash("a"));
    }

    #[test]
    fn deterministic_same_name() {
        let a = Placeholder::from_name("Pink Floyd");
        let b = Placeholder::from_name("Pink Floyd");
        assert_eq!(a.color, b.color);
        assert_eq!(a.shape, b.shape);
        assert_eq!(a.initials, b.initials);
        assert_eq!(a.svg(), b.svg());
    }

    #[test]
    fn deterministic_case_insensitive() {
        let a = Placeholder::from_name("Pink Floyd");
        let b = Placeholder::from_name("pink floyd");
        let c = Placeholder::from_name("PINK FLOYD");
        assert_eq!(a.color, b.color);
        assert_eq!(a.color, c.color);
        assert_eq!(a.shape, b.shape);
        assert_eq!(
            Placeholder::from_name("BJÖRK").svg(),
            Placeholder::from_name("björk").svg()
        );
    }

    #[test]
    fn different_names_differ() {
        let a = Placeholder::from_name("Alice");
        let b = Placeholder::from_name("Bob");
        assert_ne!(a.svg(), b.svg());
    }

    #[test]
    fn shape_distribution() {
        let shapes: std::collections::HashSet<Shape> = [
            "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q",
            "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
        ]
        .iter()
        .map(|name| Placeholder::from_name(name).shape)
        .collect();
        assert!(shapes.contains(&Shape::Circle));
        assert!(shapes.contains(&Shape::Square));
        assert!(shapes.contains(&Shape::Triangle));
    }

    #[test]
    fn svg_is_valid_structure() {
        let placeholder = Placeholder::from_name("Test Artist");
        let svg = placeholder.svg();
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("viewBox=\"0 0 100 100\""));
        assert!(svg.contains("</svg>"));
        assert!(svg.contains("TA"));
        assert!(svg.contains("aria-hidden=\"true\""));
        assert!(!svg.contains("role=\"img\""));
    }

    #[test]
    fn svg_escapes_special_chars() {
        let placeholder = Placeholder::from_name("<&");
        let svg = placeholder.svg();
        assert!(!svg.contains("<&"));
        assert!(svg.contains(">&lt;&amp;</text>"));
    }
}
