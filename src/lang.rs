//! Stable keys map to localized text, with English as the fallback.

use objc2_foundation::NSLocale;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

pub static LANGUAGES: [(&str, &str, &str); 13] = [
    ("en", "English", include_str!("../lang/en.txt")),
    ("de", "Deutsch", include_str!("../lang/de.txt")),
    ("fr", "Français", include_str!("../lang/fr.txt")),
    ("es", "Español", include_str!("../lang/es.txt")),
    ("it", "Italiano", include_str!("../lang/it.txt")),
    ("pt-BR", "Português (Brasil)", include_str!("../lang/pt-BR.txt")),
    ("pt-PT", "Português (Portugal)", include_str!("../lang/pt-PT.txt")),
    ("nl", "Nederlands", include_str!("../lang/nl.txt")),
    ("sv", "Svenska", include_str!("../lang/sv.txt")),
    ("da", "Dansk", include_str!("../lang/da.txt")),
    ("nb", "Norsk", include_str!("../lang/nb.txt")),
    ("fi", "Suomi", include_str!("../lang/fi.txt")),
    ("pl", "Polski", include_str!("../lang/pl.txt")),
];

type Texts = HashMap<&'static str, &'static str>;
static TEXTS: [OnceLock<Texts>; LANGUAGES.len()] = [const { OnceLock::new() }; LANGUAGES.len()];
static CHOSEN: AtomicUsize = AtomicUsize::new(0);

fn parse(file: &'static str) -> Texts {
    file.lines().filter_map(|line| line.split_once(" = ")).filter(|(_, value)| !value.trim().is_empty()).collect()
}

fn texts(at: usize) -> &'static Texts {
    TEXTS[at].get_or_init(|| parse(LANGUAGES[at].2))
}

pub fn find(locale: &str) -> Option<usize> {
    let locale = locale.to_lowercase().replace('_', "-");
    let code = match locale.split('-').next()? {
        "pt" if locale.starts_with("pt-pt") => "pt-PT",
        "pt" => "pt-BR",
        "no" | "nn" => "nb",
        language => language,
    };
    LANGUAGES.iter().position(|(known, ..)| *known == code)
}

pub fn choose(code: &str) {
    let system = || NSLocale::preferredLanguages().to_vec().iter().find_map(|locale| find(&locale.to_string()));
    let language = find(code).or_else(system).unwrap_or(0);
    texts(language);
    CHOSEN.store(language, Ordering::Relaxed);
}

pub fn code() -> &'static str {
    LANGUAGES[CHOSEN.load(Ordering::Relaxed)].0
}

pub fn spoken() -> Vec<String> {
    let mut spoken = vec![code().to_string()];
    let system = NSLocale::preferredLanguages().to_vec().into_iter().map(|locale| locale.to_string());
    for language in system.map(|locale| locale.split(['-', '_']).next().unwrap_or_default().to_string()).chain(["en".to_string()]) {
        if !spoken.iter().any(|known| known.split('-').next() == Some(language.as_str())) {
            spoken.push(language);
        }
    }
    spoken
}

pub fn english(key: &'static str) -> &'static str {
    texts(0).get(key).copied().unwrap_or(key)
}

fn lookup(localized: &Texts, key: &'static str) -> &'static str {
    localized.get(key).copied().unwrap_or_else(|| english(key))
}

pub fn translate(at: usize, key: &'static str) -> &'static str {
    lookup(texts(at), key)
}

pub fn t(key: &'static str) -> &'static str {
    translate(CHOSEN.load(Ordering::Relaxed), key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_in_use() {
        let sources = [include_str!("ui.rs"), include_str!("ui/player.rs"), include_str!("ui/widget.rs"), include_str!("widgets.rs"), include_str!("widgets/weather.rs"), include_str!("settings.rs"), include_str!("index.rs"), include_str!("hotkey.rs"), include_str!("main.rs"), include_str!("access.rs")];
        let en = texts(0);
        for source in sources {
            for prefix in ["t(\"", "english(\"", "translate(at, \""] {
                for (at, _) in source.match_indices(prefix) {
                    if source[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    let key = source[at + prefix.len()..].split('"').next().unwrap();
                    assert!(en.contains_key(key), "en lacks {key}");
                }
            }
        }
        for command in crate::index::COMMANDS {
            assert!(en.contains_key(command.key), "en lacks {}", command.key);
        }
    }

    #[test]
    fn complete() {
        let en = texts(0);
        for key in en.keys() {
            let valid = |part: &str| !part.is_empty() && part.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_');
            assert!(key.contains('.') && key.split('.').all(valid), "invalid key {key}");
        }
        for (at, (code, _, file)) in LANGUAGES.iter().enumerate() {
            let localized = texts(at);
            assert_eq!(localized.len(), file.lines().count(), "{code} has an empty, malformed or duplicate line");
            for (&key, value) in en {
                let translation = localized.get(key).unwrap_or_else(|| panic!("{code} lacks {key}"));
                assert_eq!(translation.matches("{}").count(), value.matches("{}").count(), "{code} placeholders for {key}");
            }
            assert_eq!(localized.len(), en.len(), "{code} has extra keys");
        }
    }

    #[test]
    fn missing_or_empty_values_fall_back_to_english() {
        let partial = parse("settings.tab.general.title = Custom\nsettings.tab.privacy.title = ");
        assert_eq!(lookup(&partial, "settings.tab.general.title"), "Custom");
        for key in ["settings.tab.privacy.title", "settings.tab.search.title"] {
            assert_eq!(lookup(&partial, key), texts(0)[key]);
        }
    }

    #[test]
    fn locales() {
        assert_eq!(find("de-CH"), Some(1));
        assert_eq!(find("pt_PT"), Some(6));
        assert_eq!(find("pt"), Some(5));
        assert_eq!(find("no"), find("nb-NO"));
        assert_eq!(find("ja-JP"), None);
    }
}
