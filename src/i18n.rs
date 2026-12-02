// App message catalogs and locale-scoped display text.

use enzui_core::localization::{
    self, Arguments, Catalog, CatalogBuilder, Locale, Localizer, Value,
};
use std::sync::{LazyLock, OnceLock};

static STATIC_MESSAGES: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../assets/locales/static-messages.json"))
        .expect("embedded source-label index must be valid")
});

pub(crate) const ENGLISH: &str = include_str!("../assets/locales/en-US.ftl");

/// Bundled catalogs by language tag; English comes first and holds every message.
const CATALOGS: [(&str, &str); 12] = [
    ("en-US", ENGLISH),
    ("en-GB", include_str!("../assets/locales/en-GB.ftl")),
    ("ar", include_str!("../assets/locales/ar.ftl")),
    ("de", include_str!("../assets/locales/de.ftl")),
    ("es", include_str!("../assets/locales/es.ftl")),
    ("fr", include_str!("../assets/locales/fr.ftl")),
    ("hu", include_str!("../assets/locales/hu.ftl")),
    ("it", include_str!("../assets/locales/it.ftl")),
    ("nl", include_str!("../assets/locales/nl.ftl")),
    ("pl", include_str!("../assets/locales/pl.ftl")),
    ("pt-BR", include_str!("../assets/locales/pt-BR.ftl")),
    ("sv", include_str!("../assets/locales/sv.ftl")),
];

/// Label caches: each bundled catalog, then the pseudo-locale.
const LABEL_TAGS: [&str; CATALOGS.len() + 1] = {
    let mut tags = ["en-XA"; CATALOGS.len() + 1];
    let mut index = 0;
    while index < CATALOGS.len() {
        tags[index] = CATALOGS[index].0;
        index += 1;
    }
    tags
};

/// The label cache serving the current language: its exact tag, else its language, else English.
fn label_tag() -> &'static str {
    let locale = localizer().locale().to_string();
    let locale = locale.split("-u-").next().unwrap_or_default();
    let language = locale.split('-').next().unwrap_or_default();
    LABEL_TAGS
        .iter()
        .find(|tag| tag.eq_ignore_ascii_case(locale))
        .or_else(|| {
            LABEL_TAGS
                .iter()
                .find(|tag| **tag != "en-XA" && tag.split('-').next() == Some(language))
        })
        .copied()
        .unwrap_or("en-US")
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let mut builder = CatalogBuilder::new();
    for (locale, resource) in CATALOGS {
        builder
            .add_resource(locale, resource)
            .expect("embedded Files catalogs must be valid Fluent");
    }
    builder.build()
});

pub(crate) fn app_localizer() -> Localizer {
    Localizer::new(
        CATALOG.clone(),
        localization::preferred_locales(),
        Locale::default(),
    )
}

static TEXT: [OnceLock<Vec<String>>; LABEL_TAGS.len()] =
    [const { OnceLock::new() }; LABEL_TAGS.len()];

pub(crate) fn localizer() -> Localizer {
    localization::scoped().unwrap_or_else(app_localizer)
}

pub(crate) fn for_locale(locale: Locale) -> Localizer {
    Localizer::new(CATALOG.clone(), vec![locale], Locale::default())
}

