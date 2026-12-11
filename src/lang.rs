//! Translation keys double as the English fallback.

use objc2_foundation::NSLocale;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

pub static LANGUAGES: [(&str, &str, &str); 13] = [
    ("en", "English", ""),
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
    file.lines().filter_map(|line| line.split_once(" = ")).collect()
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
    TEXTS[language].get_or_init(|| parse(LANGUAGES[language].2));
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

pub fn translate(at: usize, english: &'static str) -> &'static str {
    let texts = TEXTS[at].get_or_init(|| parse(LANGUAGES[at].2));
    texts.get(english).copied().unwrap_or(english)
}

pub fn t(english: &'static str) -> &'static str {
    translate(CHOSEN.load(Ordering::Relaxed), english)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete() {
        let sources = [include_str!("ui.rs"), include_str!("settings.rs"), include_str!("index.rs"), include_str!("hotkey.rs"), include_str!("main.rs"), include_str!("access.rs")];
        let calls = |source: &'static str| {
            let own = move |(at, _): &(usize, &str)| !source[..*at].ends_with(|before: char| before.is_alphanumeric() || before == '_');
            source.match_indices("t(\"").filter(own).filter_map(move |(at, _)| source[at + 3..].split('"').next())
        };
        let used: Vec<&str> = sources.into_iter().flat_map(calls).chain(crate::index::COMMANDS.iter().map(|command| command.name)).collect();
        assert!(used.len() > 30);
        for (code, _, file) in &LANGUAGES[1..] {
            let texts = parse(file);
            for text in &used {
                assert!(texts.get(text).is_some_and(|translation| !translation.is_empty()), "{code} lacks \"{text}\"");
            }
            assert_eq!(texts.len(), file.lines().count(), "{code} has a malformed or duplicate line");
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
