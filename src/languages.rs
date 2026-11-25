//! Language names and codes, in one place.
//!
//! The Settings pickers, the player's Audio menu and its Subtitles menu all deal
//! with languages, and they have to agree: a code the picker saves must be the
//! code the player searches a stream for. Providers are loose about this — some
//! send `LANGUAGE="ita"`, some send `en`, and the engine's subtitle list often
//! carries only a display label ("English") — so every spelling is normalised
//! here to the two-letter ISO 639-1 code before anything compares it.

/// Languages offered in Settings, with the codes streams use in their track
/// metadata. English and Italian lead because every source this app resolves
/// carries Italian audio first and English is the preferred default; the rest
/// follow in English-name order.
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("it", "Italian"),
    ("af", "Afrikaans"),
    ("sq", "Albanian"),
    ("ar", "Arabic"),
    ("hy", "Armenian"),
    ("az", "Azerbaijani"),
    ("eu", "Basque"),
    ("be", "Belarusian"),
    ("bn", "Bengali"),
    ("bs", "Bosnian"),
    ("bg", "Bulgarian"),
    ("my", "Burmese"),
    ("ca", "Catalan"),
    ("zh", "Chinese"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("nl", "Dutch"),
    ("et", "Estonian"),
    ("fil", "Filipino"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("gl", "Galician"),
    ("ka", "Georgian"),
    ("de", "German"),
    ("el", "Greek"),
    ("gu", "Gujarati"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hu", "Hungarian"),
    ("is", "Icelandic"),
    ("id", "Indonesian"),
    ("ga", "Irish"),
    ("ja", "Japanese"),
    ("kn", "Kannada"),
    ("kk", "Kazakh"),
    ("km", "Khmer"),
    ("ko", "Korean"),
    ("ky", "Kyrgyz"),
    ("lo", "Lao"),
    ("lv", "Latvian"),
    ("lt", "Lithuanian"),
    ("mk", "Macedonian"),
    ("ms", "Malay"),
    ("ml", "Malayalam"),
    ("mr", "Marathi"),
    ("mn", "Mongolian"),
    ("ne", "Nepali"),
    ("no", "Norwegian"),
    ("fa", "Persian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("pa", "Punjabi"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sr", "Serbian"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("es", "Spanish"),
    ("sw", "Swahili"),
    ("sv", "Swedish"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("uz", "Uzbek"),
    ("vi", "Vietnamese"),
    ("cy", "Welsh"),
    ("zu", "Zulu"),
];

/// Three-letter ISO 639-2 codes map to the two-letter code the rest of the app
/// uses, so `"ita"`, `"ita-IT"` and `"it"` are one language. Unknown codes are
/// kept (lowercased) rather than dropped: a stream may use a code the list has
/// never heard of, and the menu must still offer it.
pub fn normalize(code: &str) -> Option<String> {
    let code = code
        .trim()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if code.is_empty() {
        return None;
    }
    Some(
        match code.as_str() {
            "afr" => "af",
            "sqi" | "alb" => "sq",
            "ara" => "ar",
            "hye" | "arm" => "hy",
            "aze" => "az",
            "eus" | "baq" => "eu",
            "bel" => "be",
            "ben" => "bn",
            "bos" => "bs",
            "bul" => "bg",
            "mya" | "bur" => "my",
            "cat" => "ca",
            "zho" | "chi" => "zh",
            "hrv" => "hr",
            "ces" | "cze" => "cs",
            "dan" => "da",
            "nld" | "dut" => "nl",
            "est" => "et",
            "fil" | "tgl" => "fil",
            "fin" => "fi",
            "fra" | "fre" => "fr",
            "glg" => "gl",
            "kat" | "geo" => "ka",
            "deu" | "ger" => "de",
            "ell" | "gre" => "el",
            "guj" => "gu",
            "heb" => "he",
            "hin" => "hi",
            "hun" => "hu",
            "isl" | "ice" => "is",
            "ind" => "id",
            "gle" | "iri" => "ga",
            "jpn" => "ja",
            "kan" => "kn",
            "kaz" => "kk",
            "khm" => "km",
            "kor" => "ko",
            "kir" => "ky",
            "lao" => "lo",
            "lav" => "lv",
            "lit" => "lt",
            "mkd" | "mac" => "mk",
            "msa" | "may" => "ms",
            "mal" => "ml",
            "mar" => "mr",
            "mon" => "mn",
            "nep" => "ne",
            "nor" => "no",
            "fas" | "per" => "fa",
            "pol" => "pl",
            "por" => "pt",
            "pan" => "pa",
            "ron" | "rum" => "ro",
            "rus" => "ru",
            "srp" => "sr",
            "slk" | "slo" => "sk",
            "slv" => "sl",
            "spa" => "es",
            "swa" => "sw",
            "swe" => "sv",
            "tam" => "ta",
            "tel" => "te",
            "tha" => "th",
            "tur" => "tr",
            "ukr" => "uk",
            "urd" => "ur",
            "uzb" => "uz",
            "vie" => "vi",
            "cym" | "wel" => "cy",
            "zul" => "zu",
            "eng" => "en",
            "ita" => "it",
            other => other,
        }
        .to_string(),
    )
}

/// A label without the qualifier providers hang off it: `"Italian [Forced]"`
/// and `"English (SDH)"` become `"Italian"` and `"English"`. The qualifier
/// names a flavour of the same language, and two tracks in one language cannot
/// be chosen between by language anyway, so it must not create a second entry.
pub fn strip_qualifier(label: &str) -> &str {
    let label = label.trim();
    let cut = label
        .rfind(|c| c == '[' || c == '(')
        .filter(|&at| label[at..].ends_with(|c| c == ']' || c == ')'))
        .unwrap_or(label.len());
    label[..cut].trim_end()
}

/// The code behind a display label, e.g. `"Greek"` → `"el"`. Providers that
/// send no language at all still send a label, and without this every one of
/// their subtitles would look like the same unknown language.
pub fn code_for_name(label: &str) -> Option<&'static str> {
    let label = strip_qualifier(label).to_ascii_lowercase();
    Some(match label.as_str() {
        "english" => "en",
        "italian" | "italiano" => "it",
        "afrikaans" => "af",
        "albanian" | "shqip" => "sq",
        "arabic" => "ar",
        "armenian" => "hy",
        "azerbaijani" | "azerbaijani (latin)" => "az",
        "basque" | "euskara" => "eu",
        "belarusian" => "be",
        "bengali" | "bangla" => "bn",
        "bosnian" => "bs",
        "bulgarian" => "bg",
        "burmese" => "my",
        "catalan" | "catala" | "català" => "ca",
        "chinese" | "mandarin" | "cantonese" => "zh",
        "croatian" => "hr",
        "czech" => "cs",
        "danish" => "da",
        "dutch" | "flemish" => "nl",
        "estonian" => "et",
        "filipino" | "tagalog" => "fil",
        "finnish" => "fi",
        "french" | "francais" | "français" => "fr",
        "galician" | "galego" => "gl",
        "georgian" => "ka",
        "german" | "deutsch" => "de",
        "greek" => "el",
        "gujarati" => "gu",
        "hebrew" => "he",
        "hindi" => "hi",
        "hungarian" | "magyar" => "hu",
        "icelandic" => "is",
        "indonesian" | "bahasa indonesia" => "id",
        "irish" | "gaeilge" => "ga",
        "japanese" => "ja",
        "kannada" => "kn",
        "kazakh" => "kk",
        "khmer" | "cambodian" => "km",
        "korean" => "ko",
        "kyrgyz" => "ky",
        "lao" | "laotian" => "lo",
        "latvian" => "lv",
        "lithuanian" => "lt",
        "macedonian" => "mk",
        "malay" | "bahasa melayu" => "ms",
        "malayalam" => "ml",
        "marathi" => "mr",
        "mongolian" => "mn",
        "nepali" | "nepalese" => "ne",
        "norwegian" | "norsk" => "no",
        "persian" | "farsi" => "fa",
        "polish" | "polski" => "pl",
        "portuguese" | "portugues" | "português" => "pt",
        "punjabi" | "panjabi" => "pa",
        "romanian" => "ro",
        "russian" | "russkiy" => "ru",
        "serbian" => "sr",
        "slovak" => "sk",
        "slovenian" | "slovene" => "sl",
        "spanish" | "espanol" | "español" | "castellano" => "es",
        "swahili" | "kiswahili" => "sw",
        "swedish" | "svenska" => "sv",
        "tamil" => "ta",
        "telugu" => "te",
        "thai" => "th",
        "turkish" | "turkce" | "türkçe" => "tr",
        "ukrainian" => "uk",
        "urdu" => "ur",
        "uzbek" => "uz",
        "vietnamese" => "vi",
        "welsh" | "cymraeg" => "cy",
        "zulu" | "isizulu" => "zu",
        _ => return None,
    })
}

/// What the Audio menu shows: the first three letters of the language name,
/// capitalised (`"en"` → `"Eng"`, `"hi"` → `"Hin"`). The menu sits in a small
/// pill on the player, so a word beats a sentence.
pub fn short_name(code: &str) -> String {
    let name = display_name(code);
    let mut out: String = name.chars().take(3).collect();
    if let Some(first) = out.chars().next() {
        let upper: String = first.to_uppercase().collect();
        out.replace_range(0..first.len_utf8(), &upper);
    }
    out
}

/// What a menu shows for a code: `"en"` → `"English"`, an unknown code →
/// uppercase, and `"und"` → the caller's own word for an unlabelled track.
pub fn display_name(code: &str) -> String {
    let code = normalize(code).unwrap_or_default();
    LANGUAGES
        .iter()
        .find(|(known, _)| *known == code)
        .map(|(_, name)| (*name).to_string())
        .unwrap_or_else(|| code.to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_letter_and_regional_codes_normalise_to_one_language() {
        assert_eq!(normalize("ita").as_deref(), Some("it"));
        assert_eq!(normalize("eng").as_deref(), Some("en"));
        assert_eq!(normalize("pt-BR").as_deref(), Some("pt"));
        assert_eq!(normalize("  DE  ").as_deref(), Some("de"));
        assert_eq!(normalize("sqi").as_deref(), Some("sq"));
        assert_eq!(normalize("zho").as_deref(), Some("zh"));
        assert_eq!(normalize("").as_deref(), None);
    }

    #[test]
    fn a_display_label_gives_the_code_the_streams_use() {
        assert_eq!(code_for_name("English"), Some("en"));
        assert_eq!(code_for_name(" Greek "), Some("el"));
        assert_eq!(code_for_name("Ukrainian"), Some("uk"));
        assert_eq!(code_for_name("Klingon"), None);
    }

    #[test]
    fn a_qualified_label_is_the_same_language() {
        assert_eq!(code_for_name("Italian [Forced]"), Some("it"));
        assert_eq!(code_for_name("English (SDH)"), Some("en"));
        assert_eq!(strip_qualifier("Italian [Forced]"), "Italian");
        assert_eq!(strip_qualifier("English (SDH)"), "English");
        // A label that is only a qualifier names no language at all.
        assert_eq!(strip_qualifier("English [dub]"), "English");
        assert_eq!(strip_qualifier("[Forced]"), "");
        assert_eq!(strip_qualifier("Plain"), "Plain");
    }

    #[test]
    fn every_offered_language_has_a_round_trip() {
        for (code, name) in LANGUAGES {
            assert_eq!(&display_name(code), name);
            assert_eq!(
                code_for_name(name),
                Some(*code),
                "{name} must map back to {code}"
            );
        }
    }

    #[test]
    fn audio_menu_names_are_short_and_capitalised() {
        assert_eq!(short_name("en"), "Eng");
        assert_eq!(short_name("hi"), "Hin");
        assert_eq!(short_name("ita"), "Ita");
        assert_eq!(short_name("es"), "Spa");
        assert_eq!(short_name("zh"), "Chi");
        assert_eq!(short_name("xx"), "XX");
    }

    #[test]
    fn offered_codes_are_unique() {
        let mut codes: Vec<&str> = LANGUAGES.iter().map(|(code, _)| *code).collect();
        codes.sort_unstable();
        let count = codes.len();
        codes.dedup();
        assert_eq!(codes.len(), count);
    }
}
