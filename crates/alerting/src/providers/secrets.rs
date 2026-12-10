//! Node-local secrets: webhook signing keys and Slack/Discord URLs, read from files.

use secrecy::SecretString;
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

/// Why a secret file could not be loaded. Names the ref and the kind of failure, never the
/// file's content.
#[derive(Debug, thiserror::Error)]
pub enum SecretsError {
    #[error("secret {name:?}: cannot read its file ({kind})")]
    Read {
        name: String,
        kind: std::io::ErrorKind,
    },
    #[error("secret {name:?}: its file is empty")]
    Empty { name: String },
    #[error("secret {name:?}: its file is not valid UTF-8 text")]
    NotText { name: String },
}

/// The secrets this node holds, by ref (`slack_url_ref` and friends). Values are
/// [`SecretString`]s and `Debug` lists names only.
#[derive(Clone, Default)]
pub struct NotifierSecrets {
    values: BTreeMap<String, SecretString>,
}

impl NotifierSecrets {
    /// Reads every file, with the rule of `meshuptime_config::read_secret_file`: surrounding
    /// ASCII whitespace is trimmed, and a file that is empty after trimming is refused.
    pub fn load(refs: &BTreeMap<String, PathBuf>) -> Result<NotifierSecrets, SecretsError> {
        let mut values = BTreeMap::new();
        for (name, path) in refs {
            let bytes = std::fs::read(path).map_err(|e| SecretsError::Read {
                name: name.clone(),
                kind: e.kind(),
            })?;
            let text = String::from_utf8(bytes)
                .map_err(|_| SecretsError::NotText { name: name.clone() })?;
            let value = text.trim_matches(|c: char| c.is_ascii_whitespace());
            if value.is_empty() {
                return Err(SecretsError::Empty { name: name.clone() });
            }
            values.insert(name.clone(), SecretString::from(value.to_string()));
        }
        Ok(NotifierSecrets { values })
    }

    /// The names of the secrets held, sorted.
    pub fn refs(&self) -> Vec<String> {
        self.values.keys().cloned().collect()
    }

    pub fn get(&self, name: &str) -> Option<&SecretString> {
        self.values.get(name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }
}

impl fmt::Debug for NotifierSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotifierSecrets")
            .field("refs", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use secrecy::ExposeSecret;
    use std::io::Write;

    const VALUE: &str = "s3cr3t-value-ZXY123";

    fn file(content: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(content.as_bytes()).unwrap();
        f
    }

    fn refs(entries: &[(&str, &tempfile::NamedTempFile)]) -> BTreeMap<String, PathBuf> {
        entries
            .iter()
            .map(|(n, f)| (n.to_string(), f.path().to_path_buf()))
            .collect()
    }

    #[test]
    fn secrets_load_trim_whitespace_and_list_names() {
        let a = file(&format!("{VALUE}\n"));
        let b = file("  other \n\n");
        let s = NotifierSecrets::load(&refs(&[("a", &a), ("b", &b)])).unwrap();
        assert_eq!(s.refs(), vec!["a".to_string(), "b".to_string()]);
        assert_eq!(s.get("a").unwrap().expose_secret(), VALUE);
        assert_eq!(s.get("b").unwrap().expose_secret(), "other");
        assert!(s.get("c").is_none());
    }

    #[test]
    fn empty_and_missing_files_are_refused() {
        let empty = file("\n\n");
        let err = NotifierSecrets::load(&refs(&[("e", &empty)])).unwrap_err();
        assert!(err.to_string().contains("empty"), "{err}");
        let mut missing = BTreeMap::new();
        missing.insert("m".to_string(), PathBuf::from("/nonexistent/secret"));
        let err = NotifierSecrets::load(&missing).unwrap_err();
        assert!(err.to_string().contains("cannot read"), "{err}");
    }

    #[test]
    fn secrets_never_appear_in_debug_output() {
        let f = file(VALUE);
        let s = NotifierSecrets::load(&refs(&[("hook", &f)])).unwrap();
        let debug = format!("{s:?} {s:#?}");
        assert!(debug.contains("hook"), "names are shown: {debug}");
        assert!(!debug.contains(VALUE), "{debug}");

        // Every way a load can fail, with files that hold the value: the errors name the
        // ref and the kind of failure only.
        let mut not_text = VALUE.as_bytes().to_vec();
        not_text.push(0xff);
        let bad = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(bad.path(), not_text).unwrap();
        let empty = file(" \n");
        let dir = tempfile::tempdir().unwrap();
        let mut cases = BTreeMap::new();
        cases.insert("bad".to_string(), bad.path().to_path_buf());
        cases.insert("empty".to_string(), empty.path().to_path_buf());
        cases.insert("dir".to_string(), dir.path().to_path_buf());
        cases.insert("gone".to_string(), dir.path().join(VALUE));
        for (name, path) in cases {
            let one = BTreeMap::from([(name.clone(), path)]);
            let e = NotifierSecrets::load(&one).unwrap_err();
            let shown = format!("{e} {e:?}");
            assert!(shown.contains(&name), "{shown}");
            assert!(!shown.contains(VALUE), "{name}: {shown}");
        }
    }
}
