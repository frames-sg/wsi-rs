use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Properties {
    raw: HashMap<String, String>,
}

impl Properties {
    pub fn new() -> Self {
        Self {
            raw: HashMap::new(),
        }
    }

    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.raw.insert(key.into(), value.into());
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.raw.get(key).map(|s| s.as_str())
    }

    pub fn vendor(&self) -> Option<&str> {
        self.get("openslide.vendor")
    }

    pub fn mpp(&self) -> Option<(f64, f64)> {
        let x: f64 = self.get("openslide.mpp-x")?.parse().ok()?;
        let y: f64 = self.get("openslide.mpp-y")?.parse().ok()?;
        (x.is_finite() && x > 0.0 && y.is_finite() && y > 0.0).then_some((x, y))
    }

    pub fn objective_power(&self) -> Option<f64> {
        self.get("openslide.objective-power")?
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value > 0.0)
    }

    pub fn background_color(&self) -> [u8; 3] {
        self.get("openslide.background-color")
            .and_then(|s| parse_rgb_hex(s.trim_start_matches('#')))
            .unwrap_or([255, 255, 255])
    }

    pub fn quickhash1(&self) -> Option<&str> {
        self.get("openslide.quickhash-1")
    }

    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.raw.keys().map(|s| s.as_str()).collect();
        names.sort();
        names
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.raw.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.raw.len()
    }

    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }
}

/// Parses `RRGGBB`, six hex digits with no prefix, as a color. Any other
/// text, including text that is not ASCII, is `None`.
pub(crate) fn parse_rgb_hex(hex: &str) -> Option<[u8; 3]> {
    if hex.len() != 6 {
        return None;
    }
    let channel = |start: usize| u8::from_str_radix(hex.get(start..start + 2)?, 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

#[cfg(test)]
mod tests;
