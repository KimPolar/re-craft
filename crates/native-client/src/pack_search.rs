//! Search text for the Java resource-pack selection screen.

pub struct PackQuery {
    lowered: String,
    blank: bool,
}

impl PackQuery {
    pub fn new(query: &str) -> Self {
        Self {
            lowered: query.to_lowercase(),
            blank: query.chars().all(java_whitespace),
        }
    }

    pub fn matches(&self, entry: &PackSearchText) -> bool {
        self.blank
            || entry.id.contains(&self.lowered)
            || entry.title.contains(&self.lowered)
            || entry.description.contains(&self.lowered)
    }

    pub fn is_blank(&self) -> bool {
        self.blank
    }
}

/// Precompute the expensive case conversion when metadata is loaded, not on
/// every frame or for each key event.
pub struct PackSearchText {
    id: String,
    title: String,
    description: String,
}

impl PackSearchText {
    pub fn new(id: &str, title: &str, description: &str) -> Self {
        Self {
            id: id.to_lowercase(),
            title: title.to_lowercase(),
            description: description.to_lowercase(),
        }
    }
}

// String.isBlank() uses Character.isWhitespace, which excludes non-breaking
// spaces and includes U+001C..U+001F unlike Rust's char::is_whitespace.
fn java_whitespace(ch: char) -> bool {
    matches!(ch,
        '\u{0009}'..='\u{000d}' | '\u{001c}'..='\u{0020}' | '\u{1680}'
            | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200a}'
            | '\u{2028}' | '\u{2029}' | '\u{205f}' | '\u{3000}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_id_title_and_description_without_case_sensitivity() {
        let entry = PackSearchText::new("file/Pack.ZIP", "한글 제목", "Blue STONE");
        for query in ["", "   ", "FILE/pack", "한글", "stone"] {
            assert!(PackQuery::new(query).matches(&entry), "{query:?}");
        }
        for query in ["missing", "\u{00a0}", " blue "] {
            assert!(!PackQuery::new(query).matches(&entry), "{query:?}");
        }
    }

    #[test]
    fn java_blank_treats_non_breaking_spaces_differently() {
        let entry = PackSearchText::new("file/a", "a", "a");
        for query in ["\t", "\u{001c}", "\u{2000}", "\u{3000}"] {
            assert!(PackQuery::new(query).matches(&entry), "{query:?}");
        }
        for query in ["\u{0085}", "\u{00a0}", "\u{2007}", "\u{202f}"] {
            assert!(!PackQuery::new(query).matches(&entry), "{query:?}");
        }
    }

    #[test]
    #[cfg(target_os = "windows")]
    #[ignore = "requires Minecraft 26.3 and Java 25 JDK"]
    fn filtering_matches_java_pack_selection_screen() {
        use std::{path::PathBuf, process::Command};

        let entries = [
            ("file/Pack.ZIP", "한글 제목", "Blue STONE"),
            (
                "vanilla",
                "Default",
                "The default look and feel of Minecraft",
            ),
            ("file/İZMİR", "ΟΣ", "§aGreen"),
            ("file/😀.zip", "emoji 😀", "κόσμος"),
        ];
        let queries = [
            "",
            "   ",
            "\t",
            "\u{001c}",
            "\u{0085}",
            "\u{00a0}",
            "\u{2000}",
            "\u{2007}",
            "\u{202f}",
            "\u{3000}",
            "FILE/pack",
            "한글",
            "stone",
            "vanilla",
            "default",
            "minecraft",
            "i\u{307}z",
            "ος",
            "κόσ",
            "😀",
            "agreen",
            "missing",
            " blue ",
        ];
        let cases: Vec<_> = entries
            .iter()
            .flat_map(|(id, title, description)| {
                queries.iter().map(move |query| {
                    serde_json::json!({
                        "id": id, "title": title, "description": description, "query": query,
                    })
                })
            })
            .collect();
        let game = std::env::var_os("MINECRAFT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| native_resources::default_minecraft_dir().unwrap());
        let version = game.join("versions/26.3");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(version.join("26.3.json")).unwrap()).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut paths = vec![version.join("26.3.jar"), temp.path().to_path_buf()];
        for library in manifest["libraries"].as_array().unwrap() {
            if let Some(path) = library["downloads"]["artifact"]["path"].as_str() {
                let path = game.join("libraries").join(path);
                if path.is_file() {
                    paths.push(path);
                }
            }
        }
        let classpath = std::env::join_paths(paths).unwrap();
        let java = std::env::var_os("MINECRAFT_JAVA_HOME")
            .or_else(|| std::env::var_os("JAVA_HOME"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join(
                    "AppData/Local/Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon",
                )
            }).join("bin");
        let source = temp.path().join("PackSearchOracle.java");
        let input = temp.path().join("input.json");
        let output = temp.path().join("output.json");
        std::fs::write(&source, include_str!("../tests/java/PackSearchOracle.java")).unwrap();
        std::fs::write(&input, serde_json::to_vec(&cases).unwrap()).unwrap();
        for command in [
            Command::new(java.join("javac.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg(&source),
            Command::new(java.join("java.exe"))
                .arg("-cp")
                .arg(&classpath)
                .arg("PackSearchOracle")
                .arg(&input)
                .arg(&output),
        ] {
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        let expected: Vec<bool> = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
        assert_eq!(expected.len(), cases.len());
        for (index, value) in expected.into_iter().enumerate() {
            let (id, title, description) = entries[index / queries.len()];
            let query = queries[index % queries.len()];
            assert_eq!(
                PackQuery::new(query).matches(&PackSearchText::new(id, title, description)),
                value,
                "id={id:?}, title={title:?}, description={description:?}, query={query:?}"
            );
        }
    }
}
