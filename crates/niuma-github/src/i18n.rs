//! The views' strings, from Tern's catalogs: English and Simplified Chinese.

stencil_i18n::catalog! {
    domain: "niuma-github",
    files: [
        "locales/github.toml",
        "locales/github_list.toml",
        "locales/github_pull.toml",
        "locales/github_run.toml",
        "locales/github_tabs.toml",
        "locales/shared.toml",
    ],
}

#[cfg(test)]
mod tests {
    use stencil_i18n::{Locale, with_locale};

    use super::CATALOG;

    #[test]
    fn catalog_validates() {
        assert!(CATALOG.validate().is_ok(), "{:?}", CATALOG.validate());
    }

    #[test]
    fn chinese_is_translated() {
        with_locale(Locale::parse("zh-Hans").expect("a locale"), || {
            assert_eq!(stencil_i18n::tr!("github.state.open"), "打开");
        });
    }
}
