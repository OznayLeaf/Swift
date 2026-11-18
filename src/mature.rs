//! The "Block mature content" filter.
//!
//! TMDb publishes no content descriptors: the "for sexual content" half of a
//! certification never leaves the ratings board. What it does publish is
//! keywords, and those are what the switch keys off. A title is blocked when
//! TMDb tags it with a sexual keyword, whatever its age rating — so an R-rated
//! horror film survives the filter and an R-rated erotic thriller does not.
//!
//! Discover filters this server-side with `without_keywords`; search has no
//! such parameter, so it checks the keyword names per result instead.

/// Keyword ids excluded by `without_keywords`. These are the ids TMDb actually
/// applies to erotic titles, verified against the live API.
pub const SEXUAL_KEYWORD_IDS: &[u32] = &[
    459,    // sexual obsession
    549,    // prostitute
    570,    // rape
    739,    // sexual abuse
    1664,   // eroticism
    1817,   // orgy
    3182,   // seduction
    4378,   // striptease
    6593,   // stripper
    7344,   // porn star
    11254,  // loss of virginity
    11275,  // erotic dance
    11534,  // sexual violence
    13059,  // prostitution
    14794,  // lust
    33841,  // incest
    41404,  // sexual desire
    155139, // porn parody
    155301, // rough sex
    155691, // erotic vignettes
    156777, // teenage sexuality
    158713, // bdsm
    159595, // sexual torture
    166136, // virtual sex
    170827, // sex comedy
    178649, // voyeurism
    187522, // porn magazine
    190327, // sexual assault
    195997, // adult filmmaking
    207767, // erotic thriller
    217311, // sex party
    220108, // sexual behavior
    256466, // erotic
    256603, // erotic masseuse
    267122, // sex
    281741, // nudity
    298666, // erotic romance
    302868, // erotic comedy
    337325, // erotic anthology
    352503, // erotic theater
    354470, // sex scene
    385955, // porn
];

/// `without_keywords` wants pipe-separated ids for "exclude any of these".
pub fn without_keywords() -> String {
    SEXUAL_KEYWORD_IDS
        .iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join("|")
}

/// Keyword names that mark on-screen sexual content. Matched word for word, so
/// "bisexuality" is not caught by "sexuality" and "asexual" is not caught by
/// "sexual".
const SEXUAL_WORDS: &[&str] = &[
    "sex",
    "sexual",
    "sexuality",
    "sexy",
    "erotic",
    "erotica",
    "eroticism",
    "nude",
    "nudity",
    "porn",
    "pornographic",
    "pornography",
    "lust",
    "seduction",
    "seductive",
    "striptease",
    "stripper",
    "orgy",
    "bdsm",
    "bondage",
    "incest",
    "rape",
    "prostitution",
    "prostitute",
    "hooker",
    "virginity",
    "voyeur",
    "voyeurism",
    "brothel",
    "masturbation",
    "fetish",
    "lingerie",
    "sexploitation",
    "sadomasochism",
    "nymphomania",
    "swinger",
];

/// True when one keyword name describes sexual content.
pub fn is_sexual(name: &str) -> bool {
    name.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .any(|word| {
            let singular = word.strip_suffix('s').unwrap_or(word);
            SEXUAL_WORDS.contains(&word) || SEXUAL_WORDS.contains(&singular)
        })
}

/// True when any of a title's keyword names describes sexual content.
pub fn describes_sex(names: &[String]) -> bool {
    names.iter().any(|name| is_sexual(name))
}
