/// Ascension modifiers layered on top of base game rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AscensionConfig {
    pub level: u8,
}

impl AscensionConfig {
    pub const MAX_LEVEL: u8 = 20;

    #[must_use]
    pub fn new(level: u8) -> Self {
        Self {
            level: level.min(Self::MAX_LEVEL),
        }
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[must_use]
    pub fn elite_rooms_enabled(self) -> bool {
        self.level >= 1
    }

    #[must_use]
    pub fn ascenders_bane_in_deck(self) -> bool {
        self.level >= 10
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    #[must_use]
    pub fn double_boss(self) -> bool {
        self.level >= 20
    }
}
