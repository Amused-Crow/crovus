//! Eigenaar: BE1 (code). De vertaalbestanden app/i18n/<lang>.toml zijn van FE2.
//! TOML met secties wordt platgeslagen tot "sectie.sleutel". Nieuwe taal = nieuw bestand, geen code.
//! Argumenten: "{name}" in de tekst. Meervoud: sub-sleutels `one`/`other`, gekozen via argument `n`.
use rust_embed::RustEmbed;
use std::collections::BTreeMap;

#[derive(RustEmbed)]
#[folder = "i18n/"]
struct Files;

pub const DEFAULT_LANG: &str = "en";

pub struct I18n {
    langs: BTreeMap<String, BTreeMap<String, String>>,
}

fn flatten(prefix: &str, v: &toml::Value, out: &mut BTreeMap<String, String>) {
    match v {
        toml::Value::Table(t) => {
            for (k, v) in t {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&key, v, out);
            }
        }
        toml::Value::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        other => {
            out.insert(prefix.to_string(), other.to_string());
        }
    }
}

impl I18n {
    pub fn load() -> anyhow::Result<Self> {
        let mut langs = BTreeMap::new();
        for name in Files::iter() {
            let Some(lang) = name.strip_suffix(".toml") else {
                continue;
            };
            let file = Files::get(&name).expect("bestaat");
            let v: toml::Value = toml::from_str(std::str::from_utf8(&file.data)?)
                .map_err(|e| anyhow::anyhow!("i18n/{name}: {e}"))?;
            let mut map = BTreeMap::new();
            flatten("", &v, &mut map);
            langs.insert(lang.to_string(), map);
        }
        anyhow::ensure!(
            langs.contains_key(DEFAULT_LANG),
            "i18n/{DEFAULT_LANG}.toml ontbreekt"
        );
        Ok(Self { langs })
    }

    /// Beschikbare taalcodes, gesorteerd.
    pub fn langs(&self) -> Vec<String> {
        self.langs.keys().cloned().collect()
    }

    pub fn has_lang(&self, lang: &str) -> bool {
        self.langs.contains_key(lang)
    }

    /// Vertaling met fallback: taal → Engels → de sleutel zelf.
    pub fn t(&self, lang: &str, key: &str, args: &[(&str, String)]) -> String {
        let n = args
            .iter()
            .find(|(k, _)| *k == "n")
            .map(|(_, v)| v.as_str());
        let plural = match n {
            Some("1") => format!("{key}.one"),
            Some(_) => format!("{key}.other"),
            None => String::new(),
        };
        let find = |l: &str| {
            let m = self.langs.get(l)?;
            m.get(key).or_else(|| {
                if plural.is_empty() {
                    None
                } else {
                    m.get(&plural)
                }
            })
        };
        let Some(text) = find(lang).or_else(|| find(DEFAULT_LANG)) else {
            return key.to_string();
        };
        let mut s = text.clone();
        for (k, v) in args {
            s = s.replace(&format!("{{{k}}}"), v);
        }
        s
    }

    /// Alle sleutels met prefix (bv. "pdf.") voor één taal, met Engelse fallback. Voor docs::DocInput::texts.
    pub fn section(&self, lang: &str, prefix: &str) -> BTreeMap<String, String> {
        let mut out: BTreeMap<String, String> = BTreeMap::new();
        for l in [DEFAULT_LANG, lang] {
            if let Some(m) = self.langs.get(l) {
                out.extend(
                    m.iter()
                        .filter(|(k, _)| k.starts_with(prefix))
                        .map(|(k, v)| (k.clone(), v.clone())),
                );
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Elke taal heeft precies de sleutels van en.toml, met dezelfde {argumenten}. FE2 houdt deze test groen.
    #[test]
    fn all_languages_complete() {
        let i = I18n::load().unwrap();
        let en = &i.langs[DEFAULT_LANG];
        let args = |s: &str| {
            let mut v: Vec<String> = s
                .split('{')
                .skip(1)
                .filter_map(|p| p.split_once('}').map(|(a, _)| a.to_string()))
                .collect();
            v.sort();
            v
        };
        for (lang, m) in &i.langs {
            for (k, v) in en {
                let Some(t) = m.get(k) else {
                    panic!("{lang}.toml mist sleutel {k}")
                };
                assert_eq!(args(v), args(t), "{lang}.toml: andere argumenten bij {k}");
            }
            for k in m.keys() {
                assert!(
                    en.contains_key(k),
                    "{lang}.toml heeft sleutel {k} die niet in en.toml staat"
                );
            }
        }
    }

    #[test]
    fn fallback_and_args() {
        let i = I18n::load().unwrap();
        assert_eq!(i.t("xx", "does.not.exist", &[]), "does.not.exist");
        assert_eq!(i.t("en", "common.save", &[]), "Save");
    }
}