// Fixed catalogs bound the cache; borrowed labels never refer to a temporary translation.
pub(crate) fn tr(source: &'static str) -> &'static str {
    let Ok(index) =
        STATIC_MESSAGES.binary_search_by(|(candidate, _)| candidate.as_str().cmp(source))
    else {
        return source;
    };
    let tag = label_tag();
    let cache = &TEXT[LABEL_TAGS
        .iter()
        .position(|candidate| *candidate == tag)
        .expect("a label tag")];
    &cache.get_or_init(|| {
        let localizer = for_locale(tag.parse().expect("fixed locale tag"));
        STATIC_MESSAGES
            .iter()
            .map(|(_, id)| localizer.text(id))
            .collect()
    })[index]
}

pub(crate) fn text(source: &str) -> String {
    STATIC_MESSAGES
        .binary_search_by(|(candidate, _)| candidate.as_str().cmp(source))
        .map_or_else(
            |_| source.to_owned(),
            |index| localizer().text(&STATIC_MESSAGES[index].1),
        )
}

pub(crate) fn format(id: &str, values: &[(&str, String)]) -> String {
    let mut arguments = Arguments::new();
    for (name, value) in values {
        static NUMERIC: LazyLock<std::collections::BTreeMap<String, Vec<String>>> =
            LazyLock::new(|| {
                serde_json::from_str(include_str!("../assets/locales/numeric-arguments.json"))
                    .expect("embedded numeric arguments")
            });
        let numeric = NUMERIC
            .get(id)
            .is_some_and(|names| names.iter().any(|numeric| numeric == name));
        if let Some(number) = numeric.then(|| value.parse::<u64>().ok()).flatten() {
            arguments.set(*name, Value::from(number));
        } else {
            arguments.set(*name, value.as_str());
        }
    }
    localizer().text_with(id, &arguments)
}

pub(crate) fn count(id: &str, value: u64) -> String {
    let mut arguments = Arguments::new();
    arguments.set("count", Value::from(value));
    localizer().text_with(id, &arguments)
}

pub(crate) fn rtl() -> bool {
    localizer().locale().direction() == enzui_core::placement::Direction::RightToLeft
}

pub(crate) fn radio_labels(group: &'static str) -> &'static [&'static str] {
    static LABELS: LazyLock<std::collections::BTreeMap<(&str, &str), Vec<&'static str>>> =
        LazyLock::new(|| {
            let mut labels = std::collections::BTreeMap::new();
            for tag in LABEL_TAGS {
                for_locale(tag.parse().expect("fixed locale tag")).scope(|| {
                    labels.insert(
                        (tag, "rename"),
                        crate::bulk_rename::BULK_RENAME_MODE_LABELS.map(tr).to_vec(),
                    );
                    labels.insert(
                        (tag, "share-timing"),
                        crate::mount_service::ConnectionTiming::OPTIONS
                            .map(|timing| tr(timing.label()))
                            .to_vec(),
                    );
                    labels.insert(
                        (tag, "behavior"),
                        crate::open_with::OPEN_BEHAVIOR_LABELS.map(tr).to_vec(),
                    );
                    labels.insert(
                        (tag, "type"),
                        crate::dialog::FILTER_TYPES
                            .map(super::model::SearchFilterType::label)
                            .to_vec(),
                    );
                    labels.insert(
                        (tag, "date"),
                        crate::dialog::FILTER_DATES
                            .map(super::model::SearchFilterDate::label)
                            .to_vec(),
                    );
                });
            }
            labels
        });
    LABELS
        .get(&(label_tag(), group))
        .expect("known radio group")
}

#[cfg(test)]
pub(crate) fn unisolated(text: &str) -> String {
    text.chars()
        .filter(|character| !matches!(character, '\u{2068}' | '\u{2069}'))
        .collect()
}

#[cfg(test)]
#[test]
fn image_text_messages_are_registered_in_every_locale() {
    for source in [
        "Copy text from image",
        "Image text copied",
        "No text found in the image",
        "Install text recognition in Settings to copy image text",
        "Text recognition is disabled in Settings",
        "Text recognition access was denied",
        "Local AI is busy. Try again in a moment.",
        "The AI permission prompt could not open",
        "Could not read text from the image",
    ] {
        let index = STATIC_MESSAGES
            .binary_search_by(|(candidate, _)| candidate.as_str().cmp(source))
            .expect(source);
        let id = &STATIC_MESSAGES[index].1;
        let definition = format!("{id} =");
        for (locale, resource) in CATALOGS {
            assert!(
                resource.lines().any(|line| line.starts_with(&definition)),
                "{locale} is missing {id}"
            );
        }
    }
    for_locale("de".parse().expect("locale")).scope(|| {
        assert_eq!(tr("Copy text from image"), "Text aus Bild kopieren");
    });
}
