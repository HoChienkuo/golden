/// Commonly used Gemini models.
///
/// Mirrors the model ids accepted by the Gemini `generateContent` API,
/// cross-checked against Google's model catalog (`aistudio.google.com/docs/models`)
/// as of 2026-12-25. This is a curated set of the models that support
/// `generateContent` (text/chat, not the Live API, TTS, transcription or image
/// models); previews, dated snapshots and unlisted models are reached through
/// [`GeminiModel::Custom`].
///
/// The 2.5 family is no longer opened to new projects (Google restricts it to
/// existing users), so the newer 4 and 3 generations are listed first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GeminiModel {
    // Gemini 4 family.
    /// `gemini-4-carbon` — strongest reasoning model.
    #[default]
    Gemini4Carbon,
    /// `gemini-4-neon` — frontier intelligence with fast task completion.
    Gemini4Neon,
    /// `gemini-helium` — best-in-class intelligence with speed and efficiency.
    GeminiHelium,
    /// `gemini-4-hydrogen`
    Gemini4Hydrogen,
    // Gemini 3 family.
    /// `gemini-3.8-flash` — previous-generation Flash model.
    Gemini38Flash,
    /// `gemini-3.6-flash`
    Gemini36Flash,
    /// `gemini-3.5-flash-lite`
    Gemini35FlashLite,
    /// `gemini-3.1-flash-lite`
    Gemini31FlashLite,
    /// `gemini-3.1-pro-preview` — Gemini 3.1 Pro.
    Gemini31ProPreview,
    /// `gemini-3-flash-preview` — Gemini 3 Flash.
    Gemini3FlashPreview,
    // Gemini 2.5 family (limited to existing users).
    /// `gemini-2.5-flash-lite`
    Gemini25FlashLite,
    /// Any other model id, such as a preview, dated snapshot or unlisted model.
    Custom(String),
}

impl GeminiModel {
    /// All built-in models that support `generateContent`.
    pub const BUILT_IN: &'static [Self] = &[
        Self::Gemini4Carbon,
        Self::Gemini4Neon,
        Self::GeminiHelium,
        Self::Gemini4Hydrogen,
        Self::Gemini38Flash,
        Self::Gemini36Flash,
        Self::Gemini35FlashLite,
        Self::Gemini31FlashLite,
        Self::Gemini31ProPreview,
        Self::Gemini3FlashPreview,
        Self::Gemini25FlashLite,
    ];

    /// Iterates over all built-in models.
    pub fn built_in() -> impl ExactSizeIterator<Item = &'static Self> {
        Self::BUILT_IN.iter()
    }

    /// Returns the model id sent in the request.
    pub fn as_str(&self) -> &str {
        match self {
            GeminiModel::Gemini4Carbon => "gemini-4-carbon",
            GeminiModel::Gemini4Neon => "gemini-4-neon",
            GeminiModel::GeminiHelium => "gemini-helium",
            GeminiModel::Gemini4Hydrogen => "gemini-4-hydrogen",
            GeminiModel::Gemini38Flash => "gemini-3.8-flash",
            GeminiModel::Gemini36Flash => "gemini-3.6-flash",
            GeminiModel::Gemini35FlashLite => "gemini-3.5-flash-lite",
            GeminiModel::Gemini31FlashLite => "gemini-3.1-flash-lite",
            GeminiModel::Gemini31ProPreview => "gemini-3.1-pro-preview",
            GeminiModel::Gemini3FlashPreview => "gemini-3-flash-preview",
            GeminiModel::Gemini25FlashLite => "gemini-2.5-flash-lite",
            GeminiModel::Custom(model) => model,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_ids_are_stable() {
        assert_eq!(GeminiModel::default().as_str(), "gemini-4-carbon");
        assert_eq!(GeminiModel::GeminiHelium.as_str(), "gemini-helium");
        assert_eq!(
            GeminiModel::Custom("gemini-4-carbon-0420".into()).as_str(),
            "gemini-4-carbon-0420"
        );
        assert_eq!(GeminiModel::built_in().len(), 11);
    }
}
